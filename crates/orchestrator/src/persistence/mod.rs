#![forbid(unsafe_code)]

mod edge_rows;
mod repo;
mod snapshot;

pub use edge_rows::{decode_edge_row, encode_edge_row};
pub use repo::{NoopRepository, SqliteRepository, StateRepository};
pub use snapshot::{
    ExeMapRecord, ExeRecord, MapRecord, MarkovRecord, SNAPSHOT_SCHEMA_VERSION, SnapshotMeta,
    StateSnapshot, StoresSnapshot,
};
