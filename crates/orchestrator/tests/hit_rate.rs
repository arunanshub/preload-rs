#![forbid(unsafe_code)]

use config::Config;
use orchestrator::clock::SystemClock;
use orchestrator::domain::{ExeKey, MapSegment, MemStat, TOUCH_BLOCK, TouchedBlocks};
use orchestrator::observation::{
    DefaultAdmissionPolicy, DefaultModelUpdater, Observation, ObservationEvent, Scanner,
};
use orchestrator::persistence::NoopRepository;
use orchestrator::prediction::MarkovPredictor;
use orchestrator::prefetch::{GreedyPrefetchPlanner, NoopPrefetcher};
use orchestrator::stores::Stores;
use orchestrator::{
    HitRateTotals, HitRateTracker, LaunchHit, PreloadEngine, ResidencyProbe, Services,
};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Calls to the probe: the file and the ranges asked about.
type Calls = Arc<Mutex<Vec<(PathBuf, Vec<(u64, u64)>)>>>;

/// Reports a fixed percentage of each range of a file as resident, or fails
/// with a fixed error.
#[derive(Default)]
struct FakeProbe {
    percent: HashMap<PathBuf, u64>,
    errors: HashMap<PathBuf, io::ErrorKind>,
    calls: Calls,
}

impl FakeProbe {
    fn resident(mut self, path: &str, percent: u64) -> Self {
        self.percent.insert(path.into(), percent);
        self
    }

    fn failing(mut self, path: &str, kind: io::ErrorKind) -> Self {
        self.errors.insert(path.into(), kind);
        self
    }
}

impl ResidencyProbe for FakeProbe {
    fn resident_bytes(&self, path: &Path, ranges: &[(u64, u64)]) -> io::Result<Vec<u64>> {
        self.calls
            .lock()
            .unwrap()
            .push((path.to_path_buf(), ranges.to_vec()));
        if let Some(kind) = self.errors.get(path) {
            return Err(io::Error::from(*kind));
        }
        let percent = self.percent.get(path).copied().unwrap_or(0);
        Ok(ranges.iter().map(|(_, len)| len * percent / 100).collect())
    }
}

/// A map: file path, offset, length.
type Map<'a> = (&'a str, u64, u64);

/// Builds stores from `(exe, running, maps)`.
fn stores(exes: &[(&str, bool, &[Map])]) -> Stores {
    let mut stores = Stores::default();
    for (exe, running, maps) in exes {
        let exe_id = stores.ensure_exe(ExeKey::new(*exe));
        stores.exes.get_mut(exe_id).unwrap().running = *running;
        for (path, offset, length) in *maps {
            let map_id = stores.ensure_map(MapSegment::new(*path, *offset, *length, 0));
            stores.attach_map(exe_id, map_id);
        }
    }
    stores
}

fn set_running(stores: &mut Stores, exe: &str) {
    let exe_id = stores.exes.id_by_key(&ExeKey::new(exe)).unwrap();
    stores.exes.get_mut(exe_id).unwrap().running = true;
}

#[test]
fn a_launch_is_scored_by_what_was_resident_before_it() {
    let mut stores = stores(&[(
        "/usr/bin/editor",
        false,
        &[("/usr/bin/editor", 0, 8192), ("/usr/lib/libui.so", 0, 4096)],
    )]);
    let probe = FakeProbe::default()
        .resident("/usr/bin/editor", 50)
        .resident("/usr/lib/libui.so", 100);
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);
    set_running(&mut stores, "/usr/bin/editor");
    let hits = tracker.score(&stores, &[ExeKey::new("/usr/bin/editor")]);

    assert_eq!(
        hits,
        vec![LaunchHit {
            exe: ExeKey::new("/usr/bin/editor"),
            mapped_bytes: 12288,
            resident_bytes: 8192,
        }]
    );
    assert_eq!(
        tracker.totals(),
        HitRateTotals {
            launches: 1,
            mapped_bytes: 12288,
            resident_bytes: 8192,
        }
    );
}

