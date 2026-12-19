#![forbid(unsafe_code)]

use crate::clock::Clock;
use crate::domain::{ExeKey, MapSegment, MarkovEdge, MarkovState, MemStat};
use crate::error::Error;
use crate::metrics::{HitRateTotals, HitRateTracker, LaunchHit, ResidencyProbe};
use crate::observation::{AdmissionPolicy, ModelDelta, ModelUpdater, ObservationEvent, Scanner};
use crate::persistence::{
    ExeMapRecord, ExeRecord, MapRecord, MarkovRecord, SNAPSHOT_SCHEMA_VERSION, SnapshotMeta,
    StateRepository, StateSnapshot, StoresSnapshot,
};
use crate::prediction::{Prediction, Predictor};
use crate::prefetch::{PrefetchPlanner, PrefetchReport, Prefetcher};
use crate::stores::{PruneReport, Stores};
use config::Config;
use std::time::{Instant, SystemTime};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

pub struct Services {
    pub scanner: Box<dyn Scanner + Send + Sync>,
    pub admission: Box<dyn AdmissionPolicy + Send + Sync>,
    pub updater: Box<dyn ModelUpdater + Send + Sync>,
    pub predictor: Box<dyn Predictor + Send + Sync>,
    pub planner: Box<dyn PrefetchPlanner + Send + Sync>,
    pub prefetcher: Box<dyn Prefetcher + Send + Sync>,
    pub repo: Box<dyn StateRepository + Send + Sync>,
    pub clock: Box<dyn Clock + Send + Sync>,
    pub residency: Box<dyn ResidencyProbe + Send + Sync>,
}

pub struct ReloadBundle {
    pub config: Config,
    pub admission: Box<dyn AdmissionPolicy + Send + Sync>,
    pub updater: Box<dyn ModelUpdater + Send + Sync>,
    pub predictor: Box<dyn Predictor + Send + Sync>,
    pub planner: Box<dyn PrefetchPlanner + Send + Sync>,
    pub prefetcher: Box<dyn Prefetcher + Send + Sync>,
}

pub enum ControlEvent {
    Reload(Box<ReloadBundle>),
    DumpStatus,
    SaveNow,
}

#[derive(Debug, Clone)]
pub struct TickReport {
    pub scan_id: u64,
    pub model_delta: ModelDelta,
    pub prediction: crate::prediction::PredictionSummary,
    pub prefetch: PrefetchReport,
    pub memstat: Option<MemStat>,
    /// Apps that started since the last tick, with how much of their files
    /// was in memory. Empty unless `system.measure_hit_rate` is set.
    pub launches: Vec<LaunchHit>,
}

pub struct PreloadEngine {
    config: Config,
    services: Services,
    stores: Stores,
    scan_id: u64,
    last_save: Instant,
    last_maintenance: Instant,
    hit_rate: HitRateTracker,
}

/// How often the run loop forgets exes and maps whose files are gone.
const MAINTENANCE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

impl PreloadEngine {
    /// Create a new engine with empty state. No persistence is read.
    pub async fn new(config: Config, services: Services) -> Result<Self, Error> {
        let now = services.clock.now();
        Ok(Self {
            config,
            services,
            stores: Stores::default(),
            scan_id: 0,
            last_save: now,
            last_maintenance: now,
            hit_rate: HitRateTracker::default(),
        })
    }

    /// Load state from the configured repository and build the engine.
    pub async fn load(config: Config, services: Services) -> Result<Self, Error> {
        let snapshot = services.repo.load().await?;
        let stores = Self::stores_from_snapshot(snapshot, config.model.active_window.as_secs())?;
        let now = services.clock.now();
        let mut engine = Self {
            config,
            services,
            stores,
            scan_id: 0,
            last_save: now,
            last_maintenance: now,
            hit_rate: HitRateTracker::default(),
        };
        engine.prune_missing_files();
        Ok(engine)
    }

