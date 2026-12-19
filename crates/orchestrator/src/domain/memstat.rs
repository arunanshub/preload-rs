#![forbid(unsafe_code)]

/// System memory statistics. All values are in KiB, as in `/proc/meminfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemStat {
    /// Total usable RAM (`MemTotal`).
    pub total: u64,
    /// Unused RAM (`MemFree`).
    pub free: u64,
    /// Page cache (`Cached`).
    pub cached: u64,
    /// Total data paged in from disk since boot (`pgpgin`).
    pub pagein: i64,
    /// Total data paged out to disk since boot (`pgpgout`).
    pub pageout: i64,
}
