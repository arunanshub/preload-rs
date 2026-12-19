#![forbid(unsafe_code)]

/// Size of the blocks in which preload records which parts of a map its
/// processes touched.
///
/// When a process faults on a file page, the kernel also maps the cached pages
/// around it ("fault-around", 64 KiB by default), so a finer grain would
/// record the kernel's choice, not the app's.
pub const TOUCH_BLOCK: u64 = 64 * 1024;

/// The most blocks a map may have for preload to keep its touched blocks:
/// those of a 64 GiB map, in a bitmap of 128 KiB.
///
/// The scanner reads at most `PAGES_PER_SCAN` pagemap entries in a scan, so
/// it never samples a longer map, even with 64 KiB pages. A trace that claims
/// one did is not one preload recorded.
pub const MAX_TOUCHED_BLOCKS: u64 = 1 << 20;

/// The blocks of a map that its processes have touched, counted from the
/// start of the map: block `i` covers the map's bytes
/// `[i * TOUCH_BLOCK, (i + 1) * TOUCH_BLOCK)`.
///
/// Equal sets compare equal however they were built: no trailing word is 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TouchedBlocks {
    words: Vec<u64>,
}

impl TouchedBlocks {
    /// Mark `block` as touched.
    pub fn insert(&mut self, block: u64) {
        let word = (block / 64) as usize;
        if word >= self.words.len() {
            self.words.resize(word + 1, 0);
        }
        self.words[word] |= 1 << (block % 64);
    }

    pub fn contains(&self, block: u64) -> bool {
        let word = (block / 64) as usize;
        self.words
            .get(word)
            .is_some_and(|bits| bits & (1 << (block % 64)) != 0)
    }

    /// Add every block of `other`.
    pub fn union_with(&mut self, other: &TouchedBlocks) {
        if other.words.len() > self.words.len() {
            self.words.resize(other.words.len(), 0);
        }
        for (word, bits) in self.words.iter_mut().zip(&other.words) {
            *word |= bits;
        }
    }

    /// Runs of consecutive touched blocks, as `(first block, count)`, in
    /// order.
    pub fn runs(&self) -> Vec<(u64, u64)> {
        let mut runs: Vec<(u64, u64)> = Vec::new();
        // A loop over every block, not one that clears bits until none is
        // left: a mistake in clearing could then loop, and push, forever.
        let blocks = self.words.len() as u64 * 64;
        for block in (0..blocks).filter(|&block| self.contains(block)) {
            match runs.last_mut() {
                Some((first, count)) if *first + *count == block => *count += 1,
                _ => runs.push((block, 1)),
            }
        }
        runs
    }

    /// The byte ranges `(offset, length)` the touched blocks cover in a map of
    /// `map_length` bytes, counted from the start of the map. Adjacent blocks
    /// form one range, and no range goes past the end of the map.
    pub fn ranges(&self, map_length: u64) -> Vec<(u64, u64)> {
        self.runs()
            .into_iter()
            .filter_map(|(first, count)| {
                let start = first.saturating_mul(TOUCH_BLOCK);
                let end = first
                    .saturating_add(count)
                    .saturating_mul(TOUCH_BLOCK)
                    .min(map_length);
                (start < end).then(|| (start, end - start))
            })
            .collect()
    }

    /// Blocks from runs of `(first block, count)`. Returns `None` if a run
    /// reaches past a map of `map_length` bytes, or the map has more than
    /// [`MAX_TOUCHED_BLOCKS`], so that a corrupt or hostile input cannot make
    /// preload allocate more than a sampled map's bitmap.
    pub fn from_runs(runs: &[(u64, u64)], map_length: u64) -> Option<Self> {
        let blocks = map_length.div_ceil(TOUCH_BLOCK);
        if blocks > MAX_TOUCHED_BLOCKS {
            return None;
        }
        let mut touched = Self::default();
        for &(first, count) in runs {
            if first.checked_add(count)? > blocks {
                return None;
            }
            for block in first..first + count {
                touched.insert(block);
            }
        }
        Some(touched)
    }

