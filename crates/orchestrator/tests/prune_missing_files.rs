#![forbid(unsafe_code)]

use config::Config;
use orchestrator::clock::SystemClock;
use orchestrator::domain::MapSegment;
use orchestrator::observation::{
    DefaultAdmissionPolicy, DefaultModelUpdater, Observation, ObservationEvent, Scanner,
};
use orchestrator::persistence::NoopRepository;
use orchestrator::prediction::MarkovPredictor;
use orchestrator::prefetch::{GreedyPrefetchPlanner, NoopPrefetcher};
use orchestrator::{PreloadEngine, PruneReport, Services};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Scanner that reports whatever observation the test last set.
struct ScriptedScanner(Arc<Mutex<Observation>>);

impl Scanner for ScriptedScanner {
    fn scan(
        &mut self,
        _time: u64,
        _scan_id: u64,
    ) -> Result<Observation, orchestrator::error::Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

fn running(exe: &Path, lib: &Path, size: u64) -> Observation {
    vec![
        ObservationEvent::ObsBegin {
            time: 0,
            scan_id: 0,
        },
        ObservationEvent::ExeSeen {
            path: exe.to_path_buf(),
            pid: 1,
        },
        ObservationEvent::MapSeen {
            exe_path: exe.to_path_buf(),
            map: MapSegment::new(lib, 0, size, 0),
        },
        ObservationEvent::ObsEnd {
            time: 0,
            scan_id: 0,
            warnings: Vec::new(),
        },
    ]
}

#[tokio::test]
async fn upgraded_libraries_and_removed_apps_are_forgotten() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("app");
    let old_lib = dir.path().join("libfoo.so.1.0");
    let new_lib = dir.path().join("libfoo.so.1.1");
    std::fs::write(&exe, b"").unwrap();
    std::fs::write(&old_lib, b"").unwrap();

    let mut config = Config::default();
    config.model.minsize = 1;
    config.system.exeprefix = vec![dir.path().to_string_lossy().into_owned()];
    config.system.mapprefix = vec![dir.path().to_string_lossy().into_owned()];

    let observation = Arc::new(Mutex::new(running(&exe, &old_lib, 4096)));
    let services = Services {
        scanner: Box::new(ScriptedScanner(observation.clone())),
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
    engine.tick().await.unwrap();

    // A package upgrade replaces the library; the app runs against the new one.
    std::fs::remove_file(&old_lib).unwrap();
    std::fs::write(&new_lib, b"").unwrap();
    *observation.lock().unwrap() = running(&exe, &new_lib, 4096);
    engine.tick().await.unwrap();

    let map_paths = |engine: &PreloadEngine| -> Vec<PathBuf> {
        engine
            .stores()
            .maps
            .iter()
            .map(|(_, m)| m.path.clone())
            .collect()
    };
    assert_eq!(
        map_paths(&engine).len(),
        2,
        "both versions are known before pruning"
    );

    let report = engine.prune_missing_files();
    assert_eq!(report, PruneReport { exes: 0, maps: 1 });
    assert_eq!(map_paths(&engine), vec![new_lib.clone()]);

    // Uninstalling the app forgets it and its now-orphaned maps.
    std::fs::remove_file(&exe).unwrap();
    let report = engine.prune_missing_files();
    assert_eq!(report, PruneReport { exes: 1, maps: 1 });
    assert_eq!(engine.stores().exes.iter().count(), 0);
    assert_eq!(engine.stores().maps.iter().count(), 0);
}
