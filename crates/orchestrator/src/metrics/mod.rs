#![forbid(unsafe_code)]

//! Measurements of how well prefetching works.

mod hit_rate;
mod residency;

pub use hit_rate::{HitRateTotals, HitRateTracker, LaunchHit};
pub use residency::{CachestatProbe, NoopResidencyProbe, ResidencyProbe};