    /// Execute a single scan/update/predict/prefetch cycle without sleeping.
    pub async fn tick(&mut self) -> Result<TickReport, Error> {
        self.scan_id = self.scan_id.saturating_add(1);
        let now = self.stores.model_time;

        let observation = if self.config.system.doscan {
            self.services.scanner.scan(now, self.scan_id)?
        } else {
            vec![
                ObservationEvent::ObsBegin {
                    time: now,
                    scan_id: self.scan_id,
                },
                ObservationEvent::ObsEnd {
                    time: now,
                    scan_id: self.scan_id,
                    warnings: Vec::new(),
                },
            ]
        };

        let memstat = observation.iter().find_map(|event| match event {
            ObservationEvent::MemStat { mem } => Some(*mem),
            _ => None,
        });

        let model_delta = if self.config.system.doscan {
            self.services.updater.apply(
                &mut self.stores,
                &observation,
                self.services.admission.as_ref(),
            )?
        } else {
            ModelDelta::default()
        };

        let launches = if self.config.system.measure_hit_rate {
            self.hit_rate.score(&self.stores, &model_delta.running_now)
        } else {
            Vec::new()
        };
        for launch in &launches {
            info!(
                exe = ?launch.exe.path(),
                mapped_bytes = launch.mapped_bytes,
                resident_bytes = launch.resident_bytes,
                "app started"
            );
        }

        let prediction = if self.config.system.dopredict {
            self.services.predictor.predict(&self.stores)
        } else {
            Prediction::default()
        };

        let plan = if self.config.system.dopredict {
            if let Some(mem) = memstat {
                self.services.planner.plan(&prediction, &self.stores, &mem)
            } else {
                crate::prefetch::PrefetchPlan {
                    maps: Vec::new(),
                    total_bytes: 0,
                    budget_bytes: 0,
                }
            }
        } else {
            crate::prefetch::PrefetchPlan {
                maps: Vec::new(),
                total_bytes: 0,
                budget_bytes: 0,
            }
        };

        let prefetch = self.services.prefetcher.execute(&plan, &self.stores).await;

        // Record what is in memory now, before the next scan finds which
        // apps started, so their launches can be scored against it.
        if self.config.system.measure_hit_rate {
            self.hit_rate
                .sample(&self.stores, self.services.residency.as_ref());
        } else {
            self.hit_rate.discard_sample();
        }

        // Advance model time by one cycle.
        self.stores.model_time = self
            .stores
            .model_time
            .saturating_add(self.config.model.cycle.as_secs());

        Ok(TickReport {
            scan_id: self.scan_id,
            model_delta,
            prediction: prediction.summarize(),
            prefetch,
            memstat,
            launches,
        })
    }

    /// Run ticks until the cancellation token is triggered. Handles autosave.
    ///
    /// Between ticks the loop waits for the next one, a control event or a
    /// shutdown, whichever comes first, so that a signal is handled at once
    /// rather than at the end of the cycle. A control event does not start a
    /// tick early. During a tick, only a shutdown interrupts it.
    pub async fn run_until(
        &mut self,
        cancel: CancellationToken,
        mut control_rx: mpsc::UnboundedReceiver<ControlEvent>,
    ) -> Result<(), Error> {
        let mut next_tick = self.services.clock.now();
        loop {
            let wait = next_tick.saturating_duration_since(self.services.clock.now());
            let clock = &self.services.clock;
            // `biased` polls the branches in order: a shutdown or a control
            // event is handled before another tick starts, not by chance.
            let tick_due = tokio::select! {
                biased;
                _ = cancel.cancelled() => break,
                Some(event) = control_rx.recv() => {
                    self.handle_control(event).await?;
                    false
                }
                _ = async {
                    if !wait.is_zero() {
                        clock.sleep(wait).await;
                    }
                } => true,
            };

            if tick_due {
                let tick_start = self.services.clock.now();
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => break,
                    result = self.tick() => {
                        result?;
                    }
                }
                next_tick = tick_start + self.config.model.cycle;
            }

            // All timing goes through `Clock`, so tests can drive the loop
            // through hours of model time without waiting.
            let now = self.services.clock.now();
            if now.duration_since(self.last_maintenance) >= MAINTENANCE_INTERVAL {
                self.prune_missing_files();
                self.last_maintenance = now;
            }

            let autosave = self
                .config
                .persistence
                .autosave_interval
                .unwrap_or(self.config.system.autosave);

            if autosave.as_secs() > 0 && now.duration_since(self.last_save) >= autosave {
                self.save().await?;
                self.last_save = now;
            }
        }

