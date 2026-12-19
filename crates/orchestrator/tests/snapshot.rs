#![forbid(unsafe_code)]

use orchestrator::StateRepository;
use orchestrator::domain::{
    HOURS_PER_WEEK, HourCounts, MapKey, MarkovState, TOUCH_BLOCK, TouchedBlocks,
};
use orchestrator::persistence::{
    ExeMapRecord, ExeRecord, MapRecord, MarkovRecord, SNAPSHOT_SCHEMA_VERSION, SnapshotMeta,
    SqliteRepository, StateSnapshot, StoresSnapshot,
};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};
use tempfile::tempdir;

// Everything the model learned must survive a restart, including which parts
// of each map apps touched: losing those would make preload read whole maps
// again until it has sampled every app anew.
#[tokio::test]
async fn sqlite_roundtrip_snapshot() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");

    let mut launches = [0.0; HOURS_PER_WEEK];
    launches[9] = 2.5;
    launches[167] = 0.25;
    let mut scans = [0.0; HOURS_PER_WEEK];
    scans[9] = 360.0;
    scans[100] = 90.5;
    let snapshot = StoresSnapshot {
        meta: SnapshotMeta {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            app_version: Some("test".into()),
            created_at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        },
        state: StateSnapshot {
            model_time: 10,
            last_accounting_time: 5,
            scans_by_hour: HourCounts::from_array(scans),
            exes: vec![
                ExeRecord {
                    path: PathBuf::from("/usr/bin/app"),
                    total_running_time: 42,
                    last_seen_time: Some(9),
                    running: true,
                    launches_by_hour: HourCounts::from_array(launches),
                },
                // An exe never seen to start keeps no counts.
                ExeRecord {
                    path: PathBuf::from("/usr/bin/app2"),
                    total_running_time: 1,
                    last_seen_time: None,
                    running: false,
                    launches_by_hour: HourCounts::default(),
                },
            ],
            maps: vec![
                MapRecord {
                    path: PathBuf::from("/usr/lib/libfoo.so"),
                    offset: 0,
                    length: 4096,
                    update_time: 10,
                    touched: None,
                },
                MapRecord {
                    path: PathBuf::from("/usr/lib/libbar.so"),
                    offset: 8192,
                    length: 100 * TOUCH_BLOCK,
                    update_time: 7,
                    touched: TouchedBlocks::from_runs(&[(0, 2), (70, 30)], 100 * TOUCH_BLOCK),
                },
            ],
            exe_maps: vec![ExeMapRecord {
                exe_path: PathBuf::from("/usr/bin/app"),
                map_key: MapKey::new(PathBuf::from("/usr/lib/libfoo.so"), 0, 4096),
                prob: 1.0,
            }],
            markov_edges: vec![MarkovRecord {
                exe_a: 0,
                exe_b: 1,
                time_to_leave: [0.0, 1.5, 2.5, 3.5],
                transition_prob: [
                    [0.0, 0.25, 0.5, 0.25],
                    [0.125, 0.0, 0.0, 0.875],
                    [1.0, 0.0, 0.0, 0.0],
                    [0.0, 0.5, 0.5, 0.0],
                ],
                both_running_time: 6,
                state: Some(MarkovState::AOnly),
                last_change_time: Some(8),
                state_last_left: Some([1, 2, 3, 4]),
            }],
        },
    };

    let repo = SqliteRepository::new(db_path).await.unwrap();
    repo.save(&snapshot).await.unwrap();
    let loaded = repo.load().await.unwrap();

    assert_eq!(
        loaded.state.exes, snapshot.state.exes,
        "exes should load as saved"
    );
    let maps = |snapshot: &StoresSnapshot| {
        let mut maps: Vec<_> = snapshot
            .state
            .maps
            .iter()
            .map(|map| {
                let touched = map.touched.clone();
                (
                    map.path.clone(),
                    map.offset,
                    map.length,
                    map.update_time,
                    touched,
                )
            })
            .collect();
        maps.sort_by(|a, b| a.0.cmp(&b.0));
        maps
    };
    assert_eq!(maps(&loaded), maps(&snapshot), "maps should load as saved");
    assert_eq!(loaded.state.exe_maps.len(), 1);
    assert_eq!(
        loaded.state.markov_edges, snapshot.state.markov_edges,
        "edges should load as saved, with their state and clocks"
    );
    assert_eq!(loaded.state.model_time, 10);
    assert_eq!(loaded.state.last_accounting_time, 5);
    assert_eq!(
        loaded.state.scans_by_hour, snapshot.state.scans_by_hour,
        "scans in each hour should load as saved"
    );
    assert_eq!(loaded.meta.created_at, snapshot.meta.created_at);

    // preload saves every hour into the same database. A later save
    // replaces what the earlier one wrote: the edge as it is now, once.
    let mut later = snapshot.clone();
    later.state.markov_edges[0].both_running_time = 60;
    repo.save(&later).await.unwrap();
    assert_eq!(
        repo.load().await.unwrap().state.markov_edges,
        later.state.markov_edges,
        "a second save should replace the edges of the first"
    );
}