    /// The bitmap as little-endian 64-bit words, for storage.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect()
    }

    /// The inverse of [`to_bytes`](Self::to_bytes). Returns `None` if `bytes`
    /// is not whole words or holds more blocks than a map of `map_length`
    /// bytes has.
    pub fn from_bytes(bytes: &[u8], map_length: u64) -> Option<Self> {
        let blocks = map_length.div_ceil(TOUCH_BLOCK);
        if !bytes.len().is_multiple_of(8) || bytes.len() as u64 / 8 > blocks.div_ceil(64) {
            return None;
        }
        let mut words: Vec<u64> = bytes
            .chunks_exact(8)
            .map(|word| u64::from_le_bytes(word.try_into().expect("chunks of 8 bytes")))
            .collect();
        let len = words
            .iter()
            .rposition(|&word| word != 0)
            .map_or(0, |last| last + 1);
        words.truncate(len);
        let touched = Self { words };
        // Bits past the last block of the map would be bytes the map lacks.
        match touched.runs().last() {
            Some((first, count)) if first + count > blocks => None,
            _ => Some(touched),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::collection::btree_set;
    use proptest::prelude::*;
    use std::collections::BTreeSet;

    fn from_set(blocks: &BTreeSet<u64>) -> TouchedBlocks {
        let mut touched = TouchedBlocks::default();
        for &block in blocks {
            touched.insert(block);
        }
        touched
    }

    // A block that ends past the map would make preload read bytes the app
    // never mapped, and count them against the memory budget.
    #[test]
    fn the_last_range_ends_at_the_end_of_the_map() {
        let touched = from_set(&BTreeSet::from([0, 1, 3]));

        let ranges = touched.ranges(3 * TOUCH_BLOCK + 100);

        assert_eq!(
            ranges,
            vec![(0, 2 * TOUCH_BLOCK), (3 * TOUCH_BLOCK, 100)],
            "adjacent blocks should merge and the last range should stop at the map's end"
        );

        let past_the_end = from_set(&BTreeSet::from([0, 4]));
        assert_eq!(
            past_the_end.ranges(4 * TOUCH_BLOCK),
            vec![(0, TOUCH_BLOCK)],
            "a block that starts where the map ends adds no range"
        );
    }

    // The state database and traces are read back into bitmaps. A run or a
    // blob longer than its map must not let them allocate without bound.
    #[test]
    fn blocks_past_the_end_of_the_map_are_rejected() {
        let map_length = 10 * TOUCH_BLOCK;
        assert_eq!(TouchedBlocks::from_runs(&[(9, 2)], map_length), None);
        assert_eq!(TouchedBlocks::from_runs(&[(u64::MAX, 2)], map_length), None);
        assert!(TouchedBlocks::from_runs(&[(9, 1)], map_length).is_some());

        // The map's length comes from the same input, so it is bounded too.
        let longest = MAX_TOUCHED_BLOCKS * TOUCH_BLOCK;
        assert!(
            TouchedBlocks::from_runs(&[(MAX_TOUCHED_BLOCKS - 1, 1)], longest).is_some(),
            "the longest map preload samples keeps its blocks"
        );
        assert_eq!(
            TouchedBlocks::from_runs(&[(0, 1)], longest + 1),
            None,
            "a longer map would need a bitmap preload never records"
        );

        let mut eleven = TouchedBlocks::default();
        eleven.insert(10);
        assert_eq!(
            TouchedBlocks::from_bytes(&eleven.to_bytes(), map_length),
            None
        );
        assert_eq!(TouchedBlocks::from_bytes(&[0; 16], map_length), None);
        assert_eq!(TouchedBlocks::from_bytes(&[0; 7], map_length), None);
    }

    proptest! {
        // Samples taken minutes apart must add up: a block touched once
        // stays known, and nothing else is added.
        #[test]
        fn union_is_set_union(
            a in btree_set(0u64..500, 0..50),
            b in btree_set(0u64..500, 0..50),
        ) {
            let mut touched = from_set(&a);
            touched.union_with(&from_set(&b));

            let expected: BTreeSet<u64> = a.union(&b).copied().collect();
            prop_assert_eq!(&touched, &from_set(&expected));
            for block in 0..520 {
                prop_assert_eq!(touched.contains(block), expected.contains(&block), "block {}", block);
            }
        }

        // The prefetcher reads exactly these ranges and the planner counts
        // their bytes, so they must cover the touched blocks and nothing else.
        #[test]
        fn ranges_cover_exactly_the_touched_blocks(blocks in btree_set(0u64..300, 0..60)) {
            let map_length = 300 * TOUCH_BLOCK;
            let ranges = from_set(&blocks).ranges(map_length);

            let mut covered = BTreeSet::new();
            let mut last_end = None;
            for &(offset, length) in &ranges {
                prop_assert!(length > 0);
                prop_assert_eq!(offset % TOUCH_BLOCK, 0);
                prop_assert!(last_end.is_none_or(|end| offset > end), "ranges overlap or touch: {:?}", ranges);
                last_end = Some(offset + length);
                covered.extend(offset / TOUCH_BLOCK..(offset + length).div_ceil(TOUCH_BLOCK));
            }
            prop_assert_eq!(covered, blocks);
        }

        #[test]
        fn bytes_and_runs_round_trip(blocks in btree_set(0u64..1000, 0..80)) {
            let map_length = 1000 * TOUCH_BLOCK;
            let touched = from_set(&blocks);

            prop_assert_eq!(TouchedBlocks::from_bytes(&touched.to_bytes(), map_length), Some(touched.clone()));
            prop_assert_eq!(TouchedBlocks::from_runs(&touched.runs(), map_length), Some(touched));
        }
    }
}
