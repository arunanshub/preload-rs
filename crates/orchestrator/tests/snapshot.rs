#![forbid(unsafe_code)]

use orchestrator::StateRepository;
use orchestrator::domain::MapKey;
use orchestrator::persistence::{
    ExeMapRecord, ExeRecord, MapRecord, MarkovRecord, SNAPSHOT_SCHEMA_VERSION, SnapshotMeta,
    SqliteRepository, StateSnapshot, StoresSnapshot,
};
use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};
use tempfile::tempdir;

#[tokio::test]
async fn sqlite_roundtrip_snapshot() {
    let dir = tempdir().unwrap();
    let db_path = dir.path().join("state.db");

    let snapshot = StoresSnapshot {
        meta: SnapshotMeta {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            app_version: Some("test".into()),
            created_at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        },
        state: StateSnapshot {
            model_time: 10,
            last_accounting_time: 5,
            exes: vec![ExeRecord {
                path: PathBuf::from("/usr/bin/app"),
                total_running_time: 42,
                last_seen_time: Some(9),
            }],
            maps: vec![MapRecord {
                path: PathBuf::from("/usr/lib/libfoo.so"),
                offset: 0,
                length: 4096,
                update_time: 10,
            }],
            exe_maps: vec![ExeMapRecord {
                exe_path: PathBuf::from("/usr/bin/app"),
                map_key: MapKey::new(PathBuf::from("/usr/lib/libfoo.so"), 0, 4096),
                prob: 1.0,
            }],
            markov_edges: vec![MarkovRecord {
                exe_a: PathBuf::from("/usr/bin/app"),
                exe_b: PathBuf::from("/usr/bin/app2"),
                time_to_leave: [0.0; 4],
                transition_prob: [[0.0; 4]; 4],
                both_running_time: 0,
            }],
        },
    };

    let repo = SqliteRepository::new(db_path).await.unwrap();
    repo.save(&snapshot).await.unwrap();
    let loaded = repo.load().await.unwrap();

    assert_eq!(loaded.state.exes.len(), 1);
    assert_eq!(loaded.state.maps.len(), 1);
    assert_eq!(loaded.state.exe_maps.len(), 1);
    assert_eq!(loaded.state.markov_edges.len(), 1);
    assert_eq!(loaded.state.model_time, 10);
    assert_eq!(loaded.state.last_accounting_time, 5);
    assert_eq!(loaded.meta.created_at, snapshot.meta.created_at);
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
