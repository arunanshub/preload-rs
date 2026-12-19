#![forbid(unsafe_code)]

mod active_set;
mod edge_key;
mod exe_map_index;
mod exe_store;
mod map_store;
mod markov_graph;

pub use active_set::ActiveSet;
pub use edge_key::EdgeKey;
pub use exe_map_index::ExeMapIndex;
pub use exe_store::ExeStore;
pub use map_store::MapStore;
pub use markov_graph::MarkovGraph;

use crate::domain::{Exe, ExeId, ExeKey, HourCounts, HourOfWeek, MapId, MapSegment, MarkovState};
use std::path::Path;

#[derive(Debug, Default)]
pub struct Stores {
    pub exes: ExeStore,
    pub maps: MapStore,
    pub exe_maps: ExeMapIndex,
    pub markov: MarkovGraph,
    pub active: ActiveSet,
    pub model_time: u64,
    pub last_accounting_time: u64,
    /// Scans in each hour of the local week, fading like the launch counts
    /// of each exe. Dividing one by the other gives how often an exe starts
    /// in that hour.
    pub scans_by_hour: HourCounts,
    /// The hour of the local week of the latest scan, if the scanner knew it.
    pub local_hour: Option<HourOfWeek>,
}

impl Stores {
    pub fn ensure_exe(&mut self, key: ExeKey) -> ExeId {
        self.exes.ensure(key)
    }

    pub fn ensure_map(&mut self, segment: MapSegment) -> MapId {
        self.maps.ensure(segment)
    }

    pub fn ensure_map_with_flag(&mut self, segment: MapSegment) -> (MapId, bool) {
        self.maps.ensure_with_flag(segment)
    }

    pub fn attach_map(&mut self, exe_id: ExeId, map_id: MapId) {
        self.exe_maps.attach(exe_id, map_id);
    }

    pub fn ensure_markov_edge(&mut self, a: ExeId, b: ExeId, now: u64, state: MarkovState) -> bool {
        self.markov.ensure_edge(a, b, now, state)
    }

    /// Remove an exe together with its map attachments, Markov edges and
    /// active-set entry. Maps it used stay; see [`Stores::prune_missing_files`].
    pub fn remove_exe(&mut self, exe_id: ExeId) -> Option<Exe> {
        let exe = self.exes.remove(exe_id)?;
        self.exe_maps.remove_exe(exe_id);
        self.markov.remove_exe(exe_id);
        self.active.remove(exe_id);
        Some(exe)
    }

    /// Remove a map and detach it from every exe.
    pub fn remove_map(&mut self, map_id: MapId) -> Option<MapSegment> {
        let map = self.maps.remove(map_id)?;
        self.exe_maps.remove_map(map_id);
        Some(map)
    }

    /// Forget exes and maps whose files no longer exist, e.g. after a package
    /// upgrade replaced `libfoo.so.1.2` with `libfoo.so.1.3` or an app was
    /// uninstalled. Maps left without any exe are removed too.
    ///
    /// `exists` is injected so tests do not depend on the real filesystem.
    pub fn prune_missing_files(&mut self, exists: impl Fn(&Path) -> bool) -> PruneReport {
        let mut report = PruneReport::default();

        let missing_exes: Vec<ExeId> = self
            .exes
            .iter()
            .filter(|(_, exe)| !exists(exe.key.path()))
            .map(|(id, _)| id)
            .collect();
        for exe_id in missing_exes {
            if self.remove_exe(exe_id).is_some() {
                report.exes += 1;
            }
        }

        let dead_maps: Vec<MapId> = self
            .maps
            .iter()
            .filter(|(id, map)| !self.exe_maps.is_attached(*id) || !exists(&map.path))
            .map(|(id, _)| id)
            .collect();
        for map_id in dead_maps {
            if self.remove_map(map_id).is_some() {
                report.maps += 1;
            }
        }

        report
    }
}

/// What [`Stores::prune_missing_files`] removed.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PruneReport {
    pub exes: usize,
    pub maps: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    proptest! {
        #[test]
        fn prune_missing_files_leaves_no_dangling_references(
            exe_count in 1usize..8,
            map_count in 1usize..12,
            attachments in prop::collection::vec((0u8..8, 0u8..12), 0..40),
            missing_exes in prop::collection::vec(any::<bool>(), 8),
            missing_maps in prop::collection::vec(any::<bool>(), 12),
        ) {
            let mut stores = Stores::default();
            let exes: Vec<_> = (0..exe_count)
                .map(|i| stores.ensure_exe(ExeKey::new(format!("/exe/{i}"))))
                .collect();
            let maps: Vec<_> = (0..map_count)
                .map(|i| stores.ensure_map(MapSegment::new(format!("/map/{i}"), 0, 4096, 0)))
                .collect();
            for (e, m) in attachments {
                stores.attach_map(exes[e as usize % exe_count], maps[m as usize % map_count]);
            }
            for (i, a) in exes.iter().enumerate() {
                for b in &exes[i + 1..] {
                    stores.ensure_markov_edge(*a, *b, 0, MarkovState::Neither);
                }
                stores.active.update([*a], 0);
            }

            let gone: HashSet<PathBuf> = (0..exe_count)
                .filter(|i| missing_exes[*i])
                .map(|i| PathBuf::from(format!("/exe/{i}")))
                .chain((0..map_count).filter(|i| missing_maps[*i]).map(|i| PathBuf::from(format!("/map/{i}"))))
                .collect();
            stores.prune_missing_files(|path| !gone.contains(path));

            for (id, exe) in stores.exes.iter() {
                prop_assert!(!gone.contains(exe.key.path()));
                prop_assert_eq!(stores.exes.id_by_key(&exe.key), Some(id));
                for map_id in stores.exe_maps.maps_for_exe(id) {
                    prop_assert!(stores.maps.get(map_id).is_some());
                }
            }
            for (id, map) in stores.maps.iter() {
                prop_assert!(!gone.contains(&map.path));
                prop_assert!(stores.exe_maps.is_attached(id), "orphan map kept");
                for exe_id in stores.exe_maps.exes_for_map(id) {
                    prop_assert!(stores.exes.get(exe_id).is_some());
                }
            }
            for (key, _) in stores.markov.iter() {
                prop_assert!(stores.exes.get(key.a()).is_some() && stores.exes.get(key.b()).is_some());
            }
            for exe_id in stores.active.exes() {
                prop_assert!(stores.exes.get(exe_id).is_some());
            }
        }
    }
}
