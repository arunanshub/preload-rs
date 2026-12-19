#![forbid(unsafe_code)]

use super::{ExeKey, HourCounts};

#[derive(Debug, Clone, PartialEq)]
pub struct Exe {
    pub key: ExeKey,
    pub total_running_time: u64,
    pub last_seen_time: Option<u64>,
    pub running: bool,
    /// Times the exe started in each hour of the local week, fading with
    /// the model's decay.
    pub launches_by_hour: HourCounts,
}

impl Exe {
    pub fn new(key: ExeKey) -> Self {
        Self {
            key,
            total_running_time: 0,
            last_seen_time: None,
            running: false,
            launches_by_hour: HourCounts::default(),
        }
    }
}
