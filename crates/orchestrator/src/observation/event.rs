#![forbid(unsafe_code)]

use crate::domain::{HourOfWeek, MapKey, MapSegment, MemStat, TouchedBlocks};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq)]
pub enum ObservationEvent {
    ObsBegin {
        time: u64,
        scan_id: u64,
    },
    ExeSeen {
        path: PathBuf,
        pid: u32,
    },
    MapSeen {
        exe_path: PathBuf,
        map: MapSegment,
    },
    /// The blocks of `map` that a process of the exe had touched when the
    /// scanner sampled it. Comes after the `MapSeen` of the same map.
    MapTouched {
        map: MapKey,
        blocks: TouchedBlocks,
    },
    MemStat {
        mem: MemStat,
    },
    /// The hour of the local week when the scan ran.
    LocalHour {
        hour: HourOfWeek,
    },
    ObsEnd {
        time: u64,
        scan_id: u64,
        warnings: Vec<ScanWarning>,
    },
}

pub type Observation = Vec<ObservationEvent>;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ScanWarning {
    MapScanFailed { pid: u32, reason: String },
}
