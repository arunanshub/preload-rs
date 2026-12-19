#![forbid(unsafe_code)]

use crate::domain::{MapSegment, MemStat};
use crate::error::Error;
use crate::observation::{Observation, ObservationEvent, ScanWarning, Scanner};
use procfs::process::MMapPath;
use procfs::{Current, Meminfo, vmstat};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use tracing::{trace, warn};

#[derive(Debug, Default)]
pub struct ProcfsScanner;

impl ProcfsScanner {
    fn sanitize_path(path: &Path) -> Option<PathBuf> {
        if !path.has_root() {
            return None;
        }
        let path_str = path.to_str()?;
        if path_str.contains("(deleted)") {
            return None;
        }
        let trimmed = path_str.split(".#prelink#.").next()?;
        Some(PathBuf::from(trimmed))
    }

    fn read_memstat() -> Result<MemStat, Error> {
        Ok(memstat_from(&Meminfo::current()?, &vmstat()?))
    }
}

/// `procfs` converts `/proc/meminfo` to bytes, while the kernel already counts
/// `pgpgin` and `pgpgout` in KiB (`mm/vmstat.c` halves the 512-byte sector
/// count). `MemStat` is in KiB throughout, so the planner's budget formula and
/// any log of these values read the same units as `/proc/meminfo`.
fn memstat_from(mem: &Meminfo, vm: &HashMap<String, i64>) -> MemStat {
    MemStat {
        total: mem.mem_total / 1024,
        free: mem.mem_free / 1024,
        cached: mem.cached / 1024,
        available: mem.mem_available.unwrap_or(mem.mem_free) / 1024,
        pagein: vm.get("pgpgin").copied().unwrap_or(0),
        pageout: vm.get("pgpgout").copied().unwrap_or(0),
    }
}

impl Scanner for ProcfsScanner {
    fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, Error> {
        let mut events = Vec::new();
        let mut warnings = Vec::new();
        events.push(ObservationEvent::ObsBegin { time, scan_id });

        for process in procfs::process::all_processes()? {
            let process = match process {
                Ok(p) => p,
                Err(err) => {
                    warn!(?err, "failed to read process entry");
                    continue;
                }
            };
            let pid = process.pid as u32;
            let exe_path = match process.exe() {
                Ok(path) => path,
                Err(err) => {
                    warn!(pid, ?err, "failed to read exe path");
                    continue;
                }
            };
            let Some(exe_path) = Self::sanitize_path(&exe_path) else {
                continue;
            };

            events.push(ObservationEvent::ExeSeen {
                path: exe_path.clone(),
                pid,
            });

            match process.maps() {
                Ok(maps) => {
                    for map in maps {
                        let MMapPath::Path(path) = map.pathname else {
                            continue;
                        };
                        let Some(path) = Self::sanitize_path(&path) else {
                            continue;
                        };
                        let (start, end) = map.address;
                        let length = end.saturating_sub(start);
                        let segment = MapSegment::new(path, map.offset, length, time);
                        events.push(ObservationEvent::MapSeen {
                            exe_path: exe_path.clone(),
                            map: segment,
                        });
                    }
                }
                Err(err) => {
                    warnings.push(ScanWarning::MapScanFailed {
                        pid,
                        reason: err.to_string(),
                    });
                }
            }
        }

        if let Ok(mem) = Self::read_memstat() {
            events.push(ObservationEvent::MemStat { mem });
        }

        events.push(ObservationEvent::ObsEnd {
            time,
            scan_id,
            warnings,
        });

        trace!(scan_id, event_count = events.len(), "observation collected");
        Ok(events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use procfs::FromRead;

    /// `/proc/meminfo` captured from a 16 GiB machine.
    const MEMINFO: &str = include_str!("../../tests/fixtures/meminfo");

    fn vmstat_with(pgpgin: i64, pgpgout: i64) -> HashMap<String, i64> {
        HashMap::from([
            ("pgpgin".to_string(), pgpgin),
            ("pgpgout".to_string(), pgpgout),
        ])
    }

    /// The planner sizes the prefetch budget from these figures as KiB. A
    /// figure in the wrong unit makes the budget 1024 times too large or small.
    #[test]
    fn memstat_reports_kib_as_proc_meminfo_does() {
        let mem = Meminfo::from_read(MEMINFO.as_bytes()).unwrap();

        let stat = memstat_from(&mem, &vmstat_with(5_000, 7_000));

        assert_eq!(
            stat,
            MemStat {
                total: 16_473_120,
                free: 13_665_896,
                cached: 2_423_976,
                available: 15_904_836,
                pagein: 5_000,
                pageout: 7_000,
            }
        );
    }

    /// Kernels before 3.14 have no `MemAvailable`. Free memory is the closest
    /// figure they report.
    #[test]
    fn memstat_falls_back_to_free_memory_without_mem_available() {
        let old_kernel: String = MEMINFO
            .lines()
            .filter(|line| !line.starts_with("MemAvailable:"))
            .map(|line| format!("{line}\n"))
            .collect();
        let mem = Meminfo::from_read(old_kernel.as_bytes()).unwrap();

        let stat = memstat_from(&mem, &HashMap::new());

        assert_eq!(stat.available, 13_665_896);
        assert_eq!((stat.pagein, stat.pageout), (0, 0));
    }
}
