#![forbid(unsafe_code)]

use crate::sort_strategy::SortStrategy;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use std::time::Duration;

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct System {
    pub doscan: bool,
    pub dopredict: bool,

    /// Autosave interval for state persistence.
    #[serde_as(as = "serde_with::DurationSeconds")]
    pub autosave: Duration,

    /// Exe path prefixes ("!" means deny).
    pub exeprefix: Vec<String>,

    /// Map path prefixes ("!" means deny).
    pub mapprefix: Vec<String>,

    /// Prefetch sort strategy.
    pub sortstrategy: SortStrategy,

    /// Max number of concurrent prefetch workers. None means auto (CPU cores).
    /// 0 disables prefetch entirely.
    pub prefetch_concurrency: Option<usize>,

    /// How many MiB per second prefetching may read from disk, so that it
    /// doesn't slow down an app starting at the same time. Data already in
    /// the page cache doesn't count. Each plan stops after one model cycle and
    /// leaves the rest to the next plan. 0 reads the whole plan at once.
    pub prefetch_rate: u64,

    /// How long to cache admission rejections.
    #[serde_as(as = "serde_with::DurationSeconds")]
    pub policy_cache_ttl: Duration,

    /// Maximum number of cached admission rejections. 0 disables caching.
    pub policy_cache_capacity: usize,

    /// Measure how much of each app's mapped files is in memory when it
    /// starts. Needs Linux 6.5 or newer; on older kernels it turns itself off.
    pub measure_hit_rate: bool,

    /// Learn which parts of each mapped file apps touch, and prefetch only
    /// those: read each process's touched pages when it is first seen, and
    /// again every this many cycles. 0 stops sampling; parts learned earlier
    /// stay in use.
    pub touched_scan_cycles: u64,

    /// File names of interpreters, such as `python3`. A process of one is
    /// tracked by the script it runs, so that each app it runs is learned on
    /// its own. A name also matches the name followed by a version, as
    /// `python` matches `python3.12`.
    pub interpreters: Vec<String>,
}

impl Default for System {
    fn default() -> Self {
        Self {
            doscan: true,
            dopredict: true,
            autosave: Duration::from_secs(3600),
            // Third-party apps commonly live in /opt (Chrome, VS Code, ...),
            // snaps are mounted read-only at /snap/<name>/<revision>, and
            // system-wide Flatpak apps and runtimes are installed in
            // /var/lib/flatpak.
            mapprefix: vec![
                "/usr/".into(),
                "/lib/".into(),
                "/var/cache/".into(),
                "/opt/".into(),
                "/snap/".into(),
                "/var/lib/flatpak/".into(),
                "!/".into(),
            ],
            exeprefix: vec![
                "!/usr/sbin/".into(),
                "!/usr/local/sbin/".into(),
                "/usr/".into(),
                "/opt/".into(),
                "/snap/".into(),
                "/var/lib/flatpak/".into(),
                "!/".into(),
            ],
            sortstrategy: SortStrategy::Block,
            prefetch_concurrency: None,
            prefetch_rate: 20,
            policy_cache_ttl: Duration::from_secs(300),
            policy_cache_capacity: 1024,
            measure_hit_rate: true,
            touched_scan_cycles: 15,
            interpreters: [
                "python",
                "perl",
                "ruby",
                "node",
                "nodejs",
                "java",
                "gjs-console",
                "electron",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

impl System {
    /// [`Self::prefetch_rate`] in bytes per second.
    pub fn prefetch_rate_bytes(&self) -> u64 {
        self.prefetch_rate.saturating_mul(1 << 20)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rate is documented in MiB per second; read as bytes it would pace
    /// prefetching a million times too slowly.
    #[test]
    fn the_prefetch_rate_is_in_mib_per_second() {
        let system = System {
            prefetch_rate: 20,
            ..System::default()
        };
        assert_eq!(system.prefetch_rate_bytes(), 20 * 1024 * 1024);
    }
}