// An app needs only the parts of a map it touches. Scoring a launch on the
// whole map would count bytes the app never reads, and a prefetch of exactly
// the touched blocks could never score 100%.
#[test]
fn a_launch_is_scored_on_the_blocks_the_app_touched() {
    const MIB: u64 = 1 << 20;
    let mut stores = Stores::default();
    // Two apps map different parts of one file: the browser the first MiB,
    // of which it touched three blocks, and the helper the second MiB, which
    // has not been sampled.
    let browser = stores.ensure_exe(ExeKey::new("/opt/browser"));
    let helper = stores.ensure_exe(ExeKey::new("/opt/helper"));
    let mut first = MapSegment::new("/opt/libweb.so", 0, MIB, 0);
    first.touched = TouchedBlocks::from_runs(&[(0, 2), (10, 1)], MIB);
    let first = stores.ensure_map(first);
    let second = stores.ensure_map(MapSegment::new("/opt/libweb.so", MIB, MIB, 0));
    stores.attach_map(browser, first);
    stores.attach_map(helper, second);
    let probe = FakeProbe::default().resident("/opt/libweb.so", 50);
    let calls = probe.calls.clone();
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);
    set_running(&mut stores, "/opt/browser");
    let hits = tracker.score(&stores, &[ExeKey::new("/opt/browser")]);

    let mut asked = calls.lock().unwrap()[0].1.clone();
    asked.sort();
    assert_eq!(
        asked,
        vec![
            (0, 2 * TOUCH_BLOCK),
            (10 * TOUCH_BLOCK, TOUCH_BLOCK),
            (MIB, MIB)
        ],
        "the probe should be asked about the touched blocks, and the whole unsampled map"
    );
    assert_eq!(
        hits,
        vec![LaunchHit {
            exe: ExeKey::new("/opt/browser"),
            mapped_bytes: 3 * TOUCH_BLOCK,
            resident_bytes: 3 * TOUCH_BLOCK / 2,
        }],
        "the browser's launch counts its three touched blocks, not the helper's map"
    );
}

#[test]
fn totals_add_up_across_launches() {
    let stores = stores(&[
        ("/usr/bin/mail", false, &[("/usr/bin/mail", 0, 1000)]),
        ("/usr/bin/chat", false, &[("/usr/bin/chat", 0, 3000)]),
    ]);
    let probe = FakeProbe::default()
        .resident("/usr/bin/mail", 100)
        .resident("/usr/bin/chat", 10);
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);
    tracker.score(&stores, &[ExeKey::new("/usr/bin/mail")]);
    tracker.score(&stores, &[ExeKey::new("/usr/bin/chat")]);

    assert_eq!(
        tracker.totals(),
        HitRateTotals {
            launches: 2,
            mapped_bytes: 4000,
            resident_bytes: 1300,
        }
    );
}

/// A running app's files are in memory because it is running, which says
/// nothing about prefetching, so its maps are not sampled.
#[test]
fn running_apps_are_not_sampled() {
    let stores = stores(&[
        ("/usr/bin/shell", true, &[("/usr/bin/shell", 0, 4096)]),
        ("/usr/bin/editor", false, &[("/usr/bin/editor", 0, 4096)]),
    ]);
    let probe = FakeProbe::default();
    let calls = probe.calls.clone();
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);

    let asked: Vec<PathBuf> = calls.lock().unwrap().iter().map(|c| c.0.clone()).collect();
    assert_eq!(asked, vec![PathBuf::from("/usr/bin/editor")]);
    assert!(
        tracker
            .score(&stores, &[ExeKey::new("/usr/bin/shell")])
            .is_empty()
    );
}

#[test]
fn each_file_is_asked_about_once_per_sample() {
    let libc = ("/usr/lib/libc.so", 0, 4096);
    let stores = stores(&[
        (
            "/usr/bin/a",
            false,
            &[libc, ("/usr/lib/libc.so", 4096, 8192)],
        ),
        ("/usr/bin/b", false, &[libc]),
    ]);
    let probe = FakeProbe::default();
    let calls = probe.calls.clone();

    HitRateTracker::default().sample(&stores, &probe);

    let mut libc_calls: Vec<Vec<(u64, u64)>> = calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(path, _)| path == Path::new("/usr/lib/libc.so"))
        .map(|(_, ranges)| ranges.clone())
        .collect();
    assert_eq!(libc_calls.len(), 1);
    libc_calls[0].sort();
    assert_eq!(libc_calls[0], vec![(0, 4096), (4096, 8192)]);
}

#[test]
fn apps_with_no_sample_are_not_scored() {
    let stores = stores(&[("/usr/bin/editor", false, &[("/usr/bin/editor", 0, 4096)])]);
    let mut tracker = HitRateTracker::default();

    let first_launch = tracker.score(&stores, &[ExeKey::new("/usr/bin/editor")]);
    let unknown = tracker.score(&stores, &[ExeKey::new("/usr/bin/new")]);

    assert!(first_launch.is_empty());
    assert!(unknown.is_empty());
    assert_eq!(tracker.totals(), HitRateTotals::default());
}

