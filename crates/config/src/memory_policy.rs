#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct MemoryPolicy {
    /// Percentage of total memory (clamped to -100..=100).
    pub memtotal: i32,
    /// Percentage of free memory (clamped to -100..=100).
    pub memfree: i32,
    /// Percentage of cached memory (clamped to -100..=100).
    pub memcached: i32,
    /// Percentage of available memory, i.e. `MemAvailable` (clamped to -100..=100).
    pub memavailable: i32,
}

impl Default for MemoryPolicy {
    fn default() -> Self {
        Self {
            memtotal: -10,
            memfree: 0,
            memcached: 0,
            memavailable: 50,
        }
    }
}

impl MemoryPolicy {
    pub fn clamp(self) -> Self {
        Self {
            memtotal: self.memtotal.clamp(-100, 100),
            memfree: self.memfree.clamp(-100, 100),
            memcached: self.memcached.clamp(-100, 100),
            memavailable: self.memavailable.clamp(-100, 100),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn clamp_limits_values(a in -1000i32..1000, b in -1000i32..1000, c in -1000i32..1000, d in -1000i32..1000) {
            // A weight is a percentage: one inside ±100 is kept as given, one
            // outside moves to the nearer bound.
            let nearest = |v: i32| match v { -100..=100 => v, 101.. => 100, _ => -100 };
            let policy = MemoryPolicy { memtotal: a, memfree: b, memcached: c, memavailable: d }.clamp();
            prop_assert_eq!(policy.memtotal, nearest(a));
            prop_assert_eq!(policy.memfree, nearest(b));
            prop_assert_eq!(policy.memcached, nearest(c));
            prop_assert_eq!(policy.memavailable, nearest(d));
        }
    }
}
