#![forbid(unsafe_code)]

use std::fmt;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarkovState {
    Neither = 0,
    AOnly = 1,
    BOnly = 2,
    Both = 3,
}

impl MarkovState {
    pub fn from_running(a: bool, b: bool) -> Self {
        match (a, b) {
            (false, false) => MarkovState::Neither,
            (true, false) => MarkovState::AOnly,
            (false, true) => MarkovState::BOnly,
            (true, true) => MarkovState::Both,
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }

    /// The state with this [`index`](Self::index), if there is one.
    pub fn from_index(index: usize) -> Option<Self> {
        [Self::Neither, Self::AOnly, Self::BOnly, Self::Both]
            .get(index)
            .copied()
    }

    /// The same state seen from the other end of the edge: "only A runs"
    /// becomes "only B runs".
    fn mirrored(self) -> Self {
        match self {
            Self::AOnly => Self::BOnly,
            Self::BOnly => Self::AOnly,
            other => other,
        }
    }
}

impl fmt::Debug for MarkovState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            MarkovState::Neither => "Neither",
            MarkovState::AOnly => "AOnly",
            MarkovState::BOnly => "BOnly",
            MarkovState::Both => "Both",
        };
        f.write_str(name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarkovEdge {
    pub state: MarkovState,
    pub last_change_time: u64,
    pub state_last_left: [u64; 4],
    pub time_to_leave: [f32; 4],
    pub transition_prob: [[f32; 4]; 4],
    pub both_running_time: u64,
}

impl MarkovEdge {
    pub fn new(state: MarkovState, now: u64) -> Self {
        Self {
            state,
            last_change_time: now,
            state_last_left: [now; 4],
            time_to_leave: [0.0; 4],
            transition_prob: [[0.0; 4]; 4],
            both_running_time: 0,
        }
    }

    /// The same edge with A and B swapped. An edge's statistics are indexed by
    /// state, so swapping its ends swaps the "only A" and "only B" entries.
    pub fn mirrored(&self) -> Self {
        let at = |state: usize| {
            MarkovState::from_index(state)
                .expect("a state index")
                .mirrored()
                .index()
        };
        Self {
            state: self.state.mirrored(),
            last_change_time: self.last_change_time,
            state_last_left: std::array::from_fn(|s| self.state_last_left[at(s)]),
            time_to_leave: std::array::from_fn(|s| self.time_to_leave[at(s)]),
            transition_prob: std::array::from_fn(|from| {
                std::array::from_fn(|to| self.transition_prob[at(from)][at(to)])
            }),
            both_running_time: self.both_running_time,
        }
    }

    /// The length of [`to_bytes`](Self::to_bytes).
    pub const ENCODED_LEN: usize = 1 + 8 + 4 * 8 + 4 * 4 + 16 * 4 + 8;

    /// Append the edge to `out` in a fixed layout of little-endian fields:
    /// state, last change time, the time each state was last left, time to
    /// leave each state, transition probabilities by row, both-running time.
    pub fn to_bytes(&self, out: &mut Vec<u8>) {
        out.push(self.state as u8);
        out.extend_from_slice(&self.last_change_time.to_le_bytes());
        for time in self.state_last_left {
            out.extend_from_slice(&time.to_le_bytes());
        }
        for time in self.time_to_leave {
            out.extend_from_slice(&time.to_le_bytes());
        }
        for p in self.transition_prob.iter().flatten() {
            out.extend_from_slice(&p.to_le_bytes());
        }
        out.extend_from_slice(&self.both_running_time.to_le_bytes());
    }

    /// The edge [`to_bytes`](Self::to_bytes) wrote, or `None` if `bytes` has
    /// another length or names no state.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != Self::ENCODED_LEN {
            return None;
        }
        let mut reader = LeReader(bytes);
        let state = MarkovState::from_index(usize::from(reader.take::<1>()?[0]))?;
        let last_change_time = reader.u64()?;
        let mut state_last_left = [0; 4];
        for time in &mut state_last_left {
            *time = reader.u64()?;
        }
        let mut time_to_leave = [0.0; 4];
        for time in &mut time_to_leave {
            *time = reader.f32()?;
        }
        let mut transition_prob = [[0.0; 4]; 4];
        for p in transition_prob.iter_mut().flatten() {
            *p = reader.f32()?;
        }
        let both_running_time = reader.u64()?;
        Some(Self {
            state,
            last_change_time,
            state_last_left,
            time_to_leave,
            transition_prob,
            both_running_time,
        })
    }

    /// Update the edge state and statistics when a transition occurs.
    pub fn update_state(&mut self, new_state: MarkovState, now: u64, decay: f32) {
        if new_state == self.state {
            return;
        }

        let old_state = self.state;
        let old_ix = old_state.index();
        let new_ix = new_state.index();

        let dt_since_left = now.saturating_sub(self.state_last_left[old_ix]);
        let dt_since_change = now.saturating_sub(self.last_change_time);

        let mix_tt = (-decay * dt_since_left as f32).exp();
        let mix_tp = (-decay * dt_since_change as f32).exp();

        let dwell = dt_since_change as f32;
        self.time_to_leave[old_ix] = mix_tt * self.time_to_leave[old_ix] + (1.0 - mix_tt) * dwell;

        for i in 0..4 {
            for j in 0..4 {
                if i == j {
                    continue;
                }
                let p = if i == old_ix && j == new_ix { 1.0 } else { 0.0 };
                self.transition_prob[i][j] =
                    mix_tp * self.transition_prob[i][j] + (1.0 - mix_tp) * p;
            }
        }

        self.state_last_left[old_ix] = now;
        self.last_change_time = now;
        self.state = new_state;
    }
}

