#![forbid(unsafe_code)]

mod cli;
mod signals;

use anyhow::Context;
use clap::Parser;
use cli::Cli;
use config::Config;
use orchestrator::{
    ControlEvent, PreloadEngine, ReloadBundle, Services,
    clock::SystemClock,
    observation::{DefaultAdmissionPolicy, DefaultModelUpdater, ProcfsScanner},
    persistence::{NoopRepository, SqliteRepository},
    prediction::MarkovPredictor,
    prefetch::{GreedyPrefetchPlanner, NoopPrefetcher, Pacing, PosixFadvisePrefetcher, Prefetcher},
    replay::{RecordingScanner, open_trace},
};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    init_tracing(cli.verbose);
    let config = load_config_from_cli(&cli)?;

    if let Some(path) = &cli.replay {
        let file = std::fs::File::open(path)
            .with_context(|| format!("cannot open the trace {}", path.display()))?;
        let trace = std::io::BufReader::new(file);
        let report = orchestrator::replay::replay(config, trace).await?;
        let hit_rate = report.hit_rate;
        info!(
            scans = report.scans,
            launches = hit_rate.launches,
            mapped_bytes = hit_rate.mapped_bytes,
            resident_bytes = hit_rate.resident_bytes,
            "replay finished"
        );
        return Ok(());
    }

    let repo = if cli.no_persist {
        Box::new(NoopRepository) as Box<dyn orchestrator::persistence::StateRepository>
    } else if let Some(path) = &config.persistence.state_path {
        let repo = SqliteRepository::new(path.clone()).await?;
        Box::new(repo) as Box<dyn orchestrator::persistence::StateRepository>
    } else {
        warn!("no persistence path provided; using in-memory state only");
        Box::new(NoopRepository) as Box<dyn orchestrator::persistence::StateRepository>
    };

    let reload_bundle = build_reload_bundle(config.clone(), cli.no_prefetch);

    let scanner = ProcfsScanner::new()
        .sample_touched(config.system.touched_scan_cycles)
        .interpreters(config.system.interpreters.clone());
    let services = Services {
        scanner: match &cli.record {
            Some(path) => {
                let trace = open_trace(path)
                    .with_context(|| format!("cannot record to {}", path.display()))?;
                Box::new(RecordingScanner::new(scanner, trace))
            }
            None => Box::new(scanner),
        },
        admission: reload_bundle.admission,
        updater: reload_bundle.updater,
        predictor: reload_bundle.predictor,
        planner: reload_bundle.planner,
        prefetcher: reload_bundle.prefetcher,
        repo,
        clock: Box::new(SystemClock),
        residency: Box::new(orchestrator::CachestatProbe),
    };

    let mut engine = PreloadEngine::load(config, services).await?;

    if cli.once {
        let report = engine.tick().await?;
        info!(?report, "tick completed");
        return Ok(());
    }

    let cancel = CancellationToken::new();
    signals::install_shutdown(cancel.clone());

    let (control_tx, control_rx) = mpsc::unbounded_channel();
    install_signal_handlers(cli.clone(), control_tx);

    engine.run_until(cancel, control_rx).await?;
    Ok(())
}

fn init_tracing(verbosity: u8) {
    let default_level = match verbosity {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };

    let env_filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));

    tracing_subscriber::fmt().with_env_filter(env_filter).init();
}

/// Load configuration files and apply CLI overrides.
fn load_config_from_cli(cli: &Cli) -> anyhow::Result<Config> {
    let config_paths = cli.resolve_config_paths()?;
    let mut config = if config_paths.is_empty() {
        warn!("no config files found; falling back to defaults");
        Config::default()
    } else {
        Config::load_multiple(config_paths)?
    };

    if let Some(path) = cli.state.clone().or(config.persistence.state_path.clone()) {
        config.persistence.state_path = Some(path);
    }

    Ok(config)
}

/// Construct runtime services for a new configuration snapshot.
fn build_reload_bundle(config: Config, no_prefetch: bool) -> ReloadBundle {
    ReloadBundle {
        admission: Box::new(DefaultAdmissionPolicy::new(&config)),
        updater: Box::new(DefaultModelUpdater::new(&config)),
        predictor: Box::new(MarkovPredictor::new(&config)),
        planner: Box::new(GreedyPrefetchPlanner::new(&config)),
        prefetcher: build_prefetcher(&config, no_prefetch),
        config,
    }
}

/// Select the prefetcher implementation based on configuration and CLI flags.
fn build_prefetcher(config: &Config, no_prefetch: bool) -> Box<dyn Prefetcher> {
    if no_prefetch {
        Box::new(NoopPrefetcher)
    } else {
        let concurrency = match config.system.prefetch_concurrency {
            Some(0) => return Box::new(NoopPrefetcher),
            Some(value) => value,
            None => std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1),
        };

        let prefetcher = PosixFadvisePrefetcher::new(concurrency);
        match config.system.prefetch_rate_bytes() {
            0 => Box::new(prefetcher),
            rate => Box::new(prefetcher.paced(Pacing {
                rate,
                window: config.model.cycle,
                clock: Arc::new(SystemClock),
            })),
        }
    }
}

/// Install signal handlers for runtime control (reload, dump, save).
fn install_signal_handlers(cli: Cli, control_tx: mpsc::UnboundedSender<ControlEvent>) {
    #[cfg(unix)]
    {
        let reload_tx = control_tx.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut hup = match signal(SignalKind::hangup()) {
                Ok(stream) => stream,
                Err(err) => {
                    warn!(?err, "failed to install SIGHUP handler");
                    return;
                }
            };
            while hup.recv().await.is_some() {
                match load_config_from_cli(&cli) {
                    Ok(config) => {
                        let bundle = build_reload_bundle(config, cli.no_prefetch);
                        if reload_tx
                            .send(ControlEvent::Reload(Box::new(bundle)))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(err) => {
                        warn!(?err, "failed to reload config");
                    }
                }
            }
        });

        let usr_tx = control_tx.clone();
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut usr1 = match signal(SignalKind::user_defined1()) {
                Ok(stream) => stream,
                Err(err) => {
                    warn!(?err, "failed to install SIGUSR1 handler");
                    return;
                }
            };
            while usr1.recv().await.is_some() {
                if usr_tx.send(ControlEvent::DumpStatus).is_err() {
                    break;
                }
            }
        });

        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut usr2 = match signal(SignalKind::user_defined2()) {
                Ok(stream) => stream,
                Err(err) => {
                    warn!(?err, "failed to install SIGUSR2 handler");
                    return;
                }
            };
            while usr2.recv().await.is_some() {
                if control_tx.send(ControlEvent::SaveNow).is_err() {
                    break;
                }
            }
        });
    }

    #[cfg(not(unix))]
    {
        let _ = (cli, control_tx);
    }
}
