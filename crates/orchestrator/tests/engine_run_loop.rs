#![forbid(unsafe_code)]

//! The daemon's main loop: pacing, autosave, control events, shutdown and
//! hourly maintenance. A manual clock drives hours of model time instantly.

use config::Config;
use orchestrator::clock::Clock;
use orchestrator::domain::MapSegment;
use orchestrator::error::Error;
use orchestrator::observation::{
    DefaultAdmissionPolicy, DefaultModelUpdater, Observation, ObservationEvent, Scanner,
};
use orchestrator::persistence::{NoopRepository, StateRepository, StoresSnapshot};
use orchestrator::prediction::MarkovPredictor;
use orchestrator::prefetch::{GreedyPrefetchPlanner, NoopPrefetcher};
use orchestrator::{ControlEvent, PreloadEngine, ReloadBundle, Services};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// A clock that moves only when the engine sleeps, and records each sleep.
#[derive(Clone)]
struct ManualClock {
    start: Instant,
    elapsed: Arc<Mutex<Duration>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
    /// Whether a sleep never ends, as a long one seen from inside it.
    stalled: Arc<std::sync::atomic::AtomicBool>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Arc::default(),
            sleeps: Arc::default(),
            stalled: Arc::default(),
        }
    }

    fn stall_sleeps(&self) {
        self.stalled.store(true, Ordering::SeqCst);
    }

    fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl Clock for ManualClock {
    fn now(&self) -> Instant {
        self.start + *self.elapsed.lock().unwrap()
    }

    async fn sleep(&self, duration: Duration) {
        self.sleeps.lock().unwrap().push(duration);
        if self.stalled.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        *self.elapsed.lock().unwrap() += duration;
    }
}

/// Reports `first` on the first scan and nothing afterwards, takes
/// `SCAN_TIME` of the clock's time per scan, and requests shutdown during scan
/// number `stop_at`.
struct ScriptedScanner {
    first: Vec<ObservationEvent>,
    clock: ManualClock,
    stop_at: Arc<Mutex<(u64, CancellationToken)>>,
}

/// How long each scan takes on the manual clock.
const SCAN_TIME: Duration = Duration::from_secs(5);

impl Scanner for ScriptedScanner {
    fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, Error> {
        *self.clock.elapsed.lock().unwrap() += SCAN_TIME;
        let mut events = vec![ObservationEvent::ObsBegin { time, scan_id }];
        events.append(&mut self.first);
        events.push(ObservationEvent::ObsEnd {
            time,
            scan_id,
            warnings: Vec::new(),
        });
        let (stop_at, cancel) = &*self.stop_at.lock().unwrap();
        if scan_id == *stop_at {
            cancel.cancel();
        }
        Ok(events)
    }
}

