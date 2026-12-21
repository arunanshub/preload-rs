#![forbid(unsafe_code)]

use crate::domain::{ExeId, ExeKey, MapKey, MarkovState};
use crate::error::Error;
use crate::observation::{
    AdmissionDecision, AdmissionPolicy, CandidateExe, Completeness, Observation, ObservationEvent,
};
use crate::stores::{EdgeKey, Stores};
use config::Config;
use std::collections::{HashMap, HashSet};
use tracing::{debug, trace};

#[derive(Debug, Default, Clone)]
pub struct ModelDelta {
    pub new_exes: Vec<ExeKey>,
    pub new_maps: Vec<MapKey>,
    pub new_edges: Vec<(ExeKey, ExeKey)>,
    pub running_now: Vec<ExeKey>,
    pub stopped_now: Vec<ExeKey>,
    pub rejected: Vec<(ExeKey, super::RejectReason)>,
    pub partial_exes: Vec<ExeKey>,
}

pub trait ModelUpdater: Send + Sync {
    fn apply(
        &mut self,
        stores: &mut Stores,
        observation: &Observation,
        policy: &dyn AdmissionPolicy,
    ) -> Result<ModelDelta, Error>;
}

#[derive(Debug, Clone)]
pub struct DefaultModelUpdater {
    active_window: u64,
    decay: f32,
}

impl DefaultModelUpdater {
    pub fn new(config: &Config) -> Self {
        Self {
            active_window: config.model.active_window.as_secs(),
            decay: config.model.decay_factor(),
        }
    }
}

