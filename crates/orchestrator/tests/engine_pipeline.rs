#![forbid(unsafe_code)]

use config::{Config, MemoryPolicy, SortStrategy};
use orchestrator::clock::SystemClock;
use orchestrator::domain::{MapSegment, MemStat, TouchedBlocks};
use orchestrator::observation::{
    DefaultAdmissionPolicy, DefaultModelUpdater, Observation, ObservationEvent, Scanner,
};
use orchestrator::persistence::{NoopRepository, SqliteRepository};
use orchestrator::prediction::{Prediction, Predictor};
use orchestrator::prefetch::{
    GreedyPrefetchPlanner, NoopPrefetcher, PrefetchPlan, PrefetchReport, Prefetcher,
};
use orchestrator::{PreloadEngine, Services};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

#[derive(Debug)]
struct StaticScanner {
    observation: Observation,
}

impl Scanner for StaticScanner {
    fn scan(
        &mut self,
        _time: u64,
        _scan_id: u64,
    ) -> Result<Observation, orchestrator::error::Error> {
        Ok(self.observation.clone())
    }
}

#[derive(Debug)]
struct PathScorePredictor {
    scores: Vec<(PathBuf, f32)>,
}

impl Predictor for PathScorePredictor {
    fn predict(&self, stores: &orchestrator::stores::Stores) -> Prediction {
        let mut prediction = Prediction::default();
        for (map_id, map) in stores.maps.iter() {
            if let Some(score) = self
                .scores
                .iter()
                .find(|(path, _)| path == &map.path)
                .map(|(_, score)| *score)
            {
                prediction.map_scores.insert(map_id, score);
            }
        }
        prediction
    }
}

#[derive(Debug, Default)]
struct SpyPrefetcher {
    plans: Arc<Mutex<Vec<PrefetchPlan>>>,
}

impl SpyPrefetcher {
    fn take_inner(plans: &Arc<Mutex<Vec<PrefetchPlan>>>) -> Vec<PrefetchPlan> {
        let mut guard = plans.lock().unwrap();
        std::mem::take(&mut *guard)
    }
}

#[async_trait::async_trait]
impl Prefetcher for SpyPrefetcher {
    async fn execute(
        &self,
        plan: &PrefetchPlan,
        _stores: &orchestrator::stores::Stores,
    ) -> PrefetchReport {
        self.plans.lock().unwrap().push(plan.clone());
        PrefetchReport {
            num_maps: plan.maps.len(),
            total_bytes: plan.total_bytes,
            failures: Vec::new(),
            deferred: 0,
        }
    }
}

#[tokio::test]
async fn engine_tick_flows_through_pipeline() {
    let exe_path = PathBuf::from("/test/exe");
    let map_a = PathBuf::from("/test/map-a");
    let map_b = PathBuf::from("/test/map-b");

    let observation = vec![
        ObservationEvent::ObsBegin {
            time: 0,
            scan_id: 1,
        },
        ObservationEvent::ExeSeen {
            path: exe_path.clone(),
            pid: 1234,
        },
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map: MapSegment::new(map_a.clone(), 0, 2048, 0),
        },
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map: MapSegment::new(map_b.clone(), 0, 1024, 0),
        },
        ObservationEvent::MemStat {
            mem: MemStat {
                total: 0,
                free: 64,
                cached: 0,
                available: 0,
                pagein: 0,
                pageout: 0,
            },
        },
        ObservationEvent::ObsEnd {
            time: 0,
            scan_id: 1,
            warnings: Vec::new(),
        },
    ];

    let mut config = Config::default();
    config.model.minsize = 1;
    config.model.memory = MemoryPolicy {
        memtotal: 0,
        memfree: 100,
        memcached: 0,
        memavailable: 0,
    };
    config.system.exeprefix = vec!["!/".into(), "/test/".into()];
    config.system.mapprefix = vec!["!/".into(), "/test/".into()];
    config.system.sortstrategy = SortStrategy::None;

    let spy = SpyPrefetcher::default();
    let spy_handle = spy.plans.clone();

    let services = Services {
        scanner: Box::new(StaticScanner { observation }),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(PathScorePredictor {
            scores: vec![(map_a.clone(), 0.9), (map_b.clone(), 0.1)],
        }),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(spy),
        repo: Box::new(NoopRepository),
        clock: Box::new(SystemClock),
        residency: Box::new(orchestrator::NoopResidencyProbe),
    };

    let mut engine = PreloadEngine::new(config, services).await.unwrap();
    let report = engine.tick().await.unwrap();
    assert_eq!(report.prediction.num_maps_scored, 2, "{report:?}");

    let plans = SpyPrefetcher::take_inner(&spy_handle);
    assert_eq!(plans.len(), 1);
    let plan = &plans[0];
    assert_eq!(plan.maps.len(), 2);
    assert_eq!(plan.total_bytes, 2048 + 1024);

    let stores = engine.stores();
    let map_ids = plan.maps.clone();
    let first_path = stores.maps.get(map_ids[0]).unwrap().path.clone();
    let second_path = stores.maps.get(map_ids[1]).unwrap().path.clone();
    assert_eq!(first_path, map_a);
    assert_eq!(second_path, map_b);
}

