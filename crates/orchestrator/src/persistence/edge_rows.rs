#![forbid(unsafe_code)]

//! How the `exe_edges` table stores the Markov edges: one row per exe, holding
//! its edges to the exes after it in [`StateSnapshot::exes`].

use crate::domain::MarkovEdge;
use crate::persistence::{MarkovRecord, StateSnapshot};

/// The length of one edge in a row: the other exe's id, then the edge.
const ENTRY_LEN: usize = 4 + MarkovEdge::ENCODED_LEN;

/// A row of edges: for each, the id of the other exe as a 32-bit
/// little-endian integer, then the edge seen from the row's exe
/// ([`MarkovEdge::to_bytes`]).
pub fn encode_edge_row(edges: impl IntoIterator<Item = (u32, MarkovEdge)>) -> Vec<u8> {
    let mut row = Vec::new();
    for (other, edge) in edges {
        row.extend_from_slice(&other.to_le_bytes());
        edge.to_bytes(&mut row);
    }
    row
}

/// The edges [`encode_edge_row`] wrote, or `None` if `row` does not divide
/// into whole edges or one of them names no state.
pub fn decode_edge_row(row: &[u8]) -> Option<Vec<(u32, MarkovEdge)>> {
    if !row.len().is_multiple_of(ENTRY_LEN) {
        return None;
    }
    row.chunks_exact(ENTRY_LEN)
        .map(|entry| {
            let (other, edge) = entry.split_first_chunk::<4>()?;
            Some((u32::from_le_bytes(*other), MarkovEdge::from_bytes(edge)?))
        })
        .collect()
}

/// The edges of a snapshot, grouped into rows by the exe that comes first in
/// [`StateSnapshot::exes`]. Ids are positions in that list.
pub(crate) struct EdgeRows<'a> {
    state: &'a StateSnapshot,
    edges: Vec<&'a MarkovRecord>,
}

impl<'a> EdgeRows<'a> {
    pub(crate) fn new(state: &'a StateSnapshot) -> Self {
        let mut edges: Vec<&MarkovRecord> = state
            .markov_edges
            .iter()
            // An edge from an exe to itself means nothing, and ids are 32 bits.
            .filter(|edge| {
                edge.exe_a != edge.exe_b && u32::try_from(edge.exe_a.max(edge.exe_b)).is_ok()
            })
            .collect();
        edges.sort_unstable_by_key(|edge| edge.exe_a.min(edge.exe_b));
        Self { state, edges }
    }

    /// Each row as the id of its exe and its bytes, one at a time, so that a
    /// save holds one row in memory beside the snapshot.
    pub(crate) fn rows(&self) -> impl Iterator<Item = (u32, Vec<u8>)> + '_ {
        let state = self.state;
        self.edges
            .chunk_by(|x, y| x.exe_a.min(x.exe_b) == y.exe_a.min(y.exe_b))
            .map(move |row| {
                let owner = row[0].exe_a.min(row[0].exe_b);
                let entries = row.iter().map(move |record| {
                    let edge = record.edge(&state.exes, state.model_time);
                    if record.exe_a == owner {
                        (record.exe_b as u32, edge)
                    } else {
                        (record.exe_a as u32, edge.mirrored())
                    }
                });
                (owner as u32, encode_edge_row(entries))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{HourCounts, MarkovState};
    use crate::persistence::ExeRecord;
    use proptest::prelude::*;
    use std::collections::BTreeMap;

    fn record_strategy(exes: usize) -> impl Strategy<Value = MarkovRecord> {
        let time = 0u64..1_000_000;
        let float = -1e6f32..1e6;
        (
            (0..exes, 0..exes),
            prop::array::uniform4(float.clone()),
            prop::array::uniform4(prop::array::uniform4(float)),
            time.clone(),
            prop::option::of(0usize..4),
            prop::option::of(time.clone()),
            prop::option::of(prop::array::uniform4(time)),
        )
            .prop_map(
                |((exe_a, exe_b), time_to_leave, transition_prob, both, state, last, left)| {
                    MarkovRecord {
                        exe_a,
                        exe_b,
                        time_to_leave,
                        transition_prob,
                        both_running_time: both,
                        state: state.and_then(MarkovState::from_index),
                        last_change_time: last,
                        state_last_left: left,
                    }
                },
            )
    }

    fn state_strategy() -> impl Strategy<Value = StateSnapshot> {
        (2usize..8)
            .prop_flat_map(|exes| {
                (
                    prop::collection::vec(any::<bool>(), exes),
                    prop::collection::vec(record_strategy(exes), 0..30),
                    0u64..1_000_000,
                )
            })
            .prop_map(|(running, records, model_time)| StateSnapshot {
                model_time,
                last_accounting_time: 0,
                scans_by_hour: HourCounts::default(),
                exes: running
                    .into_iter()
                    .enumerate()
                    .map(|(i, running)| ExeRecord {
                        path: format!("/usr/bin/app{i}").into(),
                        total_running_time: 0,
                        last_seen_time: None,
                        running,
                        launches_by_hour: HourCounts::default(),
                    })
                    .collect(),
                maps: Vec::new(),
                exe_maps: Vec::new(),
                // A pair has one edge, whichever end the record names first.
                markov_edges: {
                    let mut seen = std::collections::BTreeSet::new();
                    records
                        .into_iter()
                        .filter(|r| seen.insert((r.exe_a.min(r.exe_b), r.exe_a.max(r.exe_b))))
                        .collect()
                },
            })
    }

    proptest! {
        // A save stores each edge once, in the row of the exe that comes
        // first, seen from that exe. Loading must give back every edge, each
        // facing the right way, or a restart swaps which app of a pair
        // preload expects to start.
        #[test]
        fn edges_read_back_from_their_rows_as_saved(state in state_strategy()) {
            let mut expected = BTreeMap::new();
            for record in &state.markov_edges {
                if record.exe_a == record.exe_b {
                    continue;
                }
                let edge = record.edge(&state.exes, state.model_time);
                if record.exe_a < record.exe_b {
                    expected.insert((record.exe_a, record.exe_b), edge);
                } else {
                    // Seen from the other end, "only A runs" (1) and "only B
                    // runs" (2) swap. Spelled out rather than with
                    // `MarkovEdge::mirrored`, which the save under test uses.
                    let at = [0, 2, 1, 3];
                    let seen_from_b = MarkovEdge {
                        state: MarkovState::from_index(at[edge.state.index()]).unwrap(),
                        last_change_time: edge.last_change_time,
                        state_last_left: at.map(|s| edge.state_last_left[s]),
                        time_to_leave: at.map(|s| edge.time_to_leave[s]),
                        transition_prob: at.map(|from| at.map(|to| edge.transition_prob[from][to])),
                        both_running_time: edge.both_running_time,
                    };
                    expected.insert((record.exe_b, record.exe_a), seen_from_b);
                }
            }

            let mut loaded = BTreeMap::new();
            let mut owners = std::collections::BTreeSet::new();
            for (owner, row) in EdgeRows::new(&state).rows() {
                // The table keys rows by exe.
                prop_assert!(owners.insert(owner), "two rows for exe {owner}");
                let edges = decode_edge_row(&row).expect("a row preload wrote decodes");
                for (other, edge) in edges {
                    prop_assert!(owner < other, "edge {owner}-{other} in the later exe's row");
                    let previous = loaded.insert((owner as usize, other as usize), edge);
                    prop_assert!(previous.is_none(), "edge {owner}-{other} stored twice");
                }
            }

            prop_assert_eq!(loaded, expected);
        }
    }
}