impl ModelUpdater for DefaultModelUpdater {
    fn apply(
        &mut self,
        stores: &mut Stores,
        observation: &Observation,
        policy: &dyn AdmissionPolicy,
    ) -> Result<ModelDelta, Error> {
        let mut candidates: HashMap<std::path::PathBuf, CandidateExe> = HashMap::new();
        let mut running_paths: HashSet<std::path::PathBuf> = HashSet::new();
        let mut touched = Vec::new();
        let mut now = stores.model_time;
        let mut local_hour = None;

        for event in observation {
            match event {
                ObservationEvent::ObsBegin { time, .. } => {
                    now = *time;
                }
                ObservationEvent::ExeSeen { path, pid } => {
                    running_paths.insert(path.clone());
                    candidates
                        .entry(path.clone())
                        .or_insert_with(|| CandidateExe::new(path.clone(), *pid));
                }
                ObservationEvent::MapSeen { exe_path, map } => {
                    let candidate = candidates
                        .entry(exe_path.clone())
                        .or_insert_with(|| CandidateExe::new(exe_path.clone(), 0));
                    if policy.allow_map(&map.path) {
                        candidate.total_size = candidate.total_size.saturating_add(map.length);
                        candidate.maps.push(map.clone());
                    } else {
                        candidate.rejected_maps.push(map.path.clone());
                    }
                }
                ObservationEvent::MapTouched { map, blocks } => touched.push((map, blocks)),
                ObservationEvent::MemStat { .. } => {}
                ObservationEvent::LocalHour { hour } => local_hour = Some(*hour),
                ObservationEvent::ObsEnd { .. } => {}
            }
        }

        let mut delta = ModelDelta::default();
        let mut active_exe_ids = HashSet::new();
        let mut new_exe_ids = HashSet::new();

        for (_, candidate) in candidates.into_iter() {
            match policy.decide(&candidate) {
                AdmissionDecision::Reject { reason } => {
                    delta
                        .rejected
                        .push((ExeKey::new(candidate.path.clone()), reason));
                }
                AdmissionDecision::Defer => {}
                AdmissionDecision::Accept { completeness } => {
                    let exe_key = ExeKey::new(candidate.path.clone());
                    let is_new_exe = stores.exes.id_by_key(&exe_key).is_none();
                    let exe_id = stores.ensure_exe(exe_key.clone());
                    if is_new_exe {
                        delta.new_exes.push(exe_key.clone());
                        new_exe_ids.insert(exe_id);
                    }

                    if let Some(exe) = stores.exes.get_mut(exe_id) {
                        exe.last_seen_time = Some(now);
                    }

                    if completeness == Completeness::Partial {
                        delta.partial_exes.push(exe_key.clone());
                    }

                    for map in candidate.maps {
                        let map_key = map.key();
                        let (map_id, is_new) = stores.ensure_map_with_flag(map);
                        if is_new {
                            delta.new_maps.push(map_key);
                        }
                        stores.attach_map(exe_id, map_id);
                    }

                    if running_paths.contains(&candidate.path) {
                        active_exe_ids.insert(exe_id);
                    }
                }
            }
        }

        // Only after admission: a map seen for the first time in this scan
        // is in the store by now. Maps that were not admitted are ignored.
        for (key, blocks) in touched {
            if let Some(map) = stores
                .maps
                .id_by_key(key)
                .and_then(|id| stores.maps.get_mut(id))
            {
                map.touched
                    .get_or_insert_with(Default::default)
                    .union_with(blocks);
            }
        }

        // Update running flags and transitions.
        let mut launched = Vec::new();
        let mut changed = Vec::new();
        let exe_ids: Vec<_> = stores.exes.iter().map(|(id, _)| id).collect();
        for exe_id in exe_ids {
            if let Some(exe_mut) = stores.exes.get_mut(exe_id) {
                let is_running = running_paths.contains(exe_mut.key.path());
                if exe_mut.running != is_running {
                    changed.push(exe_id);
                    if is_running {
                        delta.running_now.push(exe_mut.key.clone());
                        // An exe seen for the first time may have been
                        // running long before preload started.
                        if !new_exe_ids.contains(&exe_id) {
                            launched.push(exe_id);
                        }
                    } else {
                        delta.stopped_now.push(exe_mut.key.clone());
                    }
                }
                exe_mut.running = is_running;
                if is_running {
                    active_exe_ids.insert(exe_id);
                }
            }
        }

        // Update the active set. The graph keeps an edge for each pair of
        // active exes, and every edge is in the state its exes were in at
        // the last scan. So only the edges of exes that left, joined, started
        // or stopped need work: each of those is one pass over the active
        // set, not one over every pair.
        stores.active.update(active_exe_ids.iter().copied(), now);
        let left = stores.active.prune(now, self.active_window);
        let joined = stores.active.take_joined();
        let active = stores.active.exes();

        // An edge of an exe that left joins it to an exe that was active
        // before this scan, which is active now or left too.
        for &gone in &left {
            for &other in active.iter().chain(&left) {
                stores.markov.remove(EdgeKey::new(gone, other));
            }
        }

        let running = |stores: &Stores, id| stores.exes.get(id).is_some_and(|exe| exe.running);
        let mut moved: Vec<ExeId> = joined.into_iter().chain(changed).collect();
        moved.retain(|id| active.contains(id));
        moved.sort_unstable();
        moved.dedup();
        for &exe in &moved {
            for &other in &active {
                if other == exe {
                    continue;
                }
                let key = EdgeKey::new(exe, other);
                let state =
                    MarkovState::from_running(running(stores, key.a()), running(stores, key.b()));
                if let Some(edge) = stores.markov.get_mut(key) {
                    edge.update_state(state, now, self.decay);
                } else {
                    stores.ensure_markov_edge(key.a(), key.b(), now, state);
                    if let (Some(a_exe), Some(b_exe)) =
                        (stores.exes.get(key.a()), stores.exes.get(key.b()))
                    {
                        delta.new_edges.push((a_exe.key.clone(), b_exe.key.clone()));
                    }
                }
            }
        }

        // Accounting time updates.
        let period = now.saturating_sub(stores.last_accounting_time);
        let mut running_exes = Vec::new();
        let exe_ids: Vec<_> = stores.exes.iter().map(|(id, _)| id).collect();
        for exe_id in exe_ids {
            if let Some(exe_mut) = stores.exes.get_mut(exe_id)
                && exe_mut.running
            {
                exe_mut.total_running_time = exe_mut.total_running_time.saturating_add(period);
                running_exes.push(exe_id);
            }
        }
        for (i, &a) in running_exes.iter().enumerate() {
            for &b in &running_exes[i + 1..] {
                if let Some(edge) = stores.markov.get_mut(EdgeKey::new(a, b)) {
                    edge.both_running_time = edge.both_running_time.saturating_add(period);
                }
            }
        }
        stores.last_accounting_time = now;

        // Count this scan and the launches it saw in the local hour. A scan
        // without the hour leaves the counts as they are.
        stores.local_hour = local_hour;
        if let Some(hour) = local_hour {
            let fade = (-self.decay * period as f32).exp();
            stores.scans_by_hour.scale(fade);
            stores.scans_by_hour.add(hour, 1.0);
            let exe_ids: Vec<_> = stores.exes.iter().map(|(id, _)| id).collect();
            for exe_id in exe_ids {
                if let Some(exe) = stores.exes.get_mut(exe_id) {
                    exe.launches_by_hour.scale(fade);
                }
            }
            for exe_id in launched {
                if let Some(exe) = stores.exes.get_mut(exe_id) {
                    exe.launches_by_hour.add(hour, 1.0);
                }
            }
        }

        stores.model_time = now;

        trace!(?delta, "model delta computed");
        debug!(active_count = active.len(), "active set updated");

        Ok(delta)
    }
}
