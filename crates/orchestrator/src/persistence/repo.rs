#![forbid(unsafe_code)]

use crate::domain::{HOURS_PER_WEEK, HourCounts, MarkovState, TouchedBlocks};
use crate::error::Error;
use crate::persistence::edge_rows::{EdgeRows, decode_edge_row};
use crate::persistence::{
    ExeMapRecord, ExeRecord, MapRecord, MarkovRecord, SNAPSHOT_SCHEMA_VERSION, SnapshotMeta,
    StateSnapshot, StoresSnapshot,
};
use async_trait::async_trait;
use sqlx::SqlitePool;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions};
use std::collections::HashMap;
use std::fs::{self, OpenOptions, Permissions};
use std::io;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tracing::debug;

#[async_trait]
pub trait StateRepository: Send + Sync {
    /// Load a snapshot from persistence.
    async fn load(&self) -> Result<StoresSnapshot, Error>;
    /// Persist a snapshot.
    async fn save(&self, snapshot: &StoresSnapshot) -> Result<(), Error>;
}

#[derive(Debug, Default)]
pub struct NoopRepository;

#[async_trait]
impl StateRepository for NoopRepository {
    async fn load(&self) -> Result<StoresSnapshot, Error> {
        Ok(StoresSnapshot {
            meta: SnapshotMeta {
                schema_version: SNAPSHOT_SCHEMA_VERSION,
                app_version: None,
                created_at: None,
            },
            state: StateSnapshot {
                model_time: 0,
                last_accounting_time: 0,
                scans_by_hour: HourCounts::default(),
                exes: Vec::new(),
                maps: Vec::new(),
                exe_maps: Vec::new(),
                markov_edges: Vec::new(),
            },
        })
    }

    async fn save(&self, _snapshot: &StoresSnapshot) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SqliteRepository {
    path: PathBuf,
    pool: SqlitePool,
}

impl SqliteRepository {
    /// Create a repository backed by a SQLite database file.
    pub async fn new(path: PathBuf) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        make_private(&path)?;

        let options = SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal);

        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(sqlx::Error::from)?;

