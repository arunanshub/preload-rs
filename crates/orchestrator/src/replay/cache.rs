#![forbid(unsafe_code)]

use crate::metrics::ResidencyProbe;
use crate::prefetch::{PrefetchPlan, PrefetchReport, Prefetcher};
use crate::stores::Stores;
use async_trait::async_trait;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// A page cache for replays that holds exactly what the last prefetch plan
/// would read.
///
/// As the prefetcher it records the byte ranges each plan reads (the touched
/// parts of a map, or the whole map); as the residency probe it reports the
/// bytes of a range that those ranges cover. A replay's hit rate is then the
/// share of each launch's bytes that the prediction just before it covered.
/// It ignores what a real cache would keep from earlier plans or other
/// programs, so it scores the predictor alone.
#[derive(Debug, Clone, Default)]
pub struct SimulatedCache {
    planned: Arc<Mutex<Planned>>,
}

/// For each file, the sorted, disjoint `(start, end)` ranges planned.
type Planned = HashMap<PathBuf, Vec<(u64, u64)>>;

#[async_trait]
impl Prefetcher for SimulatedCache {
    async fn execute(&self, plan: &PrefetchPlan, stores: &Stores) -> PrefetchReport {
        let mut planned = Planned::new();
        let mut num_maps = 0;
        for map in plan.maps.iter().filter_map(|id| stores.maps.get(*id)) {
            num_maps += 1;
            let ranges = planned.entry(map.path.clone()).or_default();
            for (offset, length) in map.needed_ranges() {
                ranges.push((offset, offset.saturating_add(length)));
            }
        }
        for ranges in planned.values_mut() {
            *ranges = merge(std::mem::take(ranges));
        }
        let report = PrefetchReport {
            num_maps,
            total_bytes: plan.total_bytes,
            failures: Vec::new(),
            deferred: 0,
        };
        *self.planned.lock().unwrap_or_else(|e| e.into_inner()) = planned;
        report
    }
}

impl ResidencyProbe for SimulatedCache {
    fn resident_bytes(&self, path: &Path, ranges: &[(u64, u64)]) -> io::Result<Vec<u64>> {
        let planned = self.planned.lock().unwrap_or_else(|e| e.into_inner());
        let file = planned.get(path).map(Vec::as_slice).unwrap_or_default();
        Ok(ranges
            .iter()
            .map(|&(offset, length)| {
                let end = offset.saturating_add(length);
                file.iter()
                    .map(|&(start, stop)| stop.min(end).saturating_sub(start.max(offset)))
                    .sum()
            })
            .collect())
    }
}

/// Sort `(start, end)` ranges and merge those that overlap or touch.
fn merge(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.sort_unstable();
    let mut merged: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        match merged.last_mut() {
            Some((_, last_end)) if start <= *last_end => *last_end = (*last_end).max(end),
            _ => merged.push((start, end)),
        }
    }
    merged
}
