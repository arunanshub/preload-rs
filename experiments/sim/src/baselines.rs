//! Baseline predictors, all implemented via orchestrator's `Predictor` trait.
//!
//! Stateful baselines learn from the `Stores` they are shown: the driver calls
//! `Observe::observe(&stores)` once per tick right after the real model
//! updater ran, so they see exactly what MarkovPredictor sees.

use orchestrator::domain::{ExeId, ExeKey};
use orchestrator::prediction::{MarkovPredictor, Prediction, Predictor};
use orchestrator::stores::Stores;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

const DAY: f64 = 86_400.0;

/// Per-tick learning hook for stateful baselines.
pub trait Observe {
    fn observe(&self, _stores: &Stores) {}
}

pub trait SimPredictor: Predictor + Observe {}
impl<T: Predictor + Observe> SimPredictor for T {}

impl Observe for MarkovPredictor {}

/// Pr(map needed) = 1 - prod(1 - Pr(exe starts)) over exes using the map
/// (same formula as MarkovPredictor, predictor.rs:127-135).
pub fn with_map_scores(stores: &Stores, exe_scores: HashMap<ExeId, f32>) -> Prediction {
    let mut map_scores = HashMap::new();
    for (map_id, _) in stores.maps.iter() {
        let mut not_needed = 1.0f32;
        for exe in stores.exe_maps.exes_for_map(map_id) {
            not_needed *= 1.0 - exe_scores.get(&exe).copied().unwrap_or(0.0);
        }
        map_scores.insert(map_id, (1.0 - not_needed).clamp(0.0, 1.0));
    }
    Prediction { exe_scores, map_scores }
}

/// Tracks launches (not-running -> running transitions) seen in the stores.
#[derive(Default)]
struct LaunchTracker {
    prev_running: HashSet<ExeId>,
}

impl LaunchTracker {
    fn launches(&mut self, stores: &Stores) -> Vec<ExeId> {
        let mut out = Vec::new();
        let mut now_running = HashSet::new();
        for (id, exe) in stores.exes.iter() {
            if exe.running {
                now_running.insert(id);
                if !self.prev_running.contains(&id) {
                    out.push(id);
                }
            }
        }
        self.prev_running = now_running;
        out
    }
}

// ---------------------------------------------------------------------------
// (i) Naive: prefetch everything ever seen.
// ---------------------------------------------------------------------------
pub struct Naive;
impl Observe for Naive {}
impl Predictor for Naive {
    fn predict(&self, stores: &Stores) -> Prediction {
        let mut p = Prediction::default();
        for (id, _) in stores.maps.iter() {
            p.map_scores.insert(id, 1.0);
        }
        p
    }
}

// ---------------------------------------------------------------------------
// (ii) Frequency: exponentially decayed launch count.
// ---------------------------------------------------------------------------
pub struct Frequency {
    lambda: f64, // per second
    cycle: f64,
    st: Mutex<(LaunchTracker, HashMap<ExeId, (f64, u64)>)>,
}
impl Frequency {
    pub fn new(half_life_secs: f64, cycle: u64) -> Self {
        Self { lambda: 2f64.ln() / half_life_secs, cycle: cycle as f64, st: Mutex::default() }
    }
}
impl Observe for Frequency {
    fn observe(&self, stores: &Stores) {
        let mut st = self.st.lock().unwrap();
        let now = stores.model_time;
        for id in st.0.launches(stores) {
            let e = st.1.entry(id).or_insert((0.0, now));
            let dt = now.saturating_sub(e.1) as f64;
            e.0 = e.0 * (-self.lambda * dt).exp() + 1.0;
            e.1 = now;
        }
    }
}
impl Predictor for Frequency {
    fn predict(&self, stores: &Stores) -> Prediction {
        let st = self.st.lock().unwrap();
        let now = stores.model_time;
        let mut scores = HashMap::new();
        for (id, exe) in stores.exes.iter() {
            let p = if exe.running {
                0.0
            } else if let Some((c, t)) = st.1.get(&id) {
                let c = c * (-self.lambda * now.saturating_sub(*t) as f64).exp();
                // steady-state launch rate per cycle
                (c * self.lambda * self.cycle).min(1.0) as f32
            } else {
                0.0
            };
            scores.insert(id, p);
        }
        with_map_scores(stores, scores)
    }
}

// ---------------------------------------------------------------------------
// (iii) Recency (MRU): rank non-running exes by when they were last running.
// ---------------------------------------------------------------------------
pub struct Recency;
impl Observe for Recency {}
impl Predictor for Recency {
    fn predict(&self, stores: &Stores) -> Prediction {
        let mut idle: Vec<(ExeId, u64)> = stores
            .exes
            .iter()
            .filter(|(_, e)| !e.running)
            .map(|(id, e)| (id, e.last_seen_time.unwrap_or(0)))
            .collect();
        idle.sort_by(|a, b| b.1.cmp(&a.1));
        let mut scores: HashMap<ExeId, f32> = stores.exes.iter().map(|(id, _)| (id, 0.0)).collect();
        for (rank, (id, _)) in idle.iter().enumerate() {
            scores.insert(*id, 1.0 / (rank as f32 + 2.0));
        }
        with_map_scores(stores, scores)
    }
}