#[tokio::test]
async fn engine_persists_and_loads_state() {
    // Real files: loading forgets exes and maps whose files no longer exist.
    let files = tempdir().unwrap();
    let exe_path = files.path().join("exe");
    let map_a = files.path().join("map-a");
    let map_b = files.path().join("map-b");
    for path in [&exe_path, &map_a, &map_b] {
        std::fs::write(path, b"").unwrap();
    }
    let prefix = format!("{}/", files.path().display());

    let observation = vec![
        ObservationEvent::ObsBegin {
            time: 10,
            scan_id: 1,
        },
        ObservationEvent::ExeSeen {
            path: exe_path.clone(),
            pid: 1234,
        },
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map: MapSegment::new(map_a.clone(), 0, 2048, 10),
        },
        ObservationEvent::MapSeen {
            exe_path: exe_path.clone(),
            map: MapSegment::new(map_b.clone(), 0, 1024, 10),
        },
        ObservationEvent::MapTouched {
            map: MapSegment::new(map_a.clone(), 0, 2048, 10).key(),
            blocks: TouchedBlocks::from_runs(&[(0, 1)], 2048).unwrap(),
        },
        ObservationEvent::ObsEnd {
            time: 10,
            scan_id: 1,
            warnings: Vec::new(),
        },
    ];

    let mut config = Config::default();
    config.model.minsize = 1;
    config.system.exeprefix = vec!["!/".into(), prefix.clone()];
    config.system.mapprefix = vec!["!/".into(), prefix];
    config.system.dopredict = false;

    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let repo = SqliteRepository::new(db_path.clone()).await.unwrap();

    let services = Services {
        scanner: Box::new(StaticScanner { observation }),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(PathScorePredictor { scores: Vec::new() }),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(NoopPrefetcher),
        repo: Box::new(repo),
        clock: Box::new(SystemClock),
        residency: Box::new(orchestrator::NoopResidencyProbe),
    };

    let mut engine = PreloadEngine::new(config.clone(), services).await.unwrap();
    let _ = engine.tick().await.unwrap();
    engine.save().await.unwrap();
    let saved_times = (
        engine.stores().model_time,
        engine.stores().last_accounting_time,
    );
    assert_ne!(saved_times, (0, 0), "the tick advanced model time");

    let repo = SqliteRepository::new(db_path).await.unwrap();
    let services = Services {
        scanner: Box::new(StaticScanner {
            observation: Vec::new(),
        }),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(PathScorePredictor { scores: Vec::new() }),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(NoopPrefetcher),
        repo: Box::new(repo),
        clock: Box::new(SystemClock),
        residency: Box::new(orchestrator::NoopResidencyProbe),
    };

    let engine = PreloadEngine::load(config, services).await.unwrap();
    let stores = engine.stores();
    // Model time keeps counting from where it stopped, so time-decayed
    // statistics and the active window stay consistent across restarts.
    assert_eq!(
        (stores.model_time, stores.last_accounting_time),
        saved_times
    );

    let exe_id = stores
        .exes
        .iter()
        .find(|(_, exe)| exe.key.path() == &exe_path)
        .map(|(id, _)| id)
        .expect("exe missing after reload");

    // Which parts of a map apps touched is learned over many scans; a restart
    // must not forget it.
    let maps: std::collections::HashMap<_, _> = stores
        .exe_maps
        .maps_for_exe(exe_id)
        .filter_map(|map_id| stores.maps.get(map_id))
        .map(|map| (map.path.clone(), map.touched.clone()))
        .collect();

    let expected: std::collections::HashMap<_, _> = [
        (map_a, TouchedBlocks::from_runs(&[(0, 1)], 2048)),
        (map_b, None),
    ]
    .into_iter()
    .collect();
    assert_eq!(maps, expected);
}

