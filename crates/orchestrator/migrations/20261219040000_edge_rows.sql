-- Each exe's edges in one row, instead of one row per edge holding the paths
-- of both exes. `exes.id` numbers the exes on each save; `exe_edges.edges`
-- holds, for each edge of the exe, the id of the other exe as a 32-bit
-- little-endian integer followed by the edge's fields (MarkovEdge::to_bytes).
-- The `markovs` table stays only so that an older database still loads; a
-- save empties it.
ALTER TABLE exes ADD COLUMN id INTEGER;
CREATE TABLE IF NOT EXISTS exe_edges (
    exe_id INTEGER NOT NULL PRIMARY KEY,
    edges BLOB NOT NULL
);
