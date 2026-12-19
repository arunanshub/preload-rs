-- What a restart needs to carry on exactly where preload stopped: which apps
-- were running, and each edge's current state and clocks. NULL in an edge
-- column means the row was saved before preload kept it.
ALTER TABLE exes ADD COLUMN running INTEGER NOT NULL DEFAULT 0;
ALTER TABLE markovs ADD COLUMN state INTEGER;
ALTER TABLE markovs ADD COLUMN last_change_time INTEGER;
ALTER TABLE markovs ADD COLUMN state_last_left BLOB;
