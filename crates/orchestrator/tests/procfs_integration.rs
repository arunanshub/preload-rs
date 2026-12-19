#![forbid(unsafe_code)]

use config::Config;
use orchestrator::clock::SystemClock;
use orchestrator::observation::{
    DefaultAdmissionPolicy, DefaultModelUpdater, PAGES_PER_SCAN, ProcfsScanner,
};
use orchestrator::persistence::NoopRepository;
use orchestrator::prediction::MarkovPredictor;
use orchestrator::prefetch::{GreedyPrefetchPlanner, NoopPrefetcher};
use orchestrator::{PreloadEngine, Services};

#[cfg(target_os = "linux")]
#[tokio::test]
async fn procfs_scanner_observes_current_exe() {
    let exe_path = std::env::current_exe().expect("current exe path");
    let exe_str = exe_path.to_string_lossy().to_string();

    let mut config = Config::default();
    config.model.minsize = 1;
    config.system.exeprefix = vec!["!/".into(), exe_str.clone()];
    config.system.mapprefix = vec!["!/".into(), exe_str.clone()];
    config.system.dopredict = false;

    let services = Services {
        scanner: Box::new(ProcfsScanner::new()),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(MarkovPredictor::new(&config)),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(NoopPrefetcher),
        repo: Box::new(NoopRepository),
        clock: Box::new(SystemClock),
        residency: Box::new(orchestrator::NoopResidencyProbe),
    };

    let mut engine = PreloadEngine::new(config, services).await.unwrap();
    let _ = engine.tick().await.unwrap();

    let stores = engine.stores();
    let has_exe = stores.exes.keys().any(|key| key.path() == &exe_path);
    assert!(has_exe, "expected current exe to be admitted");

    let has_map = stores.maps.iter().any(|(_, map)| map.path == exe_path);
    assert!(has_map, "expected at least one map for current exe");
}

#[cfg(target_os = "linux")]
#[test]
fn procfs_scanner_reports_memstat_in_kib() {
    use orchestrator::observation::{ObservationEvent, Scanner};

    let meminfo = std::fs::read_to_string("/proc/meminfo").expect("read /proc/meminfo");
    let mem_total_kib: u64 = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|value| value.parse().ok())
        .expect("MemTotal in /proc/meminfo");

    let observation = ProcfsScanner::new().scan(0, 1).expect("scan");
    let mem = observation
        .iter()
        .find_map(|event| match event {
            ObservationEvent::MemStat { mem } => Some(*mem),
            _ => None,
        })
        .expect("MemStat event");

    // MemTotal is constant for the lifetime of the system.
    assert_eq!(mem.total, mem_total_kib);
    assert!(mem.free <= mem.total);
    assert!(mem.cached <= mem.total);
}

/// A child process that maps `[offset, offset + length)` of `file` twice:
/// once to read the bytes at `touch` (offsets in the mapping), and once
/// without reading anything. It waits until its stdin closes.
#[cfg(target_os = "linux")]
fn mapping_process(
    file: &std::path::Path,
    offset: u64,
    length: u64,
    untouched_offset: u64,
    touch: &[u64],
) -> std::process::Child {
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    const SCRIPT: &str = r#"
import mmap, sys
path, offset, length, untouched, touch = sys.argv[1:]
f = open(path, "rb")
m = mmap.mmap(f.fileno(), int(length), offset=int(offset), access=mmap.ACCESS_READ)
quiet = mmap.mmap(f.fileno(), int(length), offset=int(untouched), access=mmap.ACCESS_READ)
for at in touch.split(","):
    m[int(at)]
print("ready", flush=True)
sys.stdin.read()
"#;
    let touch: Vec<String> = touch.iter().map(u64::to_string).collect();
    let mut child = Command::new("python3")
        .args(["-c", SCRIPT])
        .arg(file)
        .args([offset, length, untouched_offset].map(|n| n.to_string()))
        .arg(touch.join(","))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("python3 should run");
    let mut line = String::new();
    std::io::BufReader::new(child.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "ready", "the child should map the file");
    child
}