        if self.config.persistence.save_on_shutdown {
            let _ = self.save().await;
        }
        info!("shutdown requested");
        Ok(())
    }

    /// Persist current state via the configured repository.
    pub async fn save(&self) -> Result<(), Error> {
        let snapshot = Self::snapshot_from_stores(&self.stores);
        self.services.repo.save(&snapshot).await
    }

    /// Forget exes and maps whose files no longer exist (uninstalled apps,
    /// libraries replaced by a package upgrade). Without this they stay in the
    /// model forever and fail to prefetch on every cycle.
    pub fn prune_missing_files(&mut self) -> PruneReport {
        let report = self.stores.prune_missing_files(|path| path.exists());
        if report != PruneReport::default() {
            info!(
                exes = report.exes,
                maps = report.maps,
                "forgot exes and maps whose files are gone"
            );
        }
        report
    }

    /// Launches scored since the engine started.
    pub fn hit_rate(&self) -> HitRateTotals {
        self.hit_rate.totals()
    }

    /// Read-only access to in-memory stores (useful for tests).
    pub fn stores(&self) -> &Stores {
        &self.stores
    }

    async fn handle_control(&mut self, event: ControlEvent) -> Result<(), Error> {
        match event {
            ControlEvent::Reload(bundle) => {
                self.apply_reload(*bundle);
                info!("config reloaded");
            }
            ControlEvent::DumpStatus => {
                self.dump_status();
            }
            ControlEvent::SaveNow => {
                self.save().await?;
                self.last_save = self.services.clock.now();
                info!("state saved");
            }
        }
        Ok(())
    }

    fn apply_reload(&mut self, mut bundle: ReloadBundle) {
        if bundle.config.persistence.state_path != self.config.persistence.state_path {
            warn!(
                current = ?self.config.persistence.state_path,
                requested = ?bundle.config.persistence.state_path,
                "ignoring state_path change during reload"
            );
            bundle.config.persistence.state_path = self.config.persistence.state_path.clone();
        }

        self.config = bundle.config;
        self.services.admission = bundle.admission;
        self.services.updater = bundle.updater;
        self.services.predictor = bundle.predictor;
        self.services.planner = bundle.planner;
        self.services.prefetcher = bundle.prefetcher;
    }

    fn dump_status(&self) {
        let exe_count = self.stores.exes.iter().count();
        let map_count = self.stores.maps.iter().count();
        let edge_count = self.stores.markov.iter().count();
        let active_count = self.stores.active.exes().len();

        info!(?self.config, "current config");
        info!(
            exe_count,
            map_count,
            edge_count,
            active_count,
            model_time = self.stores.model_time,
            "state summary"
        );
        let hit_rate = self.hit_rate.totals();
        info!(
            launches = hit_rate.launches,
            mapped_bytes = hit_rate.mapped_bytes,
            resident_bytes = hit_rate.resident_bytes,
            "prefetch hit rate"
        );
        if let Some(stats) = self.services.admission.stats() {
            info!(?stats, "admission policy stats");
        }
    }

    fn snapshot_from_stores(stores: &Stores) -> StoresSnapshot {
        let mut exes = Vec::new();
        for (_, exe) in stores.exes.iter() {
            exes.push(ExeRecord {
                path: exe.key.path().clone(),
                total_running_time: exe.total_running_time,
                last_seen_time: exe.last_seen_time,
                running: exe.running,
                launches_by_hour: exe.launches_by_hour.clone(),
            });
        }

        let mut maps = Vec::new();
        for (_, map) in stores.maps.iter() {
            maps.push(MapRecord {
                path: map.path.clone(),
                offset: map.offset,
                length: map.length,
                update_time: map.update_time,
                touched: map.touched.clone(),
            });
        }

        let mut exe_maps = Vec::new();
        for (exe_id, exe) in stores.exes.iter() {
            for map_id in stores.exe_maps.maps_for_exe(exe_id) {
                if let Some(map) = stores.maps.get(map_id) {
                    exe_maps.push(ExeMapRecord {
                        exe_path: exe.key.path().clone(),
                        map_key: map.key(),
                        prob: 1.0,
                    });
                }
            }
        }

        let mut markov_edges = Vec::new();
        for (key, edge) in stores.markov.iter() {
            let Some(exe_a) = stores.exes.get(key.a()) else {
                continue;
            };
            let Some(exe_b) = stores.exes.get(key.b()) else {
                continue;
            };
            markov_edges.push(MarkovRecord {
                exe_a: exe_a.key.path().clone(),
                exe_b: exe_b.key.path().clone(),
                time_to_leave: edge.time_to_leave,
                transition_prob: edge.transition_prob,
                both_running_time: edge.both_running_time,
                state: Some(edge.state),
                last_change_time: Some(edge.last_change_time),
                state_last_left: Some(edge.state_last_left),
            });
        }

        StoresSnapshot {
            meta: SnapshotMeta {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                app_version: None,
                created_at: Some(SystemTime::now()),
            },
            state: StateSnapshot {
                model_time: stores.model_time,
                last_accounting_time: stores.last_accounting_time,
                scans_by_hour: stores.scans_by_hour.clone(),
                exes,
                maps,
                exe_maps,
                markov_edges,
            },
        }
    }

    fn stores_from_snapshot(snapshot: StoresSnapshot, active_window: u64) -> Result<Stores, Error> {
        let mut stores = Stores {
            model_time: snapshot.state.model_time,
            last_accounting_time: snapshot.state.last_accounting_time,
            scans_by_hour: snapshot.state.scans_by_hour,
            ..Default::default()
        };

        for map in snapshot.state.maps {
            let mut segment = MapSegment::new(map.path, map.offset, map.length, map.update_time);
            segment.touched = map.touched;
            stores.ensure_map(segment);
        }

        for exe in snapshot.state.exes {
            let exe_key = ExeKey::new(exe.path);
            let exe_id = stores.ensure_exe(exe_key);
            if let Some(exe_mut) = stores.exes.get_mut(exe_id) {
                exe_mut.total_running_time = exe.total_running_time;
                exe_mut.last_seen_time = exe.last_seen_time;
                exe_mut.running = exe.running;
                exe_mut.launches_by_hour = exe.launches_by_hour;
            }
        }

        // Rebuild the active set: an exe stays in it for the active window
        // after it was last seen, as if preload had not stopped.
        for (exe_id, exe) in stores.exes.iter() {
            if let Some(last_seen) = exe.last_seen_time
                && stores.model_time.saturating_sub(last_seen) <= active_window
            {
                stores.active.update([exe_id], last_seen);
            }
        }

        for record in snapshot.state.exe_maps {
            let exe_key = ExeKey::new(record.exe_path);
            let map_key = record.map_key;
            let exe_id = stores
                .exes
                .id_by_key(&exe_key)
                .ok_or_else(|| Error::ExeMissing(exe_key.path().clone()))?;
            let map_id = stores
                .maps
                .id_by_key(&map_key)
                .ok_or_else(|| Error::MapMissing(map_key.path.clone()))?;
            stores.attach_map(exe_id, map_id);
        }

        for record in snapshot.state.markov_edges {
            let exe_a_key = ExeKey::new(record.exe_a);
            let exe_b_key = ExeKey::new(record.exe_b);
            let a = stores
                .exes
                .id_by_key(&exe_a_key)
                .ok_or_else(|| Error::ExeMissing(exe_a_key.path().clone()))?;
            let b = stores
                .exes
                .id_by_key(&exe_b_key)
                .ok_or_else(|| Error::ExeMissing(exe_b_key.path().clone()))?;
            let running = |id| stores.exes.get(id).is_some_and(|exe| exe.running);
            // A state saved before preload kept these fields: assume the edge
            // has just entered the state its exes were saved in.
            let now = stores.model_time;
            let edge = MarkovEdge {
                state: record
                    .state
                    .unwrap_or_else(|| MarkovState::from_running(running(a), running(b))),
                last_change_time: record.last_change_time.unwrap_or(now),
                state_last_left: record.state_last_left.unwrap_or([now; 4]),
                time_to_leave: record.time_to_leave,
                transition_prob: record.transition_prob,
                both_running_time: record.both_running_time,
            };
            // The record is seen from `exe_a`, but ids are handed out afresh
            // on every load, in whatever order the exes came back: the edge's
            // first end may now be the other exe.
            let key = crate::stores::EdgeKey::new(a, b);
            let edge = if key.a() == a { edge } else { edge.mirrored() };
            stores.markov.insert(key, edge);
        }

        let active = stores.active.exes();
        stores.markov.prune_inactive(&active);

        Ok(stores)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{Exe, HOURS_PER_WEEK, HourCounts, HourOfWeek};
    use crate::domain::{ExeKey, MapKey, MapSegment, MarkovState, MemStat};
    use crate::observation::{AdmissionDecision, AdmissionPolicy, CandidateExe, Completeness};
    use crate::observation::{ModelUpdater, Observation, ObservationEvent, Scanner};
    use crate::persistence::NoopRepository;
    use crate::prediction::{Prediction, Predictor};
    use crate::prefetch::{PrefetchPlan, PrefetchPlanner, PrefetchReport, Prefetcher};
    use crate::stores::EdgeKey;
    use async_trait::async_trait;
    use proptest::prelude::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    #[derive(Debug, Clone)]
    struct Recording {
        id: u32,
        hits: Arc<AtomicU32>,
    }

    impl Recording {
        fn record(&self) {
            self.hits.store(self.id, Ordering::SeqCst);
        }
    }

    #[derive(Debug, Default)]
    struct StaticScanner;

    impl Scanner for StaticScanner {
        fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, Error> {
            Ok(vec![
                ObservationEvent::ObsBegin { time, scan_id },
                ObservationEvent::MemStat {
                    mem: MemStat {
                        total: 1,
                        free: 1,
                        cached: 1,
                        available: 0,
                        pagein: 0,
                        pageout: 0,
                    },
                },
                ObservationEvent::ObsEnd {
                    time,
                    scan_id,
                    warnings: Vec::new(),
                },
            ])
        }
    }

    impl AdmissionPolicy for Recording {
        fn allow_exe(&self, _path: &Path) -> bool {
            self.record();
            true
        }

        fn allow_map(&self, _path: &Path) -> bool {
            self.record();
            true
        }

        fn decide(&self, _candidate: &CandidateExe) -> AdmissionDecision {
            self.record();
            AdmissionDecision::Accept {
                completeness: Completeness::Full,
            }
        }
    }

    impl ModelUpdater for Recording {
        fn apply(
            &mut self,
            _stores: &mut Stores,
            _observation: &Observation,
            policy: &dyn AdmissionPolicy,
        ) -> Result<ModelDelta, Error> {
            self.record();
            let candidate = CandidateExe::new(std::path::PathBuf::from("/bin/test"), 0);
            let _ = policy.decide(&candidate);
            Ok(ModelDelta::default())
        }
    }

    impl Predictor for Recording {
        fn predict(&self, _stores: &Stores) -> Prediction {
            self.record();
            Prediction::default()
        }
    }

    impl PrefetchPlanner for Recording {
        fn plan(
            &self,
            _prediction: &Prediction,
            _stores: &Stores,
            _memstat: &MemStat,
        ) -> PrefetchPlan {
            self.record();
            PrefetchPlan {
                maps: Vec::new(),
                total_bytes: 0,
                budget_bytes: 0,
            }
        }
    }

    #[async_trait]
    impl Prefetcher for Recording {
        async fn execute(&self, _plan: &PrefetchPlan, _stores: &Stores) -> PrefetchReport {
            self.record();
            PrefetchReport::default()
        }
    }

    /// Exes, active exes, exe-map links and edges, keyed by path.
    type ModelByPath = (
        BTreeMap<PathBuf, Exe>,
        BTreeSet<PathBuf>,
        BTreeSet<(PathBuf, MapKey)>,
        BTreeMap<(PathBuf, PathBuf), MarkovEdge>,
    );

    /// The model in `stores`, keyed by path instead of by id. Each edge is
    /// seen from its smaller path, so stores that numbered the exes
    /// differently compare equal when they hold the same model.
    fn model_by_path(stores: &Stores) -> ModelByPath {
        let path = |id| stores.exes.get(id).unwrap().key.path().clone();
        let exes = stores
            .exes
            .iter()
            .map(|(_, exe)| (exe.key.path().clone(), exe.clone()))
            .collect();
        let active = stores.active.exes().into_iter().map(path).collect();
        let exe_maps = stores
            .exes
            .iter()
            .flat_map(|(id, exe)| {
                stores
                    .exe_maps
                    .maps_for_exe(id)
                    .map(move |map| (exe.key.path().clone(), stores.maps.get(map).unwrap().key()))
            })
            .collect();
        let edges = stores
            .markov
            .iter()
            .map(|(key, edge)| {
                let (a, b) = (path(key.a()), path(key.b()));
                if a < b {
                    ((a, b), edge.clone())
                } else {
                    // Spelled out rather than with `MarkovEdge::mirrored`,
                    // which the restore under test uses: swap "only A runs"
                    // (1) and "only B runs" (2).
                    let at = [0, 2, 1, 3];
                    let seen_from_b = MarkovEdge {
                        state: MarkovState::from_index(at[edge.state.index()]).unwrap(),
                        last_change_time: edge.last_change_time,
                        state_last_left: at.map(|s| edge.state_last_left[s]),
                        time_to_leave: at.map(|s| edge.time_to_leave[s]),
                        transition_prob: at.map(|from| at.map(|to| edge.transition_prob[from][to])),
                        both_running_time: edge.both_running_time,
                    };
                    ((b, a), seen_from_b)
                }
            })
            .collect();
        (exes, active, exe_maps, edges)
    }

    proptest! {
        // A restart must carry on with the model preload had. The snapshot's
        // exes may come back in any order (SQL gives no order without ORDER
        // BY), which hands out ids in a new order and can swap an edge's ends.
        #[test]
        fn restoring_a_snapshot_rebuilds_the_same_model(
            exes in prop::collection::vec(
                (any::<bool>(), prop::option::of(0u64..1_000), 0u64..1_000, 0..HOURS_PER_WEEK, 0f32..50f32),
                0..8,
            ),
            scans_by_hour in prop::array::uniform32(0f32..500f32),
            map_count in 0usize..8,
            attachments in prop::collection::vec((0u8..16, 0u8..16), 0..30),
            edges in prop::collection::vec(edge_strategy(), 0..20),
            rotate in 0usize..8,
            reverse in any::<bool>(),
        ) {
            let model_time = 1_000;
            let active_window = 600;
            let mut scans = [0.0; HOURS_PER_WEEK];
            scans[..32].copy_from_slice(&scans_by_hour);
            let mut stores = Stores {
                model_time,
                last_accounting_time: model_time - 20,
                scans_by_hour: HourCounts::from_array(scans),
                ..Default::default()
            };

            let exe_ids: Vec<_> = exes
                .iter()
                .enumerate()
                .map(|(i, &(running, last_seen, total, hour, launches))| {
                    let id = stores.ensure_exe(ExeKey::new(format!("/exe/{i}")));
                    let exe = stores.exes.get_mut(id).unwrap();
                    exe.running = running;
                    exe.last_seen_time = last_seen;
                    exe.total_running_time = total;
                    exe.launches_by_hour.add(HourOfWeek::new(hour).unwrap(), launches);
                    // As the updater keeps it: active since last seen.
                    if let Some(seen) = last_seen
                        && model_time - seen <= active_window
                    {
                        stores.active.update([id], seen);
                    }
                    id
                })
                .collect();

            let map_ids: Vec<_> = (0..map_count)
                .map(|i| {
                    stores.ensure_map(MapSegment::new(
                        format!("/map/{i}"),
                        (i as u64) * 4096,
                        1024,
                        model_time,
                    ))
                })
                .collect();
            if !exe_ids.is_empty() && !map_ids.is_empty() {
                for (e, m) in attachments {
                    stores.attach_map(
                        exe_ids[e as usize % exe_ids.len()],
                        map_ids[m as usize % map_ids.len()],
                    );
                }
            }

            let active = stores.active.exes();
            for (a, b, edge) in edges {
                if exe_ids.len() < 2 {
                    break;
                }
                let a = exe_ids[a as usize % exe_ids.len()];
                let b = exe_ids[b as usize % exe_ids.len()];
                // Only edges between active exes survive a scan.
                if a != b && active.contains(&a) && active.contains(&b) {
                    stores.markov.insert(EdgeKey::new(a, b), edge);
                }
            }

            let mut snapshot = PreloadEngine::snapshot_from_stores(&stores);
            let order = &mut snapshot.state.exes;
            let len = order.len().max(1);
            order.rotate_left(rotate % len);
            if reverse {
                order.reverse();
            }
            let restored = PreloadEngine::stores_from_snapshot(snapshot, active_window)
                .expect("a snapshot of valid stores loads");

            prop_assert_eq!(model_by_path(&restored), model_by_path(&stores));
            prop_assert_eq!(restored.model_time, stores.model_time);
            prop_assert_eq!(restored.last_accounting_time, stores.last_accounting_time);
            prop_assert_eq!(&restored.scans_by_hour, &stores.scans_by_hour);
        }
    }

    #[tokio::test]
    async fn reload_swaps_runtime_services() {
        let mut config = Config::default();
        config.system.doscan = true;
        config.system.dopredict = true;
        config.model.cycle = Duration::from_secs(1);

        let admission_hits = Arc::new(AtomicU32::new(0));
        let updater_hits = Arc::new(AtomicU32::new(0));
        let predictor_hits = Arc::new(AtomicU32::new(0));
        let planner_hits = Arc::new(AtomicU32::new(0));
        let prefetcher_hits = Arc::new(AtomicU32::new(0));

        let services = Services {
            scanner: Box::new(StaticScanner),
            admission: Box::new(Recording {
                id: 1,
                hits: admission_hits.clone(),
            }),
            updater: Box::new(Recording {
                id: 1,
                hits: updater_hits.clone(),
            }),
            predictor: Box::new(Recording {
                id: 1,
                hits: predictor_hits.clone(),
            }),
            planner: Box::new(Recording {
                id: 1,
                hits: planner_hits.clone(),
            }),
            prefetcher: Box::new(Recording {
                id: 1,
                hits: prefetcher_hits.clone(),
            }),
            repo: Box::new(NoopRepository),
            clock: Box::new(crate::clock::SystemClock),
            residency: Box::new(crate::metrics::NoopResidencyProbe),
        };

        let mut engine = PreloadEngine::new(config.clone(), services)
            .await
            .expect("engine");
        engine.tick().await.expect("tick");

        assert_eq!(admission_hits.load(Ordering::SeqCst), 1);
        assert_eq!(updater_hits.load(Ordering::SeqCst), 1);
        assert_eq!(predictor_hits.load(Ordering::SeqCst), 1);
        assert_eq!(planner_hits.load(Ordering::SeqCst), 1);
        assert_eq!(prefetcher_hits.load(Ordering::SeqCst), 1);

        let bundle = ReloadBundle {
            config: config.clone(),
            admission: Box::new(Recording {
                id: 2,
                hits: admission_hits.clone(),
            }),
            updater: Box::new(Recording {
                id: 2,
                hits: updater_hits.clone(),
            }),
            predictor: Box::new(Recording {
                id: 2,
                hits: predictor_hits.clone(),
            }),
            planner: Box::new(Recording {
                id: 2,
                hits: planner_hits.clone(),
            }),
            prefetcher: Box::new(Recording {
                id: 2,
                hits: prefetcher_hits.clone(),
            }),
        };

        engine.apply_reload(bundle);
        engine.tick().await.expect("tick");

        assert_eq!(admission_hits.load(Ordering::SeqCst), 2);
        assert_eq!(updater_hits.load(Ordering::SeqCst), 2);
        assert_eq!(predictor_hits.load(Ordering::SeqCst), 2);
        assert_eq!(planner_hits.load(Ordering::SeqCst), 2);
        assert_eq!(prefetcher_hits.load(Ordering::SeqCst), 2);
    }

    // A database from before edges kept their state and clocks must load as
    // it did then: each edge in the state its exes were saved in, with its
    // clocks at the moment of loading.
    #[test]
    fn an_edge_saved_without_its_state_starts_where_its_exes_were() {
        let exe = |path: &str, running| ExeRecord {
            path: path.into(),
            total_running_time: 30,
            last_seen_time: Some(90),
            running,
            launches_by_hour: HourCounts::default(),
        };
        let snapshot = StoresSnapshot {
            meta: SnapshotMeta {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                app_version: None,
                created_at: None,
            },
            state: StateSnapshot {
                model_time: 100,
                last_accounting_time: 80,
                scans_by_hour: HourCounts::default(),
                exes: vec![exe("/bin/b", false), exe("/bin/a", true)],
                maps: Vec::new(),
                exe_maps: Vec::new(),
                markov_edges: vec![MarkovRecord {
                    exe_a: "/bin/a".into(),
                    exe_b: "/bin/b".into(),
                    time_to_leave: [1.0, 2.0, 3.0, 4.0],
                    transition_prob: [[0.5; 4]; 4],
                    both_running_time: 7,
                    state: None,
                    last_change_time: None,
                    state_last_left: None,
                }],
            },
        };

        let stores = PreloadEngine::stores_from_snapshot(snapshot, 1_000).unwrap();

        let (key, edge) = stores.markov.iter().next().expect("the edge loads");
        let first = stores.exes.get(key.a()).unwrap().key.path();
        // "/bin/b" was loaded first, so it is the edge's first end.
        assert_eq!(first, Path::new("/bin/b"));
        assert_eq!(
            (edge.state, edge.last_change_time, edge.state_last_left),
            (MarkovState::BOnly, 100, [100; 4]),
            "only /bin/a was running, and the clocks start at the load"
        );
    }

    fn edge_strategy() -> impl Strategy<Value = (u8, u8, MarkovEdge)> {
        (
            0u8..16,
            0u8..16,
            0usize..4,
            0u64..1_000,
            prop::array::uniform4(0u64..1_000),
            prop::array::uniform4(0f32..100f32),
            prop::array::uniform4(prop::array::uniform4(0f32..1f32)),
            0u64..10_000,
        )
            .prop_map(
                |(a, b, state, last_change_time, state_last_left, ttl, tp, both)| {
                    let edge = MarkovEdge {
                        state: MarkovState::from_index(state).unwrap(),
                        last_change_time,
                        state_last_left,
                        time_to_leave: ttl,
                        transition_prob: tp,
                        both_running_time: both,
                    };
                    (a, b, edge)
                },
            )
    }

    /// What a run of the model can do between two checks.
    #[derive(Debug, Clone)]
    enum Step {
        /// A scan `secs` after the last, with the exes whose bits are set running.
        Scan { secs: u64, running: u8 },
        /// The exe's file is gone, as `prune_missing_files` finds.
        Forget(usize),
        /// preload saves and starts again, with a new active window.
        Restart { window: u64 },
    }

    fn step_strategy() -> impl Strategy<Value = Step> {
        prop_oneof![
            8 => (1u64..120, any::<u8>()).prop_map(|(secs, running)| Step::Scan { secs, running }),
            1 => (0usize..UPDATE_EXES).prop_map(Step::Forget),
            1 => (30u64..300).prop_map(|window| Step::Restart { window }),
        ]
    }

    const UPDATE_EXES: usize = 6;

    /// The model update as preload first did it: an edge for every pair of
    /// active exes, and each scan visits all of them.
    fn update_all_pairs(
        stores: &mut Stores,
        running: &BTreeSet<PathBuf>,
        now: u64,
        window: u64,
        decay: f32,
    ) {
        for path in running {
            let id = stores.ensure_exe(ExeKey::new(path.clone()));
            stores.exes.get_mut(id).unwrap().last_seen_time = Some(now);
        }
        let ids: Vec<_> = stores.exes.iter().map(|(id, _)| id).collect();
        for &id in &ids {
            let exe = stores.exes.get_mut(id).unwrap();
            exe.running = running.contains(exe.key.path());
        }
        let running_ids: Vec<_> = ids
            .iter()
            .copied()
            .filter(|&id| stores.exes.get(id).unwrap().running)
            .collect();
        stores.active.update(running_ids.iter().copied(), now);
        stores.active.prune(now, window);
        let active = stores.active.exes();
        stores.markov.prune_inactive(&active);
        let is_running = |stores: &Stores, id| stores.exes.get(id).unwrap().running;
        let active: Vec<_> = active.into_iter().collect();
        for (i, &a) in active.iter().enumerate() {
            for &b in &active[i + 1..] {
                let key = EdgeKey::new(a, b);
                let state = MarkovState::from_running(
                    is_running(stores, key.a()),
                    is_running(stores, key.b()),
                );
                stores.ensure_markov_edge(key.a(), key.b(), now, state);
            }
        }
        let period = now.saturating_sub(stores.last_accounting_time);
        for &id in &running_ids {
            let exe = stores.exes.get_mut(id).unwrap();
            exe.total_running_time += period;
        }
        let flags: BTreeMap<_, _> = ids.iter().map(|&id| (id, is_running(stores, id))).collect();
        for (key, edge) in stores.markov.iter_mut() {
            let (a, b) = (flags[&key.a()], flags[&key.b()]);
            if a && b {
                edge.both_running_time += period;
            }
            edge.update_state(MarkovState::from_running(a, b), now, decay);
        }
        stores.last_accounting_time = now;
        stores.model_time = now;
    }

    proptest! {
        // The model update visits only the edges of exes that started,
        // stopped, joined or left the active set, so a scan costs one pass
        // over the active set instead of one over every pair of it. It must
        // still leave the model exactly as visiting every pair does, through
        // forgotten exes and restarts too, or predictions drift.
        #[test]
        fn the_model_update_matches_visiting_every_pair_of_active_exes(
            steps in prop::collection::vec(step_strategy(), 1..40),
        ) {
            let updater_for = |window: u64| {
                let mut config = Config::default();
                config.model.active_window = Duration::from_secs(window);
                config.model.half_life = Some(Duration::from_secs(60));
                (crate::observation::DefaultModelUpdater::new(&config), config.model.decay_factor())
            };
            let mut window = 150;
            let (mut updater, decay) = updater_for(window);
            let policy = Recording { id: 0, hits: Arc::new(AtomicU32::new(0)) };
            let paths: Vec<PathBuf> = (0..UPDATE_EXES).map(|i| PathBuf::from(format!("/usr/bin/app{i}"))).collect();

            let mut stores = Stores::default();
            let mut expected = Stores::default();
            let mut now = 0;
            for step in steps {
                match step {
                    Step::Scan { secs, running } => {
                        now += secs;
                        let running: BTreeSet<PathBuf> = paths
                            .iter()
                            .enumerate()
                            .filter(|(i, _)| running & (1 << i) != 0)
                            .map(|(_, path)| path.clone())
                            .collect();
                        let mut observation = vec![ObservationEvent::ObsBegin { time: now, scan_id: now }];
                        for (pid, path) in running.iter().enumerate() {
                            observation.push(ObservationEvent::ExeSeen { path: path.clone(), pid: pid as u32 + 1 });
                        }
                        observation.push(ObservationEvent::ObsEnd { time: now, scan_id: now, warnings: Vec::new() });

                        let before: BTreeSet<_> = model_by_path(&expected).3.into_keys().collect();
                        let delta = updater.apply(&mut stores, &observation, &policy).unwrap();
                        update_all_pairs(&mut expected, &running, now, window, decay);

                        let after: BTreeSet<_> = model_by_path(&expected).3.into_keys().collect();
                        let new_edges: BTreeSet<_> = delta
                            .new_edges
                            .iter()
                            .map(|(a, b)| {
                                let (a, b) = (a.path().clone(), b.path().clone());
                                if a < b { (a, b) } else { (b, a) }
                            })
                            .collect();
                        let expected_new: BTreeSet<_> = after.difference(&before).cloned().collect();
                        prop_assert_eq!(new_edges, expected_new, "new edges reported at {}", now);
                    }
                    Step::Forget(i) => {
                        for stores in [&mut stores, &mut expected] {
                            if let Some(id) = stores.exes.id_by_key(&ExeKey::new(paths[i].clone())) {
                                stores.remove_exe(id);
                            }
                        }
                    }
                    Step::Restart { window: new_window } => {
                        // A longer window brings back exes that have no
                        // edges yet; a shorter one drops some.
                        window = new_window;
                        updater = updater_for(window).0;
                        stores = PreloadEngine::stores_from_snapshot(PreloadEngine::snapshot_from_stores(&stores), window).unwrap();
                        expected = PreloadEngine::stores_from_snapshot(PreloadEngine::snapshot_from_stores(&expected), window).unwrap();
                    }
                }
                let (exes, active, _, edges) = model_by_path(&stores);
                let (expected_exes, expected_active, _, expected_edges) = model_by_path(&expected);
                prop_assert_eq!(exes, expected_exes, "exes at {}", now);
                prop_assert_eq!(active, expected_active, "active set at {}", now);
                prop_assert_eq!(edges, expected_edges, "edges at {}", now);
                prop_assert_eq!(stores.last_accounting_time, expected.last_accounting_time);
            }
        }
    }
}
