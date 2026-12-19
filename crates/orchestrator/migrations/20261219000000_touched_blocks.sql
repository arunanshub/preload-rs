-- The 64 KiB blocks of each map that apps were seen to touch, as
-- little-endian 64-bit words. NULL until preload has sampled the map.
ALTER TABLE maps ADD COLUMN touched BLOB;
