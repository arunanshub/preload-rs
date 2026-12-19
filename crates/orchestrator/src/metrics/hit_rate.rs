#![forbid(unsafe_code)]

use super::ResidencyProbe;
use crate::domain::{ExeKey, MapId};
use crate::stores::Stores;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use tracing::warn;

/// A map and the byte ranges of its file that an app needs from it.
type MapRanges = (MapId, Vec<(u64, u64)>);

/// How much of an app's mapped files was in the page cache when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchHit {
    pub exe: ExeKey,
    /// Bytes the app needs from the maps the model knew for it before it
    /// started: the parts it was seen to touch, or whole maps not yet sampled.
    pub mapped_bytes: u64,
    /// The part of `mapped_bytes` that was in the page cache.
    pub resident_bytes: u64,
}

/// Launch hits added up since the daemon started.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HitRateTotals {
    pub launches: u64,
    pub mapped_bytes: u64,
    pub resident_bytes: u64,
}

/// Measures how much of each app's files was already in memory when it
/// started, which is what prefetching tries to achieve.
///
/// After each prefetch, [`sample`](Self::sample) records the residency of the
/// maps of every app that is not running. When the next scan finds that one
/// of them has started, [`score`](Self::score) reports that sample. Apps
/// that start for the first time have no sample and are not scored.
#[derive(Debug, Default)]
pub struct HitRateTracker {
    /// Resident bytes of each map at the last sample.
    sample: HashMap<MapId, u64>,
    totals: HitRateTotals,
    unsupported: bool,
}

impl HitRateTracker {
    /// Record the residency of the maps of every exe that is not running.
    ///
    /// A map whose file cannot be read is left out. If the probe reports that
    /// residency is unsupported, sampling stops for good.
    pub fn sample(&mut self, stores: &Stores, probe: &dyn ResidencyProbe) {
        self.sample.clear();
        if self.unsupported {
            return;
        }

        // Group the maps by file, so each file is opened once.
        let mut by_path: HashMap<&Path, Vec<MapRanges>> = HashMap::new();
        for (exe_id, exe) in stores.exes.iter() {
            if exe.running {
                continue;
            }
            for map_id in stores.exe_maps.maps_for_exe(exe_id) {
                if let Some(map) = stores.maps.get(map_id) {
                    let maps = by_path.entry(map.path.as_path()).or_default();
                    if !maps.iter().any(|(id, _)| *id == map_id) {
                        maps.push((map_id, map.needed_ranges()));
                    }
                }
            }
        }

        for (path, maps) in by_path {
            let ranges: Vec<(u64, u64)> = maps
                .iter()
                .flat_map(|(_, ranges)| ranges.iter().copied())
                .collect();
            match probe.resident_bytes(path, &ranges) {
                Ok(resident) => {
                    let mut resident = resident.into_iter();
                    for (id, ranges) in &maps {
                        let bytes = resident.by_ref().take(ranges.len()).sum();
                        self.sample.insert(*id, bytes);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Unsupported => {
                    warn!(%err, "not measuring the prefetch hit rate");
                    self.unsupported = true;
                    self.sample.clear();
                    return;
                }
                // The file is gone or unreadable: leave its maps out.
                Err(_) => {}
            }
        }
    }

    /// Score each exe in `started` against the last sample, and add the
    /// scores to the totals. Exes with no sampled maps are skipped.
    pub fn score(&mut self, stores: &Stores, started: &[ExeKey]) -> Vec<LaunchHit> {
        let mut hits = Vec::new();
        for exe in started {
            let Some(exe_id) = stores.exes.id_by_key(exe) else {
                continue;
            };
            let mut mapped_bytes = 0u64;
            let mut resident_bytes = 0u64;
            let mut sampled = false;
            for map_id in stores.exe_maps.maps_for_exe(exe_id) {
                if let (Some(resident), Some(map)) =
                    (self.sample.get(&map_id), stores.maps.get(map_id))
                {
                    sampled = true;
                    mapped_bytes = mapped_bytes.saturating_add(map.needed_bytes());
                    resident_bytes = resident_bytes.saturating_add(*resident);
                }
            }
            if !sampled {
                continue;
            }
            self.totals.launches += 1;
            self.totals.mapped_bytes = self.totals.mapped_bytes.saturating_add(mapped_bytes);
            self.totals.resident_bytes = self.totals.resident_bytes.saturating_add(resident_bytes);
            hits.push(LaunchHit {
                exe: exe.clone(),
                mapped_bytes,
                resident_bytes,
            });
        }
        hits
    }

    /// Drop the last sample, so that no launch is scored against it.
    pub fn discard_sample(&mut self) {
        self.sample.clear();
    }

    pub fn totals(&self) -> HitRateTotals {
        self.totals
    }
}
