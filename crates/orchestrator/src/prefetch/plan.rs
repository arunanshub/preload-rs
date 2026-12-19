#![forbid(unsafe_code)]

use crate::domain::MapId;
use crate::domain::MapKey;

#[derive(Debug, Clone)]
pub struct PrefetchPlan {
    pub maps: Vec<MapId>,
    pub total_bytes: u64,
    pub budget_bytes: u64,
}

#[derive(Debug, Default, Clone)]
pub struct PrefetchReport {
    /// Maps advised in full.
    pub num_maps: usize,
    pub total_bytes: u64,
    pub failures: Vec<MapKey>,
    /// Maps left, in full or in part, for the next plan because a paced
    /// prefetch ran out of time.
    pub deferred: usize,
}
