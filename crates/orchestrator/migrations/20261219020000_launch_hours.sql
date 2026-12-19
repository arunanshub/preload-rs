-- Launches of each exe and scans in each hour of the local week, as rkyv
-- [f32; 168] arrays. NULL means none were counted.
ALTER TABLE exes ADD COLUMN launches_by_hour BLOB;
ALTER TABLE state ADD COLUMN scans_by_hour BLOB;
