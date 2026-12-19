#![forbid(unsafe_code)]

use tokio_util::sync::CancellationToken;
use tracing::warn;

/// Cancel `cancel` on SIGINT (Ctrl-C) or SIGTERM, so that both stop the
/// daemon through its shutdown path, which saves the state. systemd, `kill`
/// and a system shutdown send SIGTERM.
pub fn install_shutdown(cancel: CancellationToken) {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match signal(SignalKind::terminate()) {
                Ok(mut term) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = term.recv() => {}
                    }
                    cancel.cancel();
                    return;
                }
                Err(err) => warn!(?err, "failed to install SIGTERM handler"),
            }
        }
        if tokio::signal::ctrl_c().await.is_ok() {
            cancel.cancel();
        }
    });
}
