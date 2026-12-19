#![no_main]
//! Each exe's Markov edges are saved as one blob in the state database. A
//! blob from a damaged database, or another version, must decode to edges
//! that save back to the same bytes, or to nothing.

use libfuzzer_sys::fuzz_target;
use orchestrator::persistence::{decode_edge_row, encode_edge_row};

fuzz_target!(|row: &[u8]| {
    let Some(edges) = decode_edge_row(row) else {
        return;
    };
    assert_eq!(
        encode_edge_row(edges),
        row,
        "the row does not round trip"
    );
});