// A database written by an older version must still load. What it lacks is
// unknown: maps not yet sampled are prefetched whole, and edges without a
// saved state or clock are rebuilt as older versions did.
#[tokio::test]
async fn a_database_from_an_older_version_loads_with_what_it_lacks_unknown() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    {
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true);
        let pool = sqlx::SqlitePool::connect_with(options).await.unwrap();
        sqlx::raw_sql(include_str!("../migrations/20260131000000_init.sql"))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::raw_sql(
            "INSERT INTO maps (path, offset, length, update_time) \
             VALUES ('/usr/lib/libfoo.so', 0, 4096, 3); \
             INSERT INTO exes (path, total_running_time, last_seen_time) \
             VALUES ('/usr/bin/app', 40, 2), ('/usr/bin/app2', 20, 3); \
             INSERT INTO markovs (exe_a, exe_b, time_to_leave, transition_prob, both_running_time) \
             VALUES ('/usr/bin/app', '/usr/bin/app2', zeroblob(16), zeroblob(64), 10)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }

    let repo = SqliteRepository::new(db_path).await.unwrap();
    let loaded = repo.load().await.unwrap();

    let map = &loaded.state.maps[0];
    assert_eq!(
        (&map.path, map.offset, map.length, map.update_time),
        (&PathBuf::from("/usr/lib/libfoo.so"), 0, 4096, 3)
    );
    assert_eq!(map.touched, None, "an old map has no touched blocks yet");
    assert!(
        loaded
            .state
            .exes
            .iter()
            .all(|exe| !exe.running && exe.launches_by_hour.is_empty()),
        "an old exe was not known to be running or to have started: {:?}",
        loaded.state.exes
    );
    assert!(
        loaded.state.scans_by_hour.is_empty(),
        "an old state counted no scans by hour"
    );
    let edge = &loaded.state.markov_edges[0];
    assert_eq!(
        (
            edge.both_running_time,
            edge.state,
            edge.last_change_time,
            edge.state_last_left
        ),
        (10, None, None, None),
        "an old edge has no saved state or clocks"
    );

    // The next save moves the edge to the current layout. Loading after it
    // must find the edge once, with what it lacked filled in as a restore
    // fills it in: the state its exes were in, clocks at the model time.
    repo.save(&loaded).await.unwrap();
    let resaved = repo.load().await.unwrap();
    assert_eq!(
        resaved.state.markov_edges.len(),
        1,
        "the edge should load once after the save: {:?}",
        resaved.state.markov_edges
    );
    let edge = &resaved.state.markov_edges[0];
    let path = |index: usize| resaved.state.exes[index].path.clone();
    assert_eq!(
        (path(edge.exe_a), path(edge.exe_b)),
        (
            PathBuf::from("/usr/bin/app"),
            PathBuf::from("/usr/bin/app2")
        )
    );
    assert_eq!(
        (
            edge.both_running_time,
            edge.state,
            edge.last_change_time,
            edge.state_last_left
        ),
        (10, Some(MarkovState::Neither), Some(0), Some([0; 4])),
        "the saved edge keeps what it had and gains a state and clocks"
    );
}