/// The apps running at one scan: each exe with its one library.
type Scan = Vec<(PathBuf, PathBuf)>;

/// Hands out a fixed script of scans: each scan lists the apps running then,
/// each with one library of its own. Engines that share the script continue
/// where the last one stopped.
#[derive(Debug, Clone)]
struct ScriptedScanner {
    scans: Arc<Mutex<std::collections::VecDeque<Scan>>>,
}

impl Scanner for ScriptedScanner {
    fn scan(&mut self, time: u64, scan_id: u64) -> Result<Observation, orchestrator::error::Error> {
        let running = self.scans.lock().unwrap().pop_front().unwrap_or_default();
        let mut observation = vec![ObservationEvent::ObsBegin { time, scan_id }];
        for (pid, (exe, lib)) in running.into_iter().enumerate() {
            observation.push(ObservationEvent::ExeSeen {
                path: exe.clone(),
                pid: pid as u32 + 100,
            });
            observation.push(ObservationEvent::MapSeen {
                exe_path: exe,
                map: MapSegment::new(lib, 0, 4096, time),
            });
        }
        observation.push(ObservationEvent::ObsEnd {
            time,
            scan_id,
            warnings: Vec::new(),
        });
        Ok(observation)
    }
}

/// One edge as seen from the pair `(x, y)` with `x` the smaller path, so two
/// engines that numbered the apps differently still compare equal.
#[derive(Debug, PartialEq)]
struct EdgeSeenFromX {
    state: usize,
    last_change_time: u64,
    state_last_left: [u64; 4],
    time_to_leave: [f32; 4],
    transition_prob: [[f32; 4]; 4],
    both_running_time: u64,
}

/// What the model has learned, keyed by path instead of by id.
#[derive(Debug, PartialEq)]
struct Learned {
    model_time: u64,
    exes: std::collections::BTreeMap<PathBuf, (bool, u64, Option<u64>)>,
    active: std::collections::BTreeSet<PathBuf>,
    edges: std::collections::BTreeMap<(PathBuf, PathBuf), EdgeSeenFromX>,
}

fn learned(stores: &orchestrator::stores::Stores) -> Learned {
    let path = |id| stores.exes.get(id).unwrap().key.path().clone();
    let exes = stores
        .exes
        .iter()
        .map(|(_, exe)| {
            let seen = (exe.running, exe.total_running_time, exe.last_seen_time);
            (exe.key.path().clone(), seen)
        })
        .collect();
    let active = stores.active.exes().into_iter().map(path).collect();
    let edges = stores
        .markov
        .iter()
        .map(|(key, edge)| {
            let (a, b) = (path(key.a()), path(key.b()));
            // States are "only a runs" (1) and "only b runs" (2): from the
            // other end of the edge, those two swap.
            let at: [usize; 4] = if a < b { [0, 1, 2, 3] } else { [0, 2, 1, 3] };
            let seen = EdgeSeenFromX {
                state: at[edge.state.index()],
                last_change_time: edge.last_change_time,
                state_last_left: at.map(|s| edge.state_last_left[s]),
                time_to_leave: at.map(|s| edge.time_to_leave[s]),
                transition_prob: at.map(|from| at.map(|to| edge.transition_prob[from][to])),
                both_running_time: edge.both_running_time,
            };
            (if a < b { (a, b) } else { (b, a) }, seen)
        })
        .collect();
    Learned {
        model_time: stores.model_time,
        exes,
        active,
        edges,
    }
}