        Ok(Self { path, pool })
    }

    async fn save_snapshot(&self, snapshot: &StoresSnapshot) -> Result<(), Error> {
        let mut tx = self.pool.begin().await?;

        sqlx::query!("DELETE FROM state").execute(&mut *tx).await?;
        sqlx::query!("DELETE FROM exes").execute(&mut *tx).await?;
        sqlx::query!("DELETE FROM maps").execute(&mut *tx).await?;
        sqlx::query!("DELETE FROM exe_maps")
            .execute(&mut *tx)
            .await?;
        sqlx::query!("DELETE FROM markovs")
            .execute(&mut *tx)
            .await?;
        sqlx::query!("DELETE FROM exe_edges")
            .execute(&mut *tx)
            .await?;

        let meta = &snapshot.meta;
        let created_at = meta
            .created_at
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs().to_string());

        let app_version = meta.app_version.clone();
        let schema_version = meta.schema_version as i64;
        let model_time = snapshot.state.model_time as i64;
        let last_accounting_time = snapshot.state.last_accounting_time as i64;
        let scans_by_hour = hour_counts_to_blob(&snapshot.state.scans_by_hour)?;
        sqlx::query!(
            "INSERT INTO state (id, schema_version, app_version, created_at, model_time, last_accounting_time, \
             scans_by_hour) VALUES (1, ?, ?, ?, ?, ?, ?)",
            schema_version,
            app_version,
            created_at,
            model_time,
            last_accounting_time,
            scans_by_hour
        )
        .execute(&mut *tx)
        .await?;

        for (id, exe) in snapshot.state.exes.iter().enumerate() {
            let id = id as i64;
            let path = exe.path.to_string_lossy().to_string();
            let total_running_time = exe.total_running_time as i64;
            let last_seen_time = exe.last_seen_time.map(|v| v as i64);
            let launches_by_hour = hour_counts_to_blob(&exe.launches_by_hour)?;
            sqlx::query!(
                "INSERT INTO exes (id, path, total_running_time, last_seen_time, running, launches_by_hour) \
                 VALUES (?, ?, ?, ?, ?, ?)",
                id,
                path,
                total_running_time,
                last_seen_time,
                exe.running,
                launches_by_hour
            )
            .execute(&mut *tx)
            .await?;
        }

        for map in &snapshot.state.maps {
            let path = map.path.to_string_lossy().to_string();
            let offset = map.offset as i64;
            let length = map.length as i64;
            let update_time = map.update_time as i64;
            let touched = map.touched.as_ref().map(TouchedBlocks::to_bytes);
            sqlx::query!(
                "INSERT INTO maps (path, offset, length, update_time, touched) VALUES (?, ?, ?, ?, ?)",
                path,
                offset,
                length,
                update_time,
                touched
            )
            .execute(&mut *tx)
            .await?;
        }

        for map in &snapshot.state.exe_maps {
            let exe_path = map.exe_path.to_string_lossy().to_string();
            let map_path = map.map_key.path.to_string_lossy().to_string();
            let map_offset = map.map_key.offset as i64;
            let map_length = map.map_key.length as i64;
            let prob = map.prob as f64;
            sqlx::query!(
                "INSERT INTO exe_maps (exe_path, map_path, map_offset, map_length, prob) \
                 VALUES (?, ?, ?, ?, ?)",
                exe_path,
                map_path,
                map_offset,
                map_length,
                prob
            )
            .execute(&mut *tx)
            .await?;
        }

        let edge_rows = EdgeRows::new(&snapshot.state);
        for (exe_id, edges) in edge_rows.rows() {
            let exe_id = i64::from(exe_id);
            sqlx::query!(
                "INSERT INTO exe_edges (exe_id, edges) VALUES (?, ?)",
                exe_id,
                edges
            )
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        // SQLite keeps the write-ahead log at its largest size for reuse, and
        // a save rewrites the whole model: copy the log into the database and
        // empty it, so the model takes its size on disk once, not twice.
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await?;
        debug!(path = %self.path.display(), "snapshot persisted");
        Ok(())
    }

    async fn load_snapshot(&self) -> Result<StoresSnapshot, Error> {
        let mut meta = SnapshotMeta {
            schema_version: SNAPSHOT_SCHEMA_VERSION,
            app_version: None,
            created_at: None,
        };
        let mut state = StateSnapshot {
            model_time: 0,
            last_accounting_time: 0,
            scans_by_hour: HourCounts::default(),
            exes: Vec::new(),
            maps: Vec::new(),
            exe_maps: Vec::new(),
            markov_edges: Vec::new(),
        };

        let row = sqlx::query!(
            "SELECT schema_version as \"schema_version!\", app_version, created_at, \
             model_time as \"model_time!\", last_accounting_time as \"last_accounting_time!\", \
             scans_by_hour FROM state WHERE id = 1"
        )
        .fetch_optional(&self.pool)
        .await?;

        if let Some(row) = row {
            meta.schema_version = row.schema_version as u32;
            meta.app_version = row.app_version;
            meta.created_at = row
                .created_at
                .as_deref()
                .and_then(|s| s.parse::<u64>().ok())
                .map(|secs| SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs));
            state.model_time = row.model_time as u64;
            state.last_accounting_time = row.last_accounting_time as u64;
            state.scans_by_hour = hour_counts_from_blob(row.scans_by_hour);
        }

        let rows = sqlx::query!(
            "SELECT id, path as \"path!\", total_running_time as \"total_running_time!\", last_seen_time, \
             running as \"running!: bool\", launches_by_hour FROM exes"
        )
            .fetch_all(&self.pool)
            .await?;
        // Edges name exes by the id of the last save, or by path in a
        // database from before ids.
        let mut index_by_id = HashMap::new();
        let mut index_by_path = HashMap::new();
        for row in rows {
            if let Some(id) = row.id {
                index_by_id.insert(id, state.exes.len());
            }
            index_by_path.insert(row.path.clone(), state.exes.len());
            state.exes.push(ExeRecord {
                path: PathBuf::from(row.path),
                total_running_time: row.total_running_time as u64,
                last_seen_time: row.last_seen_time.map(|v| v as u64),
                running: row.running,
                launches_by_hour: hour_counts_from_blob(row.launches_by_hour),
            });
        }

        let rows = sqlx::query!(
            "SELECT path as \"path!\", offset as \"offset!\", length as \"length!\", update_time as \"update_time!\", \
             touched FROM maps"
        )
            .fetch_all(&self.pool)
            .await?;
        for row in rows {
            let length = row.length as u64;
            state.maps.push(MapRecord {
                path: PathBuf::from(row.path),
                offset: row.offset as u64,
                length,
                update_time: row.update_time as u64,
                // A blob that doesn't fit the map is ignored: the map is then
                // prefetched whole until it is sampled again.
                touched: row
                    .touched
                    .and_then(|bytes| TouchedBlocks::from_bytes(&bytes, length)),
            });
        }

        let rows = sqlx::query!(
            "SELECT exe_path as \"exe_path!\", map_path as \"map_path!\", map_offset as \"map_offset!\", \
             map_length as \"map_length!\", prob as \"prob!\" FROM exe_maps"
        )
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            state.exe_maps.push(ExeMapRecord {
                exe_path: PathBuf::from(row.exe_path),
                map_key: crate::domain::MapKey::new(
                    row.map_path,
                    row.map_offset as u64,
                    row.map_length as u64,
                ),
                prob: row.prob as f32,
            });
        }

        let rows = sqlx::query!("SELECT exe_id as \"exe_id!\", edges as \"edges!\" FROM exe_edges")
            .fetch_all(&self.pool)
            .await?;
        for row in rows {
            // A row preload did not write is dropped: its edges are rebuilt
            // as the exes run again.
            let (Some(&exe_a), Some(edges)) =
                (index_by_id.get(&row.exe_id), decode_edge_row(&row.edges))
            else {
                continue;
            };
            for (other, edge) in edges {
                let Some(&exe_b) = index_by_id.get(&i64::from(other)) else {
                    continue;
                };
                state.markov_edges.push(MarkovRecord {
                    exe_a,
                    exe_b,
                    time_to_leave: edge.time_to_leave,
                    transition_prob: edge.transition_prob,
                    both_running_time: edge.both_running_time,
                    state: Some(edge.state),
                    last_change_time: Some(edge.last_change_time),
                    state_last_left: Some(edge.state_last_left),
                });
            }
        }

        // Edges as versions before `exe_edges` saved them: a row each, naming
        // the exes by path.
        let rows = sqlx::query!(
            "SELECT exe_a as \"exe_a!\", exe_b as \"exe_b!\", time_to_leave as \"time_to_leave!\", \
             transition_prob as \"transition_prob!\", both_running_time as \"both_running_time!\", \
             state, last_change_time, state_last_left FROM markovs"
        )
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let index = |path: String| {
                index_by_path
                    .get(&path)
                    .copied()
                    .ok_or_else(|| Error::ExeMissing(PathBuf::from(path)))
            };
            let exe_a = index(row.exe_a)?;
            let exe_b = index(row.exe_b)?;
            let ttl = row.time_to_leave;
            let tp = row.transition_prob;
            let time_to_leave: [f32; 4] = rkyv::from_bytes::<[f32; 4], rkyv::rancor::Error>(&ttl)
                .map_err(|err| Error::RkyvDeserialize(err.to_string()))?;
            let transition_prob: [[f32; 4]; 4] =
                rkyv::from_bytes::<[[f32; 4]; 4], rkyv::rancor::Error>(&tp)
                    .map_err(|err| Error::RkyvDeserialize(err.to_string()))?;
            state.markov_edges.push(MarkovRecord {
                exe_a,
                exe_b,
                time_to_leave,
                transition_prob,
                both_running_time: row.both_running_time as u64,
                // A value that doesn't decode is rebuilt on restore, as for a
                // state saved before preload kept it.
                state: row
                    .state
                    .and_then(|state| MarkovState::from_index(usize::try_from(state).ok()?)),
                last_change_time: row.last_change_time.map(|time| time as u64),
                state_last_left: row.state_last_left.and_then(|bytes| {
                    rkyv::from_bytes::<[u64; 4], rkyv::rancor::Error>(&bytes).ok()
                }),
            });
        }

        Ok(StoresSnapshot { meta, state })
    }
}

