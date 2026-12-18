//! Replay driver: feeds a trace through the REAL DefaultModelUpdater /
//! DefaultAdmissionPolicy / GreedyPrefetchPlanner and any `Predictor`, and
//! scores the plan produced at tick t-1 against the launches at tick t.
//!
//! The driver mirrors `PreloadEngine::tick` (engine.rs): scan at model_time,
//! updater.apply, predict, plan, then model_time += cycle. Components are
//! called directly (synchronously) instead of through the async engine.

use crate::baselines::{SimPredictor, drop_zero_scores};
use crate::workload::{Tag, Trace};
use config::{Config, MemoryPolicy, SortStrategy};
use orchestrator::domain::{ExeKey, MapId, MapKey, MapSegment, MemStat};
use orchestrator::observation::{
    AdmissionPolicy, DefaultAdmissionPolicy, DefaultModelUpdater, ModelUpdater, Observation, ObservationEvent,
};
use orchestrator::prefetch::{GreedyPrefetchPlanner, PrefetchPlanner};
use orchestrator::stores::Stores;
use std::collections::{BTreeMap, HashSet};

pub const UNLIMITED: u64 = u64::MAX;

/// What the planner is fed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Mode {
    /// GreedyPrefetchPlanner as shipped: every known map is a candidate,
    /// score-0 maps fill any leftover budget.
    Shipped,
    /// What-if: only maps with score > 0.
    NonZero,
    /// What-if: score > 0 and not mapped by a currently running exe (those
    /// pages are almost certainly resident already).
    NonZeroCold,
}