// preload stops at every shutdown and is often restarted on its own, by a
// package upgrade for example. Anything a restart forgets or resets is learned
// wrong: a reset clock makes the first launch after boot count for almost
// nothing, and a reset state records transitions that never happened.
#[tokio::test]
async fn a_restart_between_scans_changes_nothing_the_model_learns() {
    let files = tempdir().unwrap();
    let app = |name: &str| {
        let exe = files.path().join(name);
        let lib = files.path().join(format!("{name}.so"));
        std::fs::write(&exe, b"").unwrap();
        std::fs::write(&lib, b"").unwrap();
        (exe, lib)
    };
    let (editor, browser, player) = (app("editor"), app("browser"), app("player"));
    let script: Vec<Scan> = vec![
        vec![editor.clone(), player.clone()],
        vec![editor.clone(), player.clone()],
        vec![editor.clone()],
        vec![editor.clone(), browser.clone()],
        // The restart happens here, with the editor and browser running.
        vec![editor.clone(), browser.clone()],
        vec![editor.clone()],
        vec![browser.clone()],
        vec![editor.clone(), browser.clone()],
    ];
    let restart_after = 4;

    let prefix = format!("{}/", files.path().display());
    let mut config = Config::default();
    config.model.minsize = 1;
    config.model.cycle = std::time::Duration::from_secs(20);
    // Three scans: the player drops out of the active set during the run.
    config.model.active_window = std::time::Duration::from_secs(60);
    config.system.exeprefix = vec!["!/".into(), prefix.clone()];
    config.system.mapprefix = vec!["!/".into(), prefix];
    config.system.dopredict = false;

    let services =
        |scanner: &ScriptedScanner, repo: Box<dyn orchestrator::StateRepository>| Services {
            scanner: Box::new(scanner.clone()),
            admission: Box::new(DefaultAdmissionPolicy::new(&config)),
            updater: Box::new(DefaultModelUpdater::new(&config)),
            predictor: Box::new(PathScorePredictor { scores: Vec::new() }),
            planner: Box::new(GreedyPrefetchPlanner::new(&config)),
            prefetcher: Box::new(NoopPrefetcher),
            repo,
            clock: Box::new(SystemClock),
            residency: Box::new(orchestrator::NoopResidencyProbe),
        };

    let straight = ScriptedScanner {
        scans: Arc::new(Mutex::new(script.clone().into())),
    };
    let mut engine = PreloadEngine::new(
        config.clone(),
        services(&straight, Box::new(NoopRepository)),
    )
    .await
    .unwrap();
    for _ in 0..script.len() {
        engine.tick().await.unwrap();
    }
    let without_restart = learned(engine.stores());

    let dir = tempdir().unwrap();
    let db = dir.path().join("state.db");
    let restarted = ScriptedScanner {
        scans: Arc::new(Mutex::new(script.clone().into())),
    };
    let repo = SqliteRepository::new(db.clone()).await.unwrap();
    let mut engine = PreloadEngine::new(config.clone(), services(&restarted, Box::new(repo)))
        .await
        .unwrap();
    for _ in 0..restart_after {
        engine.tick().await.unwrap();
    }
    engine.save().await.unwrap();
    drop(engine);
    let repo = SqliteRepository::new(db).await.unwrap();
    let mut engine = PreloadEngine::load(config.clone(), services(&restarted, Box::new(repo)))
        .await
        .unwrap();
    for _ in restart_after..script.len() {
        engine.tick().await.unwrap();
    }

    assert!(
        !without_restart.edges.is_empty(),
        "the script should teach the model some transitions"
    );
    assert_eq!(learned(engine.stores()), without_restart);
}
