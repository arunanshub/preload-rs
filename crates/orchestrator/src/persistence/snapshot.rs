#![forbid(unsafe_code)]

use crate::domain::{HourCounts, MapKey, MarkovEdge, MarkovState, TouchedBlocks};
use std::path::PathBuf;
use std::time::SystemTime;

pub const SNAPSHOT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct StoresSnapshot {
    pub meta: SnapshotMeta,
    pub state: StateSnapshot,
}

#[derive(Debug, Clone)]
pub struct SnapshotMeta {
    pub schema_version: u32,
    pub app_version: Option<String>,
    pub created_at: Option<SystemTime>,
}

#[derive(Debug, Clone)]
pub struct StateSnapshot {
    pub model_time: u64,
    pub last_accounting_time: u64,
    /// Scans in each hour of the local week.
    pub scans_by_hour: HourCounts,
    pub exes: Vec<ExeRecord>,
    pub maps: Vec<MapRecord>,
    pub exe_maps: Vec<ExeMapRecord>,
    pub markov_edges: Vec<MarkovRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExeRecord {
    pub path: PathBuf,
    pub total_running_time: u64,
    pub last_seen_time: Option<u64>,
    /// Running at the last scan before the save.
    pub running: bool,
    /// Launches in each hour of the local week.
    pub launches_by_hour: HourCounts,
}

#[derive(Debug, Clone)]
pub struct MapRecord {
    pub path: PathBuf,
    pub offset: u64,
    pub length: u64,
    pub update_time: u64,
    pub touched: Option<TouchedBlocks>,
}

#[derive(Debug, Clone)]
pub struct ExeMapRecord {
    pub exe_path: PathBuf,
    pub map_key: MapKey,
    pub prob: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarkovRecord {
    /// The edge's exes, as indexes into [`StateSnapshot::exes`].
    pub exe_a: usize,
    pub exe_b: usize,
    pub time_to_leave: [f32; 4],
    pub transition_prob: [[f32; 4]; 4],
    pub both_running_time: u64,
    /// The edge's state and clocks, seen from `exe_a`. `None` in a state
    /// saved before preload kept them.
    pub state: Option<MarkovState>,
    pub last_change_time: Option<u64>,
    pub state_last_left: Option<[u64; 4]>,
}

impl MarkovRecord {
    /// The edge this record holds, seen from `exe_a`. What a state saved
    /// before preload kept it lacks is filled in as if the edge had just
    /// entered the state its exes were saved in, at `model_time`.
    pub fn edge(&self, exes: &[ExeRecord], model_time: u64) -> MarkovEdge {
        let running = |index: usize| exes.get(index).is_some_and(|exe| exe.running);
        MarkovEdge {
            state: self.state.unwrap_or_else(|| {
                MarkovState::from_running(running(self.exe_a), running(self.exe_b))
            }),
            last_change_time: self.last_change_time.unwrap_or(model_time),
            state_last_left: self.state_last_left.unwrap_or([model_time; 4]),
            time_to_leave: self.time_to_leave,
            transition_prob: self.transition_prob,
            both_running_time: self.both_running_time,
        }
    }
}