impl Mode {
    pub const ALL: [Mode; 3] = [Mode::Shipped, Mode::NonZero, Mode::NonZeroCold];
    pub fn name(self) -> &'static str {
        match self {
            Mode::Shipped => "shipped planner (all maps are candidates)",
            Mode::NonZero => "what-if: only score>0 maps",
            Mode::NonZeroCold => "what-if: only score>0 maps not mapped by a running exe",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PlanCfg {
    pub budget_bytes: u64,
    pub mode: Mode,
}

pub fn budget_label(b: u64) -> String {
    if b == UNLIMITED {
        "unlimited".into()
    } else if b >= 1 << 30 {
        format!("{} GiB", b >> 30)
    } else {
        format!("{} MiB", b >> 20)
    }
}

pub struct Entry {
    pub label: String,
    pub predictor: Box<dyn SimPredictor>,
}

#[derive(Debug, Clone, Default)]
pub struct Acc {
    pub launches: u64,
    pub hits: u64,
    pub cov: f64,
    pub cold_launches: u64,
    pub cold_hits: u64,
    pub cold_cov: f64,
}

impl Acc {
    pub fn hit_rate(&self) -> f64 {
        ratio(self.hits as f64, self.launches as f64)
    }
    pub fn byte_cov(&self) -> f64 {
        ratio(self.cov, self.launches as f64)
    }
    pub fn cold_hit_rate(&self) -> f64 {
        ratio(self.cold_hits as f64, self.cold_launches as f64)
    }
    pub fn cold_cov(&self) -> f64 {
        ratio(self.cold_cov, self.cold_launches as f64)
    }
}

fn ratio(a: f64, b: f64) -> f64 {
    if b > 0.0 { a / b } else { f64::NAN }
}

#[derive(Debug, Clone, Default)]
pub struct Result {
    /// (entry label, plan cfg) -> per-tag accumulators
    pub by_tag: BTreeMap<(String, PlanCfg), BTreeMap<Tag, Acc>>,
    /// (entry label, plan cfg) -> per-app accumulators (app index)
    pub by_app: BTreeMap<(String, PlanCfg), BTreeMap<usize, Acc>>,
    pub plan_bytes: BTreeMap<(String, PlanCfg), (f64, u64)>,
    /// predictor CPU time: label -> (total ns, calls)
    pub predict_ns: BTreeMap<String, (u64, u64)>,
    pub updater_ns: (u64, u64),
    pub inadmissible_launches: u64,
    pub unknown_launches: u64,
    pub scored_launches: u64,
    pub edges_end: usize,
    pub exes_end: usize,
    pub maps_end: usize,
}

impl Result {
    pub fn total(&self, label: &str, pc: PlanCfg) -> Acc {
        let mut t = Acc::default();
        if let Some(m) = self.by_tag.get(&(label.to_string(), pc)) {
            for a in m.values() {
                t.launches += a.launches;
                t.hits += a.hits;
                t.cov += a.cov;
                t.cold_launches += a.cold_launches;
                t.cold_hits += a.cold_hits;
                t.cold_cov += a.cold_cov;
            }
        }
        t
    }
    pub fn tag(&self, label: &str, pc: PlanCfg, tag: Tag) -> Acc {
        self.by_tag
            .get(&(label.to_string(), pc))
            .and_then(|m| m.get(&tag).cloned())
            .unwrap_or_default()
    }
    pub fn app(&self, label: &str, pc: PlanCfg, app: usize) -> Acc {
        self.by_app
            .get(&(label.to_string(), pc))
            .and_then(|m| m.get(&app).cloned())
            .unwrap_or_default()
    }
    pub fn avg_plan_bytes(&self, label: &str, pc: PlanCfg) -> f64 {
        self.plan_bytes
            .get(&(label.to_string(), pc))
            .map(|(s, n)| s / (*n).max(1) as f64)
            .unwrap_or(f64::NAN)
    }
    pub fn avg_predict_us(&self, label: &str) -> f64 {
        self.predict_ns
            .get(label)
            .map(|(s, n)| *s as f64 / (*n).max(1) as f64 / 1000.0)
            .unwrap_or(f64::NAN)
    }
}

pub fn thread_cpu_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes into the provided timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// Config used for the planner: budget = 100% of MemFree, and we feed
/// MemFree = budget. Sort strategy None (synthetic paths don't exist on disk;
/// sorting only changes I/O order, not the selected set).
pub fn planner_config() -> Config {
    let mut c = Config::default();
    c.model.memory = MemoryPolicy { memtotal: 0, memfree: 100, memcached: 0 };
    c.system.sortstrategy = SortStrategy::None;
    c
}

pub fn memstat_for_budget(budget_bytes: u64) -> MemStat {
    let kb = if budget_bytes == UNLIMITED { 1u64 << 40 } else { budget_bytes / 1024 };
    MemStat { total: kb, free: kb, cached: 0, pagein: 0, pageout: 0 }
}

pub struct ReplayOpts {
    /// Launches before this tick are not scored (and no plans are made).
    pub warmup_ticks: u64,
    /// Stop after this many ticks (None = whole trace).
    pub max_ticks: Option<u64>,
    /// Sample plan size every N ticks (post-warmup).
    pub plan_sample_every: u64,
    pub plan_cfgs: Vec<PlanCfg>,
}

pub fn run(
    trace: &Trace,
    model_cfg: &Config,
    updater: Option<Box<dyn ModelUpdater>>,
    entries: &[Entry],
    opts: &ReplayOpts,
) -> Result {
    let mut cfg = model_cfg.clone();
    // Disable the wall-clock-TTL rejection cache (pure function of path anyway).
    cfg.system.policy_cache_capacity = 0;
    let admission = DefaultAdmissionPolicy::new(&cfg);
    let mut updater = updater.unwrap_or_else(|| Box::new(DefaultModelUpdater::new(&cfg)));
    let planner = GreedyPrefetchPlanner::new(&planner_config());
    let cycle = cfg.model.cycle.as_secs();
    assert_eq!(cycle, trace.cycle, "trace cycle must match model.cycle");

    let mut stores = Stores::default();
    let napps = trace.apps.len();
    let mut running = vec![false; napps];
    let mut map_refcount = vec![0u32; trace.maps.len()];
    let mut map_id_cache: Vec<Option<MapId>> = vec![None; trace.maps.len()];
    let exe_keys: Vec<ExeKey> = trace.apps.iter().map(|a| ExeKey::new(a.exe.clone())).collect();
    let warmup_tick = opts.warmup_ticks;
    // Static admissibility under the configured exe/map prefixes and minsize.
    let admissible: Vec<bool> = trace
        .apps
        .iter()
        .map(|a| {
            let mapped: u64 = a
                .maps
                .iter()
                .filter(|&&m| admission.allow_map(&trace.maps[m].path))
                .map(|&m| trace.maps[m].len)
                .sum();
            admission.allow_exe(&a.exe) && mapped >= cfg.model.minsize
        })
        .collect();

    let mut res = Result::default();
    // Pending plans from previous tick: (entry, plancfg) -> set of MapIds.
    let mut pending: Vec<Vec<HashSet<MapId>>> = Vec::new();
    let mut pending_valid = false;

    let end = opts.max_ticks.unwrap_or(trace.ticks).min(trace.ticks);
    for t in 0..end {
        // --- 1. Score launches at t against plans made at t-1. ---
        if t >= warmup_tick && pending_valid && !trace.starts[t as usize].is_empty() {
            for &(ai, tag) in &trace.starts[t as usize] {
                if !admissible[ai] {
                    res.inadmissible_launches += 1;
                    continue;
                }
                if stores.exes.id_by_key(&exe_keys[ai]).is_none() {
                    // First-ever run: no model can know its maps yet.
                    res.unknown_launches += 1;
                    continue;
                }
                res.scored_launches += 1;
                let app = &trace.apps[ai];
                let mut total = 0u64;
                let mut cold_total = 0u64;
                for &m in &app.maps {
                    total += trace.maps[m].len;
                    if map_refcount[m] == 0 {
                        cold_total += trace.maps[m].len;
                    }
                }
                for (ei, e) in entries.iter().enumerate() {
                    for (pi, pc) in opts.plan_cfgs.iter().enumerate() {
                        let plan = &pending[ei][pi];
                        let mut got = 0u64;
                        let mut cold_got = 0u64;
                        for &m in &app.maps {
                            let mid = map_id_cache[m].or_else(|| {
                                let id = stores.maps.id_by_key(&MapKey::new(
                                    trace.maps[m].path.clone(),
                                    trace.maps[m].offset,
                                    trace.maps[m].len,
                                ));
                                map_id_cache[m] = id;
                                id
                            });
                            if let Some(mid) = mid
                                && plan.contains(&mid)
                            {
                                got += trace.maps[m].len;
                                if map_refcount[m] == 0 {
                                    cold_got += trace.maps[m].len;
                                }
                            }
                        }
                        let k = (e.label.clone(), *pc);
                        for acc in [
                            res.by_tag.entry(k.clone()).or_default().entry(tag).or_default(),
                            res.by_app.entry(k).or_default().entry(ai).or_default(),
                        ] {
                            acc.launches += 1;
                            acc.hits += (got == total) as u64;
                            acc.cov += got as f64 / total.max(1) as f64;
                            if cold_total > 0 {
                                acc.cold_launches += 1;
                                acc.cold_hits += (cold_got == cold_total) as u64;
                                acc.cold_cov += cold_got as f64 / cold_total as f64;
                            }
                        }
                    }
                }
            }
        }

        // --- 2. Advance ground truth to tick t. ---
        for &ai in &trace.stops[t as usize] {
            if running[ai] {
                running[ai] = false;
                for &m in &trace.apps[ai].maps {
                    map_refcount[m] -= 1;
                }
            }
        }
        for &(ai, _) in &trace.starts[t as usize] {
            if !running[ai] {
                running[ai] = true;
                for &m in &trace.apps[ai].maps {
                    map_refcount[m] += 1;
                }
            }
        }

        // --- 3. Scan + real model update. ---
        let now = stores.model_time;
        let mut obs: Observation = Vec::with_capacity(256);
        obs.push(ObservationEvent::ObsBegin { time: now, scan_id: t + 1 });
        for (ai, app) in trace.apps.iter().enumerate() {
            if !running[ai] {
                continue;
            }
            obs.push(ObservationEvent::ExeSeen { path: app.exe.clone(), pid: 1000 + ai as u32 });
            for &m in &app.maps {
                let md = &trace.maps[m];
                obs.push(ObservationEvent::MapSeen {
                    exe_path: app.exe.clone(),
                    map: MapSegment::new(md.path.clone(), md.offset, md.len, now),
                });
            }
        }
        obs.push(ObservationEvent::MemStat { mem: memstat_for_budget(UNLIMITED) });
        obs.push(ObservationEvent::ObsEnd { time: now, scan_id: t + 1, warnings: Vec::new() });

        let u0 = thread_cpu_ns();
        updater.apply(&mut stores, &obs, &admission).expect("updater");
        res.updater_ns.0 += thread_cpu_ns() - u0;
        res.updater_ns.1 += 1;

        for e in entries {
            e.predictor.observe(&stores);
        }

        // --- 4. Predict + plan, only when needed for scoring/sampling. ---
        let next = t + 1;
        let launch_next = next < trace.ticks && !trace.starts[next as usize].is_empty();
        let sample = t >= warmup_tick && t % opts.plan_sample_every == 0;
        pending_valid = false;
        if next >= warmup_tick && (launch_next || sample) {
            pending.clear();
            let resident: HashSet<MapId> = if opts.plan_cfgs.iter().any(|p| p.mode == Mode::NonZeroCold) {
                stores
                    .exes
                    .iter()
                    .filter(|(_, e)| e.running)
                    .flat_map(|(id, _)| stores.exe_maps.maps_for_exe(id))
                    .collect()
            } else {
                HashSet::new()
            };
            for e in entries {
                let c0 = thread_cpu_ns();
                let pred = e.predictor.predict(&stores);
                let dt = thread_cpu_ns() - c0;
                let pn = res.predict_ns.entry(e.label.clone()).or_default();
                pn.0 += dt;
                pn.1 += 1;
                let nonzero = drop_zero_scores(pred.clone());
                let mut cold = nonzero.clone();
                cold.map_scores.retain(|id, _| !resident.contains(id));
                let mut plans = Vec::new();
                for pc in &opts.plan_cfgs {
                    let p = match pc.mode {
                        Mode::Shipped => &pred,
                        Mode::NonZero => &nonzero,
                        Mode::NonZeroCold => &cold,
                    };
                    let plan = planner.plan(p, &stores, &memstat_for_budget(pc.budget_bytes));
                    if sample {
                        let pb = res.plan_bytes.entry((e.label.clone(), *pc)).or_default();
                        pb.0 += plan.total_bytes as f64;
                        pb.1 += 1;
                    }
                    plans.push(plan.maps.into_iter().collect::<HashSet<_>>());
                }
                pending.push(plans);
            }
            pending_valid = true;
        }

        // --- 5. Advance model time (engine.rs does this after prefetch). ---
        stores.model_time = stores.model_time.saturating_add(cycle);
    }

    res.edges_end = stores.markov.iter().count();
    res.exes_end = stores.exes.iter().count();
    res.maps_end = stores.maps.iter().count();
    res
}

/// Default-config planner budget for a given MemStat (kB), for reporting.
pub fn default_budget_bytes(policy: MemoryPolicy, mem: MemStat) -> u64 {
    let mut c = Config::default();
    c.model.memory = policy;
    c.system.sortstrategy = SortStrategy::None;
    let planner = GreedyPrefetchPlanner::new(&c);
    let p = orchestrator::prediction::Prediction::default();
    planner.plan(&p, &Stores::default(), &mem).budget_bytes
}