/// Reads little-endian values from the front of a byte slice.
struct LeReader<'a>(&'a [u8]);

impl LeReader<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (head, rest) = self.0.split_first_chunk::<N>()?;
        self.0 = rest;
        Some(*head)
    }

    fn u64(&mut self) -> Option<u64> {
        self.take().map(u64::from_le_bytes)
    }

    fn f32(&mut self) -> Option<f32> {
        self.take().map(f32::from_le_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEITHER: usize = MarkovState::Neither as usize;
    const A_ONLY: usize = MarkovState::AOnly as usize;
    const BOTH: usize = MarkovState::Both as usize;

    /// A 10 s half-life makes every weight in the update a power of one half,
    /// so the expected statistics below can be worked out by hand.
    const HALF_LIFE_10S: f32 = std::f32::consts::LN_2 / 10.0;

    fn assert_close(actual: f32, expected: f32, what: &str) {
        assert!(
            (actual - expected).abs() < 1e-5,
            "{what}: expected {expected}, got {actual}"
        );
    }

    /// The predictor reads these statistics to decide what to prefetch. If a
    /// transition is credited to the wrong pair of states, or with the wrong
    /// weight, preload loads the wrong apps.
    #[test]
    fn transitions_blend_into_dwell_time_and_transition_probability() {
        let mut edge = MarkovEdge::new(MarkovState::Neither, 0);

        // A starts 10 s (one half-life) after the edge was created.
        edge.update_state(MarkovState::AOnly, 10, HALF_LIFE_10S);
        assert_close(
            edge.time_to_leave[NEITHER],
            5.0,
            "Neither dwell, half of 10 s",
        );
        assert_close(
            edge.transition_prob[NEITHER][A_ONLY],
            0.5,
            "P(Neither -> AOnly)",
        );

        // B starts 10 s later. AOnly was entered at 10 but last left at 0 (never),
        // so its dwell weight spans two half-lives: (1 - 1/4) * 10 s.
        edge.update_state(MarkovState::Both, 20, HALF_LIFE_10S);
        assert_close(edge.time_to_leave[A_ONLY], 7.5, "AOnly dwell");
        assert_close(edge.transition_prob[A_ONLY][BOTH], 0.5, "P(AOnly -> Both)");
        assert_close(
            edge.transition_prob[NEITHER][A_ONLY],
            0.25,
            "the earlier transition decays by one half-life",
        );

        for (i, row) in edge.transition_prob.iter().enumerate() {
            for (j, &p) in row.iter().enumerate() {
                if (i, j) != (NEITHER, A_ONLY) && (i, j) != (A_ONLY, BOTH) {
                    assert_eq!(p, 0.0, "P({i} -> {j}) never happened");
                }
            }
        }
        assert_eq!(edge.state, MarkovState::Both);
        assert_eq!(edge.last_change_time, 20);
        assert_eq!(edge.state_last_left[A_ONLY], 20);
        assert_eq!(edge.state_last_left[NEITHER], 10);
    }
}
