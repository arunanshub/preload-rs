#![forbid(unsafe_code)]

/// System memory statistics. All values are in KiB, as in `/proc/meminfo`
/// and `/proc/vmstat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemStat {
    /// Total usable RAM (`MemTotal`).
    pub total: u64,
    /// Unused RAM (`MemFree`).
    pub free: u64,
    /// Page cache (`Cached`).
    pub cached: u64,
    /// Memory available for starting new applications without swapping
    /// (`MemAvailable`, falling back to `MemFree` on kernels before 3.14).
    pub available: u64,
    /// Total data paged in from disk since boot (`pgpgin`).
    pub pagein: i64,
    /// Total data paged out to disk since boot (`pgpgout`).
    pub pageout: i64,
}
