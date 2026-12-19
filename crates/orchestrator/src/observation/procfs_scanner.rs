#![forbid(unsafe_code)]

use super::identity::{Mount, is_interpreter, script_argument, translated_paths};
use super::pagemap::touched_blocks;
use crate::domain::{HourOfWeek, MAX_TOUCHED_BLOCKS, MapKey, MapSegment, MemStat, TOUCH_BLOCK};
use crate::error::Error;
use crate::observation::{Observation, ObservationEvent, ScanWarning, Scanner};
use jiff::ZonedDateTime;
use procfs::process::{MMapPath, MemoryMap, Process};
use procfs::{Current, Meminfo, vmstat};
use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tracing::{trace, warn};

/// Scans `/proc` for running processes and the files they map.
///
/// With [`sample_touched`](Self::sample_touched) it also reads which blocks
/// of those files each process has touched.
///
/// A process in another mount namespace than preload's, as Flatpak and snap
/// apps run, is reported with the paths at which preload sees its files. A
/// file preload cannot see is left out.
#[derive(Debug)]
pub struct ProcfsScanner {
    touched: Option<TouchSampling>,
    /// Most pagemap entries read in one scan.
    pages_per_scan: u64,
    /// File names of interpreters, whose processes are named by their script.
    interpreters: Vec<String>,
    /// preload's own mount namespace, as `/proc/self/ns/mnt` names it.
    own_namespace: Option<PathBuf>,
}

impl Default for ProcfsScanner {
    fn default() -> Self {
        Self {
            touched: None,
            pages_per_scan: PAGES_PER_SCAN,
            interpreters: Vec::new(),
            own_namespace: std::fs::read_link("/proc/self/ns/mnt").ok(),
        }
    }
}

/// What the scanner learns about mount namespaces during one scan.
#[derive(Debug, Default)]
struct MountViews {
    /// preload's own mounts, read when a process in another namespace is
    /// first seen.
    own: Option<Vec<Mount>>,
    /// Each other namespace's mounts, or `None` if they could not be read.
    namespaces: HashMap<PathBuf, Option<NamespaceView>>,
}

#[derive(Debug)]
struct NamespaceView {
    mounts: Vec<Mount>,
    /// Paths already looked up, and where preload sees each file.
    host_paths: HashMap<PathBuf, Option<PathBuf>>,
}

impl MountViews {
    /// The path at which preload sees the file that `process`, in mount
    /// namespace `namespace`, calls `path`: a translated path that leads to
    /// the same file as the process's own path does.
    fn host_path(&mut self, namespace: &Path, process: &Process, path: &Path) -> Option<PathBuf> {
        let own = self.own.get_or_insert_with(|| {
            Process::myself()
                .and_then(|me| me.mountinfo())
                .map(|mounts| mounts.into_iter().map(Mount::from).collect())
                .unwrap_or_default()
        });
        let view = self
            .namespaces
            .entry(namespace.to_path_buf())
            .or_insert_with(|| {
                let mounts = process.mountinfo().ok()?;
                Some(NamespaceView {
                    mounts: mounts.into_iter().map(Mount::from).collect(),
                    host_paths: HashMap::new(),
                })
            })
            .as_mut()?;
        if let Some(found) = view.host_paths.get(path) {
            return found.clone();
        }
        let as_process_sees_it = seen_by(process, path);
        let found = translated_paths(path, &view.mounts, own)
            .find(|candidate| same_file(&as_process_sees_it, candidate));
        view.host_paths.insert(path.to_path_buf(), found.clone());
        found
    }
}

/// `path` as `process` sees it, through its `/proc/<pid>/root`.
fn seen_by(process: &Process, path: &Path) -> PathBuf {
    let root = PathBuf::from(format!("/proc/{}/root", process.pid));
    root.join(path.strip_prefix("/").unwrap_or(path))
}

/// Whether two paths lead to the same file. Both are compared by `stat`, as
/// the device number in `/proc/<pid>/maps` can differ from it on btrfs.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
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

