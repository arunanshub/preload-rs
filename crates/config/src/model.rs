#![forbid(unsafe_code)]

use crate::memory_policy::MemoryPolicy;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use std::time::Duration;

#[serde_as]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Model {
    /// Cycle length in seconds.
    #[serde_as(as = "serde_with::DurationSeconds")]
    pub cycle: Duration,

    /// Whether to use correlation in prediction.
    pub use_correlation: bool,

    /// Whether to expect apps at the hours of the week they usually start.
    pub use_time_of_day: bool,

    /// Minimum total map size (bytes) to track an exe.
    pub minsize: u64,

    /// Active-set window for lazy Markov edges.
    #[serde_as(as = "serde_with::DurationSeconds")]
    pub active_window: Duration,

    /// Half-life for exponentially-fading means.
    #[serde_as(as = "Option<serde_with::DurationSeconds>")]
    pub half_life: Option<Duration>,

    /// Decay factor (1/sec) for exponentially-fading means. Ignored if half_life is set.
    pub decay: f32,

    pub memory: MemoryPolicy,
}

/// Default decay: a one-week half-life, as in the preload thesis
/// (`model.halflife = 168` hours). Long enough that daily and weekly habits
/// survive between uses.
const DEFAULT_DECAY: f32 = std::f32::consts::LN_2 / (168.0 * 3600.0);

/// Default active-set window. Markov edges between exes not seen for this long
/// are dropped together with what they learned, so it must comfortably exceed
/// the gap between uses of a regularly used app.
const DEFAULT_ACTIVE_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);

impl Default for Model {
    fn default() -> Self {
        Self {
            cycle: Duration::from_secs(20),
            use_correlation: true,
            use_time_of_day: true,
            minsize: 2_000_000,
            active_window: DEFAULT_ACTIVE_WINDOW,
            half_life: None,
            decay: DEFAULT_DECAY,
            memory: MemoryPolicy::default(),
        }
    }
}

impl Model {
    pub fn decay_factor(&self) -> f32 {
        if let Some(half_life) = self.half_life {
            let secs = half_life.as_secs_f32();
            if secs > 0.0 {
                return (2.0_f32.ln()) / secs;
            }
            return 0.0;
        }
        self.decay.max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_decay_is_a_one_week_half_life() {
        let half_life_secs = std::f32::consts::LN_2 / Model::default().decay_factor();
        let week_secs = 7.0 * 24.0 * 3600.0;
        assert!((half_life_secs - week_secs).abs() / week_secs < 1e-4);
    }

    /// `half_life` is the readable way to set the decay, so it wins over
    /// `decay`. A zero half-life turns decay off instead of dividing by zero.
    #[test]
    fn half_life_overrides_decay() {
        let model = |half_life| Model {
            half_life,
            decay: 0.5,
            ..Model::default()
        };
        let ten_seconds = model(Some(Duration::from_secs(10))).decay_factor();
        assert!((ten_seconds - std::f32::consts::LN_2 / 10.0).abs() < 1e-7);
        assert_eq!(model(Some(Duration::ZERO)).decay_factor(), 0.0);
        assert_eq!(model(None).decay_factor(), 0.5);
    }
}
