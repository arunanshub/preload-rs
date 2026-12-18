//! What-if Markov training rules, implemented as a wrapper around the REAL
//! DefaultModelUpdater (run with decay = 0 so it only maintains states,
//! timestamps, edges and accounting) followed by our own statistics update.
//! The real MarkovPredictor then reads `time_to_leave` / `transition_prob`
//! exactly as in production, so only the training rule differs.

use orchestrator::domain::MarkovState;
use orchestrator::error::Error;
use orchestrator::observation::{AdmissionPolicy, DefaultModelUpdater, ModelDelta, ModelUpdater, Observation};
use orchestrator::stores::{EdgeKey, Stores};
use config::Config;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy)]
pub enum Rule {
    /// Exponentially-fading mean (thesis eq. 3.10), but only the row of the
    /// state being left is updated (Algorithm 4.4 / markov.rs updates all 4
    /// rows, decaying rows of states that were not involved).
    RowLocalFading { decay: f32 },
    /// Frequentist: per-row transition counts and a running mean dwell time.
    /// p(i->j) = n(i->j) / n(i->*). No forgetting.
    Counting,
}

pub struct FixedUpdater {
    inner: DefaultModelUpdater,
    rule: Rule,
    counts: HashMap<EdgeKey, [[f32; 4]; 4]>,
}

impl FixedUpdater {
    pub fn new(config: &Config, rule: Rule) -> Self {
        let mut c = config.clone();
        c.model.decay = 0.0;
        c.model.half_life = None;
        Self { inner: DefaultModelUpdater::new(&c), rule, counts: HashMap::new() }
    }
}

impl ModelUpdater for FixedUpdater {
    fn apply(
        &mut self,
        stores: &mut Stores,
        observation: &Observation,
        policy: &dyn AdmissionPolicy,
    ) -> Result<ModelDelta, Error> {
        // Snapshot (state, last_change_time, state_last_left) before the update.
        let before: HashMap<EdgeKey, (MarkovState, u64, [u64; 4])> = stores
            .markov
            .iter()
            .map(|(k, e)| (k, (e.state, e.last_change_time, e.state_last_left)))
            .collect();
        let delta = self.inner.apply(stores, observation, policy)?;
        let now = stores.model_time;
        for (key, edge) in stores.markov.iter_mut() {
            let Some(&(old, last_change, last_left)) = before.get(&key) else { continue };
            if edge.state == old {
                continue;
            }
            let (o, n) = (old.index(), edge.state.index());
            let dwell = now.saturating_sub(last_change) as f32;
            match self.rule {
                Rule::RowLocalFading { decay } => {
                    let mix_tt = (-decay * now.saturating_sub(last_left[o]) as f32).exp();
                    edge.time_to_leave[o] = mix_tt * edge.time_to_leave[o] + (1.0 - mix_tt) * dwell;
                    let mix = (-decay * dwell).exp();
                    for j in 0..4 {
                        if j != o {
                            let p = if j == n { 1.0 } else { 0.0 };
                            edge.transition_prob[o][j] = mix * edge.transition_prob[o][j] + (1.0 - mix) * p;
                        }
                    }
                }
                Rule::Counting => {
                    let c = self.counts.entry(key).or_insert([[0.0; 4]; 4]);
                    c[o][o] += 1.0; // total transitions out of o
                    c[o][n] += 1.0;
                    let k = c[o][o];
                    edge.time_to_leave[o] += (dwell - edge.time_to_leave[o]) / k;
                    for j in 0..4 {
                        if j != o {
                            edge.transition_prob[o][j] = c[o][j] / k;
                        }
                    }
                }
            }
        }
        if matches!(self.rule, Rule::Counting) {
            let live: std::collections::HashSet<EdgeKey> = stores.markov.iter().map(|(k, _)| k).collect();
            self.counts.retain(|k, _| live.contains(k));
        }
        Ok(delta)
    }
}