// Traces reject touched maps longer than MAX_TOUCHED_BLOCKS, so the scanner
// must never sample one, with pages of up to 64 KiB.
const _: () = assert!(PAGES_PER_SCAN * 64 * 1024 <= MAX_TOUCHED_BLOCKS * TOUCH_BLOCK);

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

    /// Name a process whose executable is one of `interpreters` (file names
    /// such as `python3`) by the script it runs, so that each app it runs is
    /// told apart. See [`super::identity::is_interpreter`].
    pub fn interpreters(mut self, interpreters: Vec<String>) -> Self {
        self.interpreters = interpreters;
        self
    }

    /// The mount namespace of `process` if it differs from preload's.
    fn other_namespace(&self, process: &Process) -> Option<PathBuf> {
        let own = self.own_namespace.as_ref()?;
        let namespace = std::fs::read_link(format!("/proc/{}/ns/mnt", process.pid)).ok()?;
        (namespace != *own).then_some(namespace)
    }

    /// The script an interpreter process runs, as preload sees it, if its
    /// first argument names a file.
    fn script_of(
        process: &Process,
        namespace: Option<&Path>,
        views: &mut MountViews,
    ) -> Option<PathBuf> {
        let cmdline = process.cmdline().ok()?;
        let script = script_argument(cmdline.get(1..)?, &process.cwd().ok()?)?;
        let script = match namespace {
            None => script,
            Some(namespace) => views.host_path(namespace, process, &script)?,
        };
        // A directory or a module name, as in `python3 -m http.server`, is
        // not the app.
        std::fs::metadata(&script)
            .is_ok_and(|meta| meta.is_file())
            .then_some(script)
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
        let mut views = MountViews::default();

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
            let namespace = self.other_namespace(&process);
            let exe_path = match &namespace {
                None => exe_path,
                Some(namespace) => match views.host_path(namespace, &process, &exe_path) {
                    Some(path) => path,
                    None => {
                        trace!(pid, ?exe_path, "exe not visible to preload");
                        continue;
                    }
                },
            };
            let exe_path = if is_interpreter(&exe_path, &self.interpreters) {
                Self::script_of(&process, namespace.as_deref(), &mut views).unwrap_or(exe_path)
            } else {
                exe_path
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
                        let path = match &namespace {
                            None => path,
                            Some(namespace) => match views.host_path(namespace, &process, &path) {
                                Some(path) => path,
                                None => continue,
                            },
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

    // Translated paths are trusted only when they lead to the file the
    // process maps. A check that passed for a different file would let
    // preload prefetch, and learn, a file the app never uses.
    #[test]
    fn only_paths_to_the_same_file_count_as_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("lib.so");
        std::fs::write(&file, b"library").unwrap();
        let link = dir.path().join("link.so");
        std::fs::hard_link(&file, &link).unwrap();
        let copy = dir.path().join("copy.so");
        std::fs::copy(&file, &copy).unwrap();

        assert!(same_file(&file, &link), "a hard link is the same file");
        assert!(
            !same_file(&file, &copy),
            "a copy on the same filesystem is another file"
        );
        assert!(
            !same_file(&file, &dir.path().join("missing")),
            "a missing file is no file"
        );
        assert!(!same_file(
            &dir.path().join("missing"),
            &dir.path().join("missing")
        ));
    }

    // preload's own process sees what preload sees, so it is the one
    // process every test can look through. The lookup must lead to the same
    // file through its /proc/<pid>/root, and find nothing for a path the
    // process cannot see.
    #[test]
    fn a_path_is_looked_up_through_the_process_and_verified() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("app.py");
        std::fs::write(&file, b"print()").unwrap();
        let me = Process::myself().unwrap();
        let mut views = MountViews::default();
        let namespace = Path::new("mnt:[test]");

        let found = views.host_path(namespace, &me, &file);
        let found = found.expect("a file the process sees has a path preload sees");
        assert!(
            same_file(&found, &file),
            "{} is not {}",
            found.display(),
            file.display()
        );

        std::fs::remove_file(&file).unwrap();
        assert_eq!(
            views.host_path(namespace, &me, &file),
            Some(found),
            "a path is looked up once per scan"
        );
        assert_eq!(
            views.host_path(namespace, &me, &dir.path().join("gone")),
            None
        );
    }

    // Each process in preload's own namespace is scanned as before, without
    // a mount table read.
    #[test]
    fn preload_itself_is_in_its_own_namespace() {
        let scanner = ProcfsScanner::new();
        assert!(
            scanner.own_namespace.is_some(),
            "/proc/self/ns/mnt is readable"
        );
        assert_eq!(scanner.other_namespace(&Process::myself().unwrap()), None);
    }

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