#[test]
fn unreadable_files_are_left_out_of_the_score() {
    let stores = stores(&[(
        "/usr/bin/editor",
        false,
        &[("/usr/bin/editor", 0, 4096), ("/usr/lib/gone.so", 0, 8192)],
    )]);
    let probe = FakeProbe::default()
        .resident("/usr/bin/editor", 100)
        .failing("/usr/lib/gone.so", io::ErrorKind::NotFound);
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);
    let hits = tracker.score(&stores, &[ExeKey::new("/usr/bin/editor")]);

    assert_eq!(hits[0].mapped_bytes, 4096);
    assert_eq!(hits[0].resident_bytes, 4096);
}

#[test]
fn sampling_stops_when_residency_is_unsupported() {
    let stores = stores(&[("/usr/bin/editor", false, &[("/usr/bin/editor", 0, 4096)])]);
    let probe = FakeProbe::default().failing("/usr/bin/editor", io::ErrorKind::Unsupported);
    let calls = probe.calls.clone();
    let mut tracker = HitRateTracker::default();

    tracker.sample(&stores, &probe);
    tracker.sample(&stores, &probe);

    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(
        tracker
            .score(&stores, &[ExeKey::new("/usr/bin/editor")])
            .is_empty()
    );
}

#[test]
fn a_discarded_sample_scores_nothing() {
    let stores = stores(&[("/usr/bin/editor", false, &[("/usr/bin/editor", 0, 4096)])]);
    let mut tracker = HitRateTracker::default();
    tracker.sample(
        &stores,
        &FakeProbe::default().resident("/usr/bin/editor", 100),
    );

    tracker.discard_sample();

    assert!(
        tracker
            .score(&stores, &[ExeKey::new("/usr/bin/editor")])
            .is_empty()
    );
}

/// Plays a list of scans, one per tick: the exe paths running in each.
struct ScriptedScanner {
    scans: Vec<Vec<&'static str>>,
    next: usize,
}

impl Scanner for ScriptedScanner {
    fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, orchestrator::error::Error> {
        let running = self.scans.get(self.next).cloned().unwrap_or_default();
        self.next += 1;
        let mut events = vec![ObservationEvent::ObsBegin { time, scan_id }];
        for exe in running {
            events.push(ObservationEvent::ExeSeen {
                path: exe.into(),
                pid: 1,
            });
            events.push(ObservationEvent::MapSeen {
                exe_path: exe.into(),
                map: MapSegment::new(exe, 0, 1 << 20, time),
            });
        }
        events.push(ObservationEvent::MemStat {
            mem: MemStat {
                total: 1 << 20,
                free: 1 << 20,
                cached: 0,
                available: 1 << 20,
                pagein: 0,
                pageout: 0,
            },
        });
        events.push(ObservationEvent::ObsEnd {
            time,
            scan_id,
            warnings: Vec::new(),
        });
        Ok(events)
    }
}

async fn engine(measure: bool, probe: FakeProbe) -> PreloadEngine {
    let mut config = Config::default();
    config.model.minsize = 1;
    config.system.exeprefix = vec!["/test/".into(), "!/".into()];
    config.system.mapprefix = vec!["/test/".into(), "!/".into()];
    config.system.measure_hit_rate = measure;
    let scanner = ScriptedScanner {
        // Running, then stopped, then started again.
        scans: vec![vec!["/test/editor"], vec![], vec!["/test/editor"]],
        next: 0,
    };
    let services = Services {
        scanner: Box::new(scanner),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(MarkovPredictor::new(&config)),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(NoopPrefetcher),
        repo: Box::new(NoopRepository),
        clock: Box::new(SystemClock),
        residency: Box::new(probe),
    };
    PreloadEngine::new(config, services).await.unwrap()
}

#[tokio::test]
async fn the_engine_reports_a_relaunch_with_its_residency() {
    let probe = FakeProbe::default().resident("/test/editor", 25);
    let mut engine = engine(true, probe).await;

    let first = engine.tick().await.unwrap();
    let stopped = engine.tick().await.unwrap();
    let relaunch = engine.tick().await.unwrap();

    // The first start has no sample: the model had never seen the app.
    assert!(first.launches.is_empty());
    assert!(stopped.launches.is_empty());
    assert_eq!(
        relaunch.launches,
        vec![LaunchHit {
            exe: ExeKey::new("/test/editor"),
            mapped_bytes: 1 << 20,
            resident_bytes: 1 << 18,
        }]
    );
    assert_eq!(engine.hit_rate().launches, 1);
}

#[tokio::test]
async fn the_engine_measures_nothing_when_disabled() {
    let probe = FakeProbe::default().resident("/test/editor", 25);
    let calls = probe.calls.clone();
    let mut engine = engine(false, probe).await;

    let mut launches = Vec::new();
    for _ in 0..3 {
        launches.extend(engine.tick().await.unwrap().launches);
    }

    assert!(launches.is_empty());
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(engine.hit_rate(), HitRateTotals::default());
}
