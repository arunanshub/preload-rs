#![forbid(unsafe_code)]

#[cfg(unix)]
mod unix {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use std::fs;
    use std::io;
    use std::path::Path;
    use std::process::{Child, Command, Output, Stdio};
    use std::thread::sleep;
    use std::time::{Duration, Instant};
    use tempfile::tempdir;

    #[test]
    fn signals_trigger_reload_dump_and_save() -> io::Result<()> {
        let dir = tempdir()?;
        let config_path = dir.path().join("config.toml");
        write_config(&config_path, 1)?;

        let exe = option_env!("CARGO_BIN_EXE_preload-rs").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "preload-rs binary path not set")
        })?;

        let child = Command::new(exe)
            .arg("--config")
            .arg(&config_path)
            .arg("--no-persist")
            .arg("--no-prefetch")
            .arg("-v")
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let pid = Pid::from_raw(child.id() as i32);
        sleep(Duration::from_millis(400));

        kill(pid, Signal::SIGUSR1).ok();
        sleep(Duration::from_millis(400));

        write_config(&config_path, 2)?;
        kill(pid, Signal::SIGHUP).ok();
        sleep(Duration::from_millis(400));

        kill(pid, Signal::SIGUSR1).ok();
        sleep(Duration::from_millis(400));

        kill(pid, Signal::SIGUSR2).ok();
        sleep(Duration::from_millis(500));

        kill(pid, Signal::SIGINT).ok();
        let output = wait_for_output(child)?;

        let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));

        assert!(combined.contains("current config"));
        assert!(combined.contains("config reloaded"));
        assert!(combined.contains("state saved"));
        assert!(combined.matches("current config").count() >= 2);
        assert!(
            combined.contains("shutdown requested"),
            "SIGINT must stop the daemon through its shutdown path"
        );

        Ok(())
    }

    // systemd stops a service, and the system shuts down, with SIGTERM. A
    // daemon that dies on it loses everything learned since the last
    // autosave, up to an hour by default.
    #[test]
    fn sigterm_stops_the_daemon_through_its_shutdown_path() -> io::Result<()> {
        let dir = tempdir()?;
        let config_path = dir.path().join("config.toml");
        write_config(&config_path, 3600)?;
        let exe = option_env!("CARGO_BIN_EXE_preload-rs").ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "preload-rs binary path not set")
        })?;

        let child = Command::new(exe)
            .arg("--config")
            .arg(&config_path)
            .arg("--state")
            .arg(dir.path().join("state.db"))
            .arg("--no-prefetch")
            .arg("-v")
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        sleep(Duration::from_millis(400));
        kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).ok();
        let output = wait_for_output(child)?;

        let mut combined = String::from_utf8_lossy(&output.stdout).to_string();
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "SIGTERM must end the daemon cleanly, not kill it: {:?}",
            output.status
        );
        assert!(
            combined.contains("shutdown requested"),
            "SIGTERM must stop the daemon through its shutdown path, which saves the state"
        );
        Ok(())
    }

    fn write_config(path: &Path, autosave: u64) -> io::Result<()> {
        let contents = format!(
            "[model]\ncycle = 0\nminsize = 0\n\n[system]\n\
doscan = false\n\
dopredict = false\n\
autosave = {autosave}\n\n\
[persistence]\n\
save_on_shutdown = true\n"
        );
        fs::write(path, contents)
    }

    fn wait_for_output(mut child: Child) -> io::Result<Output> {
        let start = Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if start.elapsed() > Duration::from_secs(10) {
                let _ = child.kill();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "preload process did not exit",
                ));
            }
            sleep(Duration::from_millis(50));
        }
        child.wait_with_output()
    }
}

#[cfg(not(unix))]
#[test]
fn signals_trigger_reload_dump_and_save() {
    // Signals are only supported in the Unix build.
}
