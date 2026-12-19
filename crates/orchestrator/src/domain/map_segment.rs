#![forbid(unsafe_code)]

use super::{MapKey, TouchedBlocks};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MapSegment {
    pub path: PathBuf,
    pub offset: u64,
    pub length: u64,
    pub update_time: u64,
    /// The blocks of the map that its processes were seen to touch, or `None`
    /// if preload hasn't sampled it yet.
    pub touched: Option<TouchedBlocks>,
}

impl MapSegment {
    pub fn new(path: impl Into<PathBuf>, offset: u64, length: u64, update_time: u64) -> Self {
        Self {
            path: path.into(),
            offset,
            length,
            update_time,
            touched: None,
        }
    }

    pub fn key(&self) -> MapKey {
        MapKey::new(self.path.clone(), self.offset, self.length)
    }

    /// The byte ranges `(offset, length)` of the file that an app needs from
    /// this map: the touched blocks if they are known, or else the whole map.
    pub fn needed_ranges(&self) -> Vec<(u64, u64)> {
        match &self.touched {
            Some(touched) => touched
                .ranges(self.length)
                .into_iter()
                .map(|(start, length)| (self.offset.saturating_add(start), length))
                .collect(),
            None => vec![(self.offset, self.length)],
        }
    }

    /// The total length of [`needed_ranges`](Self::needed_ranges).
    pub fn needed_bytes(&self) -> u64 {
        self.needed_ranges().iter().map(|(_, length)| length).sum()
    }
}