// ---------------------------------------------------------------------------
// (iv) Time-of-day prior: launches per hour-of-day (or hour-of-week) bucket.
// ---------------------------------------------------------------------------
pub struct TimeOfDay {
    cycle: u64,
    weekly: bool,
    st: Mutex<(LaunchTracker, HashMap<ExeId, Vec<f64>>, Option<u64>)>,
}
impl TimeOfDay {
    pub fn new(cycle: u64, weekly: bool) -> Self {
        Self { cycle, weekly, st: Mutex::default() }
    }
    fn nbuckets(&self) -> usize {
        if self.weekly { 168 } else { 24 }
    }
    fn bucket(&self, t: u64) -> usize {
        let h = (t / 3600) as usize;
        if self.weekly { h % 168 } else { h % 24 }
    }
    pub fn exe_scores(&self, stores: &Stores) -> HashMap<ExeId, f32> {
        let st = self.st.lock().unwrap();
        let now = stores.model_time;
        let start = st.2.unwrap_or(now);
        let period = if self.weekly { 7.0 * DAY } else { DAY };
        let periods = ((now - start) as f64 / period).max(1.0);
        let n = self.nbuckets();
        let next = now + self.cycle;
        let b = self.bucket(next);
        let ticks_per_bucket = 3600.0 / self.cycle as f64;
        let mut scores = HashMap::new();
        for (id, exe) in stores.exes.iter() {
            let p = if exe.running {
                0.0
            } else if let Some(h) = st.1.get(&id) {
                // Smooth with neighbouring buckets (launch-time jitter).
                let c = h[b] + 0.5 * (h[(b + n - 1) % n] + h[(b + 1) % n]);
                (c / (2.0 * periods * ticks_per_bucket)).min(1.0) as f32
            } else {
                0.0
            };
            scores.insert(id, p);
        }
        scores
    }
}
impl Observe for TimeOfDay {
    fn observe(&self, stores: &Stores) {
        let n = self.nbuckets();
        let b = self.bucket(stores.model_time);
        let mut st = self.st.lock().unwrap();
        if st.2.is_none() {
            st.2 = Some(stores.model_time);
        }
        for id in st.0.launches(stores) {
            st.1.entry(id).or_insert_with(|| vec![0.0; n])[b] += 1.0;
        }
    }
}
impl Predictor for TimeOfDay {
    fn predict(&self, stores: &Stores) -> Prediction {
        let s = self.exe_scores(stores);
        with_map_scores(stores, s)
    }
}

// ---------------------------------------------------------------------------
// (v) Oracle: exactly the apps that launch next cycle.
// ---------------------------------------------------------------------------
pub struct Oracle {
    pub cycle: u64,
    /// For each tick, exe paths that launch at that tick.
    pub launches: Arc<Vec<Vec<ExeKey>>>,
}
impl Observe for Oracle {}
impl Predictor for Oracle {
    fn predict(&self, stores: &Stores) -> Prediction {
        let next = (stores.model_time / self.cycle + 1) as usize;
        let mut scores: HashMap<ExeId, f32> = stores.exes.iter().map(|(id, _)| (id, 0.0)).collect();
        if let Some(keys) = self.launches.get(next) {
            for k in keys {
                if let Some(id) = stores.exes.id_by_key(k) {
                    scores.insert(id, 1.0);
                }
            }
        }
        with_map_scores(stores, scores)
    }
}

// ---------------------------------------------------------------------------
// (vi) Blend: noisy-OR of Markov and time-of-day exe probabilities.
// ---------------------------------------------------------------------------
/// Noisy-OR of the Markov exe probability and one or more time priors
/// (hour-of-day and/or hour-of-week).
pub struct Blend {
    pub markov: MarkovPredictor,
    pub priors: Vec<TimeOfDay>,
}
impl Observe for Blend {
    fn observe(&self, stores: &Stores) {
        for p in &self.priors {
            p.observe(stores);
        }
    }
}
impl Predictor for Blend {
    fn predict(&self, stores: &Stores) -> Prediction {
        let m = self.markov.predict(stores).exe_scores;
        let priors: Vec<HashMap<ExeId, f32>> = self.priors.iter().map(|p| p.exe_scores(stores)).collect();
        let mut scores = HashMap::new();
        for (id, _) in stores.exes.iter() {
            let mut not = 1.0 - m.get(&id).copied().unwrap_or(0.0);
            for p in &priors {
                not *= 1.0 - p.get(&id).copied().unwrap_or(0.0);
            }
            scores.insert(id, 1.0 - not);
        }
        with_map_scores(stores, scores)
    }
}

/// Wrapper that drops zero-probability maps before planning (the shipped
/// planner otherwise fills leftover budget with score-0 maps).
pub fn drop_zero_scores(mut p: Prediction) -> Prediction {
    p.map_scores.retain(|_, s| *s > 0.0);
    p
}
