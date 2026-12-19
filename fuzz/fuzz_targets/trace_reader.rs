#![no_main]
//! A trace is a file that a user records, or is handed, and replays. Any
//! bytes must read as observations or as an error: never a panic, a hang or
//! an allocation the file's size doesn't justify.
//!
//! Each observation that reads must also be one the writer can record and
//! read back unchanged. Otherwise a replay sees events that no scan could
//! have produced.

use libfuzzer_sys::fuzz_target;
use orchestrator::replay::{TraceReader, TraceWriter};

fuzz_target!(|data: &[u8]| {
    let mut reader = TraceReader::new(data);
    // Each call reads at least one line, so the loop ends.
    while let Ok(Some(observation)) = reader.next_observation() {
        let mut written = Vec::new();
        TraceWriter::new(&mut written)
            .unwrap()
            .write(&observation)
            .expect("an observation that reads can be written");
        let again = TraceReader::new(written.as_slice())
            .next_observation()
            .expect("a written observation reads back");
        assert_eq!(
            again,
            Some(observation),
            "the observation changed in a round trip"
        );
    }
});