// A save rewrites the whole model, and SQLite keeps its write-ahead log at
// its largest size for reuse. Without emptying it, the model would take
// twice its size on disk: 130 MiB instead of 65 MiB with 1000 apps.
#[tokio::test]
async fn a_save_leaves_the_write_ahead_log_empty() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    let repo = SqliteRepository::new(db_path).await.unwrap();
    let mut snapshot = repo.load().await.unwrap();
    snapshot.state.exes = (0..50)
        .map(|i| ExeRecord {
            path: PathBuf::from(format!("/usr/bin/app{i}")),
            total_running_time: 0,
            last_seen_time: Some(0),
            running: false,
            launches_by_hour: HourCounts::default(),
        })
        .collect();
    for a in 0..50 {
        for b in a + 1..50 {
            snapshot.state.markov_edges.push(MarkovRecord {
                exe_a: a,
                exe_b: b,
                time_to_leave: [1.0; 4],
                transition_prob: [[0.25; 4]; 4],
                both_running_time: 0,
                state: Some(MarkovState::Neither),
                last_change_time: Some(0),
                state_last_left: Some([0; 4]),
            });
        }
    }

    repo.save(&snapshot).await.unwrap();

    let log = std::fs::metadata(dir.path().join("state.db-wal"))
        .unwrap()
        .len();
    assert_eq!(log, 0, "the write-ahead log should be empty after a save");
    let loaded = repo.load().await.unwrap();
    assert_eq!(
        loaded.state.markov_edges.len(),
        50 * 49 / 2,
        "every edge should be in the database itself"
    );
}

/// The permission bits of `path` in octal, as `ls -l` and `chmod` show them.
fn mode(path: &std::path::Path) -> String {
    use std::os::unix::fs::PermissionsExt;
    format!(
        "{:o}",
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    )
}

// The state lists every program each user ran and when, so no other local
// user may read it: not the database, and not the write-ahead log beside it,
// which holds the latest saves.
#[tokio::test]
async fn the_state_database_is_readable_only_by_its_owner() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");

    let repo = SqliteRepository::new(db_path.clone()).await.unwrap();
    repo.save(&repo.load().await.unwrap()).await.unwrap();

    for file in ["state.db", "state.db-wal", "state.db-shm"] {
        assert_eq!(
            mode(&dir.path().join(file)),
            "600",
            "{file} should be private"
        );
    }
}

// Versions before this fix created the database world-readable. Upgrading
// must close that, not only protect new installs.
#[tokio::test]
async fn a_world_readable_state_database_is_made_private() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    {
        let repo = SqliteRepository::new(db_path.clone()).await.unwrap();
        repo.save(&repo.load().await.unwrap()).await.unwrap();
    }
    for file in ["state.db", "state.db-wal", "state.db-shm"] {
        let path = dir.path().join(file);
        if !path.exists() {
            std::fs::write(&path, b"").unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }

    let repo = SqliteRepository::new(db_path).await.unwrap();

    for file in ["state.db", "state.db-wal", "state.db-shm"] {
        assert_eq!(
            mode(&dir.path().join(file)),
            "600",
            "{file} should be made private"
        );
    }
    repo.load()
        .await
        .expect("the narrowed database should still load");
}

// preload may run against a database it doesn't own, such as one restored by
// root. Changing the mode of such a file fails, so a database that is already
// private must be left alone, or the daemon would not start.
#[tokio::test]
async fn a_private_state_database_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");
    drop(SqliteRepository::new(db_path.clone()).await.unwrap());
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o700)).unwrap();

    SqliteRepository::new(db_path.clone()).await.unwrap();

    assert_eq!(
        mode(&db_path),
        "700",
        "an owner-only database should keep its mode"
    );
}
