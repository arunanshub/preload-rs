#![forbid(unsafe_code)]

use crate::domain::{MapSegment, MemStat};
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
    MemStat {
        mem: MemStat,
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