#[derive(Clone, Default)]
struct CountingRepository {
    saves: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl StateRepository for CountingRepository {
    async fn load(&self) -> Result<StoresSnapshot, Error> {
        NoopRepository.load().await
    }

    async fn save(&self, _snapshot: &StoresSnapshot) -> Result<(), Error> {
        self.saves.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

struct Harness {
    engine: PreloadEngine,
    clock: ManualClock,
    saves: Arc<AtomicUsize>,
    stop_at: Arc<Mutex<(u64, CancellationToken)>>,
}

impl Harness {
    async fn new(config: Config, first_scan: Vec<ObservationEvent>) -> Self {
        let clock = ManualClock::new();
        let repo = CountingRepository::default();
        let stop_at = Arc::new(Mutex::new((0, CancellationToken::new())));
        let services = Services {
            scanner: Box::new(ScriptedScanner {
                first: first_scan,
                clock: clock.clone(),
                stop_at: stop_at.clone(),
            }),
            admission: Box::new(DefaultAdmissionPolicy::new(&config)),
            updater: Box::new(DefaultModelUpdater::new(&config)),
            predictor: Box::new(MarkovPredictor::new(&config)),
            planner: Box::new(GreedyPrefetchPlanner::new(&config)),
            prefetcher: Box::new(NoopPrefetcher),
            repo: Box::new(repo.clone()),
            clock: Box::new(clock.clone()),
            residency: Box::new(orchestrator::NoopResidencyProbe),
        };
        Self {
            engine: PreloadEngine::new(config, services).await.unwrap(),
            clock,
            saves: repo.saves,
            stop_at,
        }
    }

    /// Run the loop with `events` queued until shutdown is requested during
    /// scan number `stop_at`.
    async fn run_until_scan(&mut self, stop_at: u64, events: Vec<ControlEvent>) {
        let cancel = CancellationToken::new();
        *self.stop_at.lock().unwrap() = (stop_at, cancel.clone());
        let (tx, rx) = mpsc::unbounded_channel();
        for event in events {
            tx.send(event).unwrap();
        }
        self.engine.run_until(cancel, rx).await.unwrap();
    }

    fn saves(&self) -> usize {
        self.saves.load(Ordering::SeqCst)
    }
}

fn config(cycle_secs: u64, autosave_secs: u64, save_on_shutdown: bool) -> Config {
    let mut config = Config::default();
    config.model.cycle = Duration::from_secs(cycle_secs);
    config.persistence.autosave_interval = Some(Duration::from_secs(autosave_secs));
    config.persistence.save_on_shutdown = save_on_shutdown;
    config
}

/// Scans must start one cycle apart however long a tick takes, and a stopped
/// daemon must keep what it learned.
#[tokio::test]
async fn run_loop_sleeps_out_each_cycle_and_saves_on_shutdown() {
    // An autosave interval of 0 turns autosave off.
    let mut harness = Harness::new(config(20, 0, true), Vec::new()).await;

    harness.run_until_scan(3, Vec::new()).await;

    // Each 5 s scan leaves 15 s of the 20 s cycle to sleep. The third scan
    // asks for shutdown, and the loop stops without sleeping after it.
    let fifteen_seconds = Duration::from_secs(15);
    assert_eq!(harness.clock.sleeps(), vec![fifteen_seconds; 2]);
    assert_eq!(harness.saves(), 1, "only the shutdown save");
}

/// Autosave bounds what a crash loses to one interval of learning.
#[tokio::test]
async fn run_loop_saves_once_per_autosave_interval() {
    let mut harness = Harness::new(config(20, 60, false), Vec::new()).await;

    // Scans end at 5, 25, ... 125 s; the saves fall after 65 s and 125 s.
    harness.run_until_scan(7, Vec::new()).await;

    assert_eq!(harness.saves(), 2);
}

/// SIGHUP and SIGUSR2 arrive as control events: a reload must change how the
/// loop runs, and "save now" must save even with autosave off.
#[tokio::test]
async fn run_loop_applies_control_events_before_the_next_scan() {
    let old = config(20, 0, false);
    let mut harness = Harness::new(old.clone(), Vec::new()).await;
    let mut new = old;
    new.model.cycle = Duration::from_secs(30);
    let reload = ReloadBundle {
        admission: Box::new(DefaultAdmissionPolicy::new(&new)),
        updater: Box::new(DefaultModelUpdater::new(&new)),
        predictor: Box::new(MarkovPredictor::new(&new)),
        planner: Box::new(GreedyPrefetchPlanner::new(&new)),
        prefetcher: Box::new(NoopPrefetcher),
        config: new,
    };

    harness
        .run_until_scan(
            2,
            vec![
                ControlEvent::Reload(Box::new(reload)),
                ControlEvent::SaveNow,
            ],
        )
        .await;

    // The reloaded 30 s cycle leaves 25 s after the first scan; the second
    // asks for shutdown.
    assert_eq!(harness.clock.sleeps(), vec![Duration::from_secs(25)]);
    assert_eq!(harness.saves(), 1);
}

/// systemd waits for a stopped service, and SIGHUP and SIGUSR2 are asked for
/// by a person. Between ticks, with a 20 s cycle by default, the loop must
/// act on them at once, and a control event must not start a scan early.
#[tokio::test]
async fn run_loop_acts_on_signals_while_it_waits_for_the_next_tick() {
    let mut harness = Harness::new(config(20, 0, false), Vec::new()).await;
    // Every wait lasts until something else happens.
    harness.clock.stall_sleeps();
    let cancel = CancellationToken::new();
    let (tx, rx) = mpsc::unbounded_channel();
    let signals = {
        let (clock, saves, cancel) = (harness.clock.clone(), harness.saves.clone(), cancel.clone());
        tokio::spawn(async move {
            while clock.sleeps().is_empty() {
                tokio::task::yield_now().await;
            }
            tx.send(ControlEvent::SaveNow).unwrap();
            while saves.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            cancel.cancel();
        })
    };

    tokio::time::timeout(
        Duration::from_secs(10),
        harness.engine.run_until(cancel, rx),
    )
    .await
    .expect("a shutdown between ticks must not wait for the next tick")
    .unwrap();
    signals.await.unwrap();

    assert_eq!(
        harness.saves(),
        1,
        "a save asked for between ticks happens at once"
    );
    assert_eq!(
        harness.clock.sleeps(),
        vec![Duration::from_secs(15); 2],
        "after the save the loop waits out the same cycle, it does not scan early"
    );
}

/// Files of an uninstalled app are forgotten by the hourly maintenance, not
/// on every scan, which would stat every known file each cycle.
#[tokio::test]
async fn run_loop_forgets_deleted_files_once_an_hour() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("app");
    let lib = dir.path().join("libapp.so");
    std::fs::write(&exe, b"").unwrap();
    std::fs::write(&lib, b"").unwrap();
    let prefix = format!("{}/", dir.path().display());

    let mut config = config(20, 0, false);
    config.model.minsize = 1;
    config.system.exeprefix = vec!["!/".into(), prefix.clone()];
    config.system.mapprefix = vec!["!/".into(), prefix];
    let first_scan = vec![
        ObservationEvent::ExeSeen {
            path: exe.clone(),
            pid: 1,
        },
        ObservationEvent::MapSeen {
            exe_path: exe.clone(),
            map: MapSegment::new(lib.clone(), 0, 4096, 0),
        },
    ];
    let mut harness = Harness::new(config, first_scan).await;
    let knows_app = |harness: &Harness| {
        let exe_known = harness
            .engine
            .stores()
            .exes
            .iter()
            .any(|(_, known)| known.key.path() == &exe);
        exe_known as usize + harness.engine.stores().maps.iter().count()
    };

    harness.run_until_scan(1, Vec::new()).await;
    assert_eq!(
        knows_app(&harness),
        2,
        "the app and its library were learned"
    );

    std::fs::remove_file(&exe).unwrap();
    std::fs::remove_file(&lib).unwrap();

    // Half an hour of scans later the app is still known.
    harness.run_until_scan(1 + 90, Vec::new()).await;
    assert_eq!(knows_app(&harness), 2, "forgotten before the hour was up");

    // Past the hour it is gone.
    harness.run_until_scan(1 + 90 + 100, Vec::new()).await;
    assert_eq!(knows_app(&harness), 0, "still known after an hour");
}