#[async_trait]
impl StateRepository for SqliteRepository {
    async fn load(&self) -> Result<StoresSnapshot, Error> {
        self.load_snapshot().await
    }

    async fn save(&self, snapshot: &StoresSnapshot) -> Result<(), Error> {
        self.save_snapshot(snapshot).await
    }
}

/// Counts that are all zero are saved as NULL, which takes no space.
fn hour_counts_to_blob(counts: &HourCounts) -> Result<Option<Vec<u8>>, Error> {
    if counts.is_empty() {
        return Ok(None);
    }
    rkyv::to_bytes::<rkyv::rancor::Error>(counts.as_array())
        .map(|bytes| Some(bytes.into()))
        .map_err(|err| Error::RkyvSerialize(err.to_string()))
}

/// A blob that doesn't decode loads as no counts: the hours are then learned
/// again, which costs less than refusing the whole state.
fn hour_counts_from_blob(blob: Option<Vec<u8>>) -> HourCounts {
    blob.and_then(|bytes| {
        rkyv::from_bytes::<[f32; HOURS_PER_WEEK], rkyv::rancor::Error>(&bytes).ok()
    })
    .map(HourCounts::from_array)
    .unwrap_or_default()
}

/// Make the database at `path` readable and writable only by its owner,
/// creating it if it doesn't exist.
///
/// The state lists every program each user ran and when, so other local users
/// must not read it. A database created by an older version, under the
/// default umask, is world-readable: its permissions are narrowed too. SQLite
/// gives the `-wal` and `-shm` files it creates the database's permissions,
/// but ones left by an older version keep theirs, so they are narrowed as well.
///
/// A file that is already private keeps its mode: preload may not own it, and
/// changing it would then fail. A `-wal` or `-shm` file it cannot inspect is
/// left to SQLite, which reports the error when it opens the file.
fn make_private(path: &Path) -> io::Result<()> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let mut shm = path.as_os_str().to_owned();
    shm.push("-shm");
    for file in [path.as_os_str(), &wal, &shm] {
        if let Ok(meta) = fs::metadata(file)
            && meta.permissions().mode() & 0o077 != 0
        {
            fs::set_permissions(file, Permissions::from_mode(0o600))?;
        }
    }
    Ok(())
}
