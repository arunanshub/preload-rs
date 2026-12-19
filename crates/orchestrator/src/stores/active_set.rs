#![forbid(unsafe_code)]

use crate::domain::ExeId;
use std::collections::{HashMap, HashSet};

/// The exes seen within the active window. The Markov graph keeps an edge
/// for each pair of them.
#[derive(Debug, Default)]
pub struct ActiveSet {
    last_seen: HashMap<ExeId, u64>,
    /// Exes that entered the set since the last [`take_joined`](Self::take_joined).
    /// After a restore that is every exe in it.
    joined: HashSet<ExeId>,
}

impl ActiveSet {
    pub fn update(&mut self, active_now: impl IntoIterator<Item = ExeId>, now: u64) {
        for exe_id in active_now {
            if self.last_seen.insert(exe_id, now).is_none() {
                self.joined.insert(exe_id);
            }
        }
    }

    pub fn prune(&mut self, now: u64, window: u64) -> HashSet<ExeId> {
        let mut removed = HashSet::new();
        self.last_seen.retain(|exe_id, last| {
            if now.saturating_sub(*last) > window {
                removed.insert(*exe_id);
                false
            } else {
                true
            }
        });
        self.joined.retain(|exe_id| !removed.contains(exe_id));
        removed
    }

    pub fn remove(&mut self, exe_id: ExeId) {
        self.last_seen.remove(&exe_id);
        self.joined.remove(&exe_id);
    }

    /// The exes that entered the set since the last call. Their edges to the
    /// rest of the set may be missing or out of date.
    pub fn take_joined(&mut self) -> HashSet<ExeId> {
        std::mem::take(&mut self.joined)
    }

    pub fn exes(&self) -> HashSet<ExeId> {
        self.last_seen.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use slotmap::SlotMap;
    use std::collections::HashSet;

    proptest! {
        #[test]
        fn prune_removes_exes_outside_window(
            now in 0u64..10_000,
            window in 0u64..10_000,
            seen_times in prop::collection::vec(0u64..10_000, 0..200),
        ) {
            let mut set = ActiveSet::default();
            let mut ids = SlotMap::<ExeId, ()>::with_key();

            for time in seen_times {
                let id = ids.insert(());
                set.update([id], time);
            }

            let before = set.last_seen.clone();
            let removed = set.prune(now, window);

            let expected_removed: HashSet<_> = before
                .iter()
                .filter(|(_, last)| now.saturating_sub(**last) > window)
                .map(|(id, _)| *id)
                .collect();
            let expected_remaining: HashSet<_> = before
                .keys()
                .copied()
                .filter(|id| !expected_removed.contains(id))
                .collect();

            let remaining: HashSet<_> = set.last_seen.keys().copied().collect();

            prop_assert_eq!(removed, expected_removed);
            prop_assert_eq!(remaining, expected_remaining);
        }
    }
}
