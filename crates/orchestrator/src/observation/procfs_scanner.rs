#![forbid(unsafe_code)]

use super::pagemap::touched_blocks;
use crate::domain::{HourOfWeek, MapKey, MapSegment, MemStat};
use crate::error::Error;
use crate::observation::{Observation, ObservationEvent, ScanWarning, Scanner};
use jiff::ZonedDateTime;
use procfs::process::{MMapPath, MemoryMap, Process};
use procfs::{Current, Meminfo, vmstat};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use tracing::{trace, warn};

/// Scans `/proc` for running processes and the files they map.
///
/// With [`sample_touched`](Self::sample_touched) it also reads which blocks
/// of those files each process has touched.
#[derive(Debug)]
pub struct ProcfsScanner {
    touched: Option<TouchSampling>,
    /// Most pagemap entries read in one scan.
    pages_per_scan: u64,
}

impl Default for ProcfsScanner {
    fn default() -> Self {
        Self {
            touched: None,
            pages_per_scan: PAGES_PER_SCAN,
        }
    }
}

/// When to read each process's touched pages, and how much per scan.
#[derive(Debug)]
struct TouchSampling {
    /// Sample a process again after this many scans.
    every: u64,
    /// The scan at which each running process was last sampled.
    last: HashMap<(u32, PathBuf), u64>,
    /// Whether the warning that pagemap is unreadable was logged.
    warned: bool,
}

/// Most pagemap entries read in one scan by default, so that sampling never
/// makes a scan slow: 8 MiB of entries, covering 4 GiB of mappings with
/// 4 KiB pages.
pub const PAGES_PER_SCAN: u64 = 1 << 20;

impl ProcfsScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Also read which blocks of its file mappings each process has touched:
    /// when the process is first seen, and then every `every_scans` scans. 0
    /// turns sampling off.
    pub fn sample_touched(mut self, every_scans: u64) -> Self {
        self.touched = (every_scans > 0).then(|| TouchSampling {
            every: every_scans,
            last: HashMap::new(),
            warned: false,
        });
        self
    }

    /// Read at most `pages` pagemap entries per scan ([`PAGES_PER_SCAN`] by
    /// default). A process that doesn't fit in what is left of a scan's
    /// budget is sampled in a later scan, and one that needs more than the
    /// whole budget is sampled alone. A single map larger than the budget is
    /// never sampled and stays prefetched whole.
    pub fn pages_per_scan(mut self, pages: u64) -> Self {
        self.pages_per_scan = pages;
        self
    }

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

impl TouchSampling {
    /// Add a `MapTouched` event for each of `maps` of at most `max_pages`
    /// pages.
    ///
    /// The pagemap is opened through the same `/proc/<pid>` handle the maps
    /// were read from, so it is the same process even if its pid has been
    /// reused since.
    fn sample(
        &mut self,
        process: &Process,
        maps: &[(MapKey, MemoryMap)],
        max_pages: u64,
        events: &mut Vec<ObservationEvent>,
    ) {
        let mut pagemap = match process.open_relative("pagemap") {
            Ok(file) => file,
            Err(err) => {
                if !self.warned && is_permission_denied(&err) {
                    warn!(
                        pid = process.pid,
                        %err,
                        "cannot read which pages apps touch; prefetching whole maps"
                    );
                    self.warned = true;
                }
                return;
            }
        };
        let page_size = procfs::page_size();
        for (key, map) in maps {
            if pages_of(map) > max_pages {
                continue;
            }
            let (start, end) = map.address;
            match touched_blocks(&mut pagemap, start, end.saturating_sub(start), page_size) {
                Ok(blocks) => events.push(ObservationEvent::MapTouched {
                    map: key.clone(),
                    blocks,
                }),
                // The process exited or unmapped it: nothing to learn.
                Err(err) => {
                    trace!(pid = process.pid, %err, "pagemap read failed");
                    return;
                }
            }
        }
    }
}

/// The pages a mapping spans, which is the pagemap entries it takes to read.
fn pages_of(map: &MemoryMap) -> u64 {
    let (start, end) = map.address;
    end.saturating_sub(start).div_ceil(procfs::page_size())
}

fn is_permission_denied(err: &procfs::ProcError) -> bool {
    match err {
        procfs::ProcError::PermissionDenied(_) => true,
        procfs::ProcError::Io(err, _) => err.kind() == ErrorKind::PermissionDenied,
        _ => false,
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
        let mut seen = HashMap::new();
        let pages_per_scan = self.pages_per_scan;
        let mut page_budget = pages_per_scan;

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
                    let mut file_maps = Vec::new();
                    for map in maps {
                        let MMapPath::Path(path) = &map.pathname else {
                            continue;
                        };
                        let Some(path) = Self::sanitize_path(path) else {
                            continue;
                        };
                        let (start, end) = map.address;
                        let length = end.saturating_sub(start);
                        let segment = MapSegment::new(path, map.offset, length, time);
                        file_maps.push((segment.key(), map));
                        events.push(ObservationEvent::MapSeen {
                            exe_path: exe_path.clone(),
                            map: segment,
                        });
                    }
                    if let Some(sampling) = &mut self.touched {
                        let process_key = (pid, exe_path.clone());
                        let last = sampling.last.get(&process_key).copied();
                        let due = last.is_none_or(|last| scan_id >= last + sampling.every);
                        let pages: u64 = file_maps
                            .iter()
                            .map(|(_, map)| pages_of(map))
                            .filter(|pages| *pages <= pages_per_scan)
                            .sum();
                        let fits = pages <= page_budget || page_budget == pages_per_scan;
                        if due && fits {
                            page_budget = page_budget.saturating_sub(pages);
                            sampling.sample(&process, &file_maps, pages_per_scan, &mut events);
                            seen.insert(process_key, scan_id);
                        } else {
                            if due {
                                // Keep its turn: sample nothing more this scan.
                                page_budget = 0;
                            }
                            if let Some(last) = last {
                                seen.insert(process_key, last);
                            }
                        }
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

        // Forget processes that have exited.
        if let Some(sampling) = &mut self.touched {
            sampling.last = seen;
        }

        if let Ok(mem) = Self::read_memstat() {
            events.push(ObservationEvent::MemStat { mem });
        }

        // jiff reads the system time zone from `TZ` or /etc/localtime and
        // falls back to UTC if it cannot.
        events.push(ObservationEvent::LocalHour {
            hour: HourOfWeek::of(&ZonedDateTime::now()),
        });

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
