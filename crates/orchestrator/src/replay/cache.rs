#![forbid(unsafe_code)]

use crate::domain::MapKey;
use crate::metrics::ResidencyProbe;
use crate::prefetch::{PrefetchPlan, PrefetchReport, Prefetcher};
use crate::stores::Stores;
use async_trait::async_trait;
use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// A page cache for replays that holds exactly the maps of the last prefetch
/// plan.
///
/// As the prefetcher it records each plan; as the residency probe it reports
/// a map as fully resident if that plan held it, and not at all otherwise. A
/// replay's hit rate is then the share of each launch's bytes that the
/// prediction just before it covered. It ignores what a real cache would keep
/// from earlier plans or other programs, so it scores the predictor alone.
#[derive(Debug, Clone, Default)]
pub struct SimulatedCache {
    planned: Arc<Mutex<HashSet<MapKey>>>,
}

#[async_trait]
impl Prefetcher for SimulatedCache {
    async fn execute(&self, plan: &PrefetchPlan, stores: &Stores) -> PrefetchReport {
        let keys: HashSet<MapKey> = plan
            .maps
            .iter()
            .filter_map(|id| stores.maps.get(*id))
            .map(|map| map.key())
            .collect();
        let report = PrefetchReport {
            num_maps: keys.len(),
            total_bytes: plan.total_bytes,
            failures: Vec::new(),
            deferred: 0,
        };
        *self.planned.lock().unwrap_or_else(|e| e.into_inner()) = keys;
        report
    }
}

impl ResidencyProbe for SimulatedCache {
    fn resident_bytes(&self, path: &Path, ranges: &[(u64, u64)]) -> io::Result<Vec<u64>> {
        let planned = self.planned.lock().unwrap_or_else(|e| e.into_inner());
        Ok(ranges
            .iter()
            .map(|&(offset, length)| {
                if planned.contains(&MapKey::new(path, offset, length)) {
                    length
                } else {
                    0
                }
            })
            .collect())
    }
}
