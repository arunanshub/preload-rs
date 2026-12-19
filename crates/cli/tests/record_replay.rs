#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;

// Recording on one machine and replaying elsewhere is how settings get
// compared on real usage, so the two flags must agree on the file between
// them.
#[test]
fn a_recorded_scan_replays_through_the_model() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.toml");
    fs::write(&config, "[model]\nminsize = 0\n").unwrap();
    let trace = dir.path().join("trace.jsonl");
    let exe = env!("CARGO_BIN_EXE_preload-rs");

    let record = Command::new(exe)
        .args(["--no-persist", "--no-prefetch", "--once", "--config"])
        .arg(&config)
        .arg("--record")
        .arg(&trace)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(record.status.success(), "recording failed: {record:?}");

    let replay = Command::new(exe)
        .arg("--config")
        .arg(&config)
        .arg("--replay")
        .arg(&trace)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    assert!(replay.status.success(), "replay failed: {replay:?}");
    let log = String::from_utf8_lossy(&replay.stdout);
    assert!(
        log.contains("replay finished") && log.contains("scans=1"),
        "the replay should play back the one recorded scan, logged:\n{log}"
    );
}
