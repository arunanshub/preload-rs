#![forbid(unsafe_code)]

//! Record what the scanner sees to a trace file, and replay it offline
//! through the model to compare predictors and settings on real usage.

mod cache;
mod format;
mod scanner;

pub use cache::SimulatedCache;
pub use format::{TraceReader, TraceWriter};
pub use scanner::{RecordingScanner, ReplayScanner, open_trace};

use crate::clock::SystemClock;
use crate::engine::{PreloadEngine, Services};
use crate::error::Error;
use crate::metrics::HitRateTotals;
use crate::observation::{DefaultAdmissionPolicy, DefaultModelUpdater};
use crate::persistence::NoopRepository;
use crate::prediction::MarkovPredictor;
use crate::prefetch::GreedyPrefetchPlanner;
use config::Config;
use std::io::BufRead;

/// The outcome of a replay.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayReport {
    /// Scans played back.
    pub scans: u64,
    /// Launches scored against the [`SimulatedCache`].
    pub hit_rate: HitRateTotals,
}

/// Replay a trace through the model with `config`, starting from an empty
/// model, and score each launch by how much of it the prediction just before
/// it covered (see [`SimulatedCache`]).
///
/// Scanning, prediction and hit-rate measurement run even if `config` turns
/// them off, since a replay without them would measure nothing.
pub async fn replay<R: BufRead + Send + Sync + 'static>(
    mut config: Config,
    trace: R,
) -> Result<ReplayReport, Error> {
    config.system.doscan = true;
    config.system.dopredict = true;
    config.system.measure_hit_rate = true;

    let cache = SimulatedCache::default();
    let services = Services {
        scanner: Box::new(ReplayScanner::new(trace)),
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(MarkovPredictor::new(&config)),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: Box::new(cache.clone()),
        repo: Box::new(NoopRepository),
        clock: Box::new(SystemClock),
        residency: Box::new(cache),
    };
    let mut engine = PreloadEngine::new(config, services).await?;

    let mut scans = 0;
    loop {
        match engine.tick().await {
            Ok(_) => scans += 1,
            Err(Error::TraceEnded) => break,
            Err(err) => return Err(err),
        }
    }
    Ok(ReplayReport {
        scans,
        hit_rate: engine.hit_rate(),
    })
}
