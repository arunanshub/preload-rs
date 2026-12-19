#![no_main]
//! The touched blocks of each map are saved as a blob in the state database.
//! A blob from a damaged database, or another version, must decode to
//! blocks inside the map or to nothing, so that preload never reads past the
//! end of a map.

use libfuzzer_sys::fuzz_target;
use orchestrator::domain::TouchedBlocks;

fuzz_target!(|input: (u64, &[u8])| {
    let (map_length, bytes) = input;
    let Some(touched) = TouchedBlocks::from_bytes(bytes, map_length) else {
        return;
    };
    let mut end = 0;
    for (offset, length) in touched.ranges(map_length) {
        assert!(length > 0, "an empty range");
        assert!(offset >= end, "ranges overlap or are out of order");
        end = offset.checked_add(length).expect("a range past u64::MAX");
        assert!(end <= map_length, "a range ends past the map");
    }
    assert_eq!(
        TouchedBlocks::from_bytes(&touched.to_bytes(), map_length),
        Some(touched),
        "the blob does not round trip"
    );
});