// preload learns which parts of a file an app needs from the pages the app
// has in its page table. Counting blocks from the wrong address, or from the
// page cache instead of the app, would make it prefetch the wrong bytes.
#[cfg(target_os = "linux")]
#[test]
fn the_scanner_reports_the_blocks_a_process_touched() {
    use orchestrator::domain::{MapKey, TOUCH_BLOCK, TouchedBlocks};
    use orchestrator::observation::{ObservationEvent, Scanner};

    const MIB: u64 = 1 << 20;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    // /proc lists the mapped file by its real path.
    let file = dir.path().canonicalize().unwrap().join("data");
    // Written just now, so the whole file is in the page cache.
    std::fs::write(&file, vec![7u8; 4 * MIB as usize]).unwrap();
    let touch = [0, 1_200_000];
    let mut child = mapping_process(&file, MIB, 2 * MIB, 2 * MIB, &touch);

    // No limit on pages read, so the first scan samples every process.
    let mut scanner = ProcfsScanner::new()
        .sample_touched(1_000)
        .pages_per_scan(u64::MAX);
    let touched_map = MapKey::new(&file, MIB, 2 * MIB);
    let untouched_map = MapKey::new(&file, 2 * MIB, 2 * MIB);
    let (mut observed, mut quiet) = (None, None);
    for event in scanner.scan(0, 1).unwrap() {
        if let ObservationEvent::MapTouched { map, blocks } = event {
            if map == touched_map {
                observed = Some(blocks);
            } else if map == untouched_map {
                quiet = Some(blocks);
            }
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();

    let blocks = observed.expect("the child's mapping should be sampled");
    for at in touch {
        assert!(
            blocks.contains(at / TOUCH_BLOCK),
            "block {} holds a byte the child read: {blocks:?}",
            at / TOUCH_BLOCK
        );
    }
    // The kernel maps pages around a fault, but not hundreds of KiB away.
    for far in [5, 10, 25, 31] {
        assert!(
            !blocks.contains(far),
            "block {far} was never read: {blocks:?}"
        );
    }
    assert_eq!(
        quiet.expect("the untouched mapping should be sampled"),
        TouchedBlocks::default(),
        "a mapping the child never read has no touched blocks, though its pages are cached"
    );
}

// Reading pagemap costs 8 bytes per page, so a process is sampled when it is
// first seen and then only every few scans, not on every scan.
#[cfg(target_os = "linux")]
#[test]
fn the_scanner_samples_a_process_again_only_after_the_set_number_of_scans() {
    use orchestrator::domain::MapKey;
    use orchestrator::observation::{ObservationEvent, Scanner};

    const MIB: u64 = 1 << 20;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().canonicalize().unwrap().join("data");
    std::fs::write(&file, vec![7u8; 2 * MIB as usize]).unwrap();
    let mut child = mapping_process(&file, 0, MIB, MIB, &[0]);
    let key = MapKey::new(&file, 0, MIB);

    let mut scanner = ProcfsScanner::new()
        .sample_touched(3)
        .pages_per_scan(u64::MAX);
    let sampled: Vec<bool> = (1..=7)
        .map(|scan_id| {
            scanner.scan(0, scan_id).unwrap().iter().any(
                |event| matches!(event, ObservationEvent::MapTouched { map, .. } if map == &key),
            )
        })
        .collect();
    child.kill().unwrap();
    child.wait().unwrap();

    assert_eq!(
        sampled,
        [true, false, false, true, false, false, true],
        "the child should be sampled when first seen and then every third scan"
    );
}

// A mapping of more than 4 GiB, such as a database file, would take more
// than a scan's whole budget of pagemap reads. It stays unsampled, and so is
// prefetched whole if at all, rather than stalling the scan. Since nobody
// reads it, it must not use up the scan's budget either: two apps that both
// map a large database should both be sampled.
#[cfg(target_os = "linux")]
#[test]
fn a_mapping_larger_than_a_scan_may_read_is_skipped_and_costs_nothing() {
    use orchestrator::domain::MapKey;
    use orchestrator::observation::{ObservationEvent, Scanner};
    use std::collections::HashSet;

    const GIB: u64 = 1 << 30;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().canonicalize().unwrap().join("huge");
    // Sparse: it takes no disk space.
    std::fs::File::create(&file)
        .unwrap()
        .set_len(5 * GIB)
        .unwrap();
    let mut first = mapping_process(&file, 0, 5 * GIB, 0, &[0]);
    let mut second = mapping_process(&file, 0, 5 * GIB, 0, &[0]);
    let children = HashSet::from([first.id(), second.id()]);
    let key = MapKey::new(&file, 0, 5 * GIB);

    let mut scanner = ProcfsScanner::new()
        .sample_touched(1)
        .pages_per_scan(PAGES_PER_SCAN);
    let mut both_in_one_scan = false;
    let mut huge_sampled = false;
    // On a busy machine other apps may fill a scan's budget first.
    for scan_id in 1..=50 {
        let mut sampled = HashSet::new();
        for (pid, event) in by_process(scanner.scan(0, scan_id).unwrap()) {
            if let ObservationEvent::MapTouched { map, .. } = event {
                if children.contains(&pid) {
                    sampled.insert(pid);
                }
                huge_sampled |= map == key;
            }
        }
        if sampled == children {
            both_in_one_scan = true;
            break;
        }
    }
    for child in [&mut first, &mut second] {
        child.kill().unwrap();
        child.wait().unwrap();
    }

    assert!(
        both_in_one_scan,
        "both children's other mappings should be sampled in the same scan"
    );
    assert!(!huge_sampled, "a 5 GiB mapping should not be sampled");
}

// `touched_scan_cycles = 0` is how a user turns sampling off.
#[cfg(target_os = "linux")]
#[test]
fn the_scanner_samples_nothing_when_sampling_is_off() {
    use orchestrator::observation::{ObservationEvent, Scanner};

    let observation = ProcfsScanner::new().sample_touched(0).scan(0, 1).unwrap();

    assert!(
        !observation
            .iter()
            .any(|event| matches!(event, ObservationEvent::MapTouched { .. })),
        "no process should be sampled"
    );
    assert!(
        observation
            .iter()
            .any(|event| matches!(event, ObservationEvent::MapSeen { .. })),
        "the scan should still list maps"
    );
}

/// Each event of an observation with the pid of the process it is about, or
/// 0 before the first process.
#[cfg(target_os = "linux")]
fn by_process(
    observation: orchestrator::observation::Observation,
) -> Vec<(u32, orchestrator::observation::ObservationEvent)> {
    use orchestrator::observation::ObservationEvent;
    let mut pid = 0;
    observation
        .into_iter()
        .map(|event| {
            if let ObservationEvent::ExeSeen { pid: seen, .. } = &event {
                pid = *seen;
            }
            (pid, event)
        })
        .collect()
}

// Reading every process's pagemap in one scan could take seconds on a busy
// desktop. A process that doesn't fit in what is left of a scan's budget
// waits for a later scan, so each scan stays short and every process still
// gets its turn.
#[cfg(target_os = "linux")]
#[test]
fn a_scan_samples_only_as_many_processes_as_its_budget_allows() {
    use orchestrator::observation::{ObservationEvent, Scanner};
    use std::collections::{BTreeSet, HashMap};

    const MIB: u64 = 1 << 20;
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = dir.path().canonicalize().unwrap().join("data");
    std::fs::write(&file, vec![7u8; MIB as usize]).unwrap();
    let mut child = mapping_process(&file, 0, MIB, 0, &[0]);

    // A budget of one page: each scan samples the first process due, alone.
    let mut scanner = ProcfsScanner::new().sample_touched(1_000).pages_per_scan(1);
    let processes = std::fs::read_dir("/proc").unwrap().count() as u64 + 10;
    let mut sampled_in: HashMap<u64, BTreeSet<u32>> = HashMap::new();
    let mut child_scan = None;
    for scan_id in 1..=processes {
        for (pid, event) in by_process(scanner.scan(0, scan_id).unwrap()) {
            if matches!(event, ObservationEvent::MapTouched { .. }) {
                sampled_in.entry(scan_id).or_default().insert(pid);
            }
        }
        if sampled_in
            .get(&scan_id)
            .is_some_and(|pids| pids.contains(&child.id()))
        {
            child_scan = Some(scan_id);
            break;
        }
    }
    child.kill().unwrap();
    child.wait().unwrap();

    for (scan_id, pids) in &sampled_in {
        assert_eq!(pids.len(), 1, "scan {scan_id} sampled {pids:?}");
    }
    assert!(
        child_scan.is_some(),
        "every process should get its turn, the child included"
    );
}

// Every Python app runs from the same executable. Named by it, they would
// all be one app, and since some Python process nearly always runs, that
// app would never be predicted. A process started with a script is named
// by the script; one started without, as with `python3 -c`, keeps the
// interpreter's name.
#[cfg(target_os = "linux")]
#[test]
fn an_interpreter_process_is_named_by_its_script() {
    use orchestrator::observation::{ObservationEvent, Scanner};
    use std::io::BufRead;
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("app.py");
    let code = "import sys\nprint('ready', flush=True)\nsys.stdin.read()\n";
    std::fs::write(&script, code).unwrap();
    let start = |args: &[&str]| {
        let mut child = Command::new("python3")
            .args(args)
            .current_dir(dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python3 should run");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        assert_eq!(line.trim(), "ready", "the child should start");
        child
    };
    // A relative script and an option before it, as people type them.
    let mut with_script = start(&["-u", "./app.py"]);
    let mut without = start(&["-c", code]);

    let mut scanner = ProcfsScanner::new().interpreters(vec!["python".into()]);
    let observation = scanner.scan(0, 1).unwrap();
    let name_of = |pid: u32| {
        observation.iter().find_map(|event| match event {
            ObservationEvent::ExeSeen { path, pid: seen } if *seen == pid => Some(path.clone()),
            _ => None,
        })
    };
    let script_name = name_of(with_script.id());
    let interpreter_name = name_of(without.id());
    let interpreter = std::fs::read_link(format!("/proc/{}/exe", without.id())).unwrap();
    for child in [&mut with_script, &mut without] {
        child.kill().unwrap();
        child.wait().unwrap();
    }

    assert_eq!(
        script_name,
        Some(std::fs::canonicalize(dir.path()).unwrap().join("app.py")),
        "a process started with a script should be named by it"
    );
    assert_eq!(
        interpreter_name,
        Some(interpreter),
        "a process started without a script should keep the interpreter's name"
    );
}
