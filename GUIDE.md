# preload-rs Guide

This guide is for end users. It explains how to run preload-rs, how
configuration works, and what each setting does.

## What preload-rs does

preload-rs watches the programs you run and learns which binaries and shared
libraries are likely to be used next. It then prefetches those files into memory
so program startup feels faster. It is designed for Linux systems.

## Quick start

1. Copy the example config:

   ```bash
   cp docs/config.example.toml config.toml
   ```

2. Run preload-rs:

   ```bash
   cargo run -p preload-rs --
   ```

3. Increase verbosity if you want more logs:

   ```bash
   cargo run -p preload-rs -- -v
   ```

## Run as a system service

Each release archive ships a systemd unit, `dist/systemd/preload-rs.service`.
It runs preload as root, keeps the state in `/var/lib/preload-rs/state.db`,
and reads the config from `/etc/preload-rs/`.

```bash
sudo install -m 755 preload-rs /usr/local/bin/preload-rs
sudo install -m 644 dist/systemd/preload-rs.service /etc/systemd/system/
sudo systemctl daemon-reload
sudo systemctl enable --now preload-rs.service
journalctl -u preload-rs.service -f      # its logs
```

`systemctl reload preload-rs` reloads the config, and `systemctl stop`
saves the state before preload exits.

To change a setting, run `systemctl edit preload-rs.service` rather than
editing the file, so an upgrade keeps your change. Two kinds of setting break
preload, so leave them out:

- **A memory limit** (`MemoryMax=`, `MemoryHigh=`). The kernel charges the
  page cache preload fills to preload's service. A limit makes the kernel
  evict what preload prefetched once the service reaches it: with a 512 MiB
  limit, only 510 MiB of a 1 GiB prefetch stayed cached. The memory budget
  in `[model.memory]` is the way to bound how much preload reads.
- **A private view of the file system or of processes** (`ProtectSystem=`,
  `ProtectHome=`, `PrivateTmp=`, `ProtectProc=`, `ProcSubset=`,
  `PrivateDevices=`, `ProtectKernelTunables=` and the like). Each gives the
  service a mount namespace of its own or hides processes, so preload stops
  seeing the files and processes you use.

The unit already drops every root capability except the three preload uses
(`CAP_SYS_PTRACE`, `CAP_DAC_READ_SEARCH`, `CAP_FOWNER`), and runs preload at
the lowest CPU and I/O priority. `docs/adr/0012-systemd-service.md` explains
each setting.

## Command-line flags (succinct)

- `-c, --config FILE` Load a single config file (and optional `--config-dir`).
- `--config-dir DIR` Load additional `.toml` files from a directory.
- `-s, --state FILE` Override the state database path.
- `--once` Run a single tick and exit.
- `--no-persist` Disable persistence entirely.
- `--no-prefetch` Disable prefetch I/O (observe/predict only).
- `--record FILE` Record every scan to a trace file (see below).
- `--replay FILE` Replay a trace through the model, log the hit rate, and exit.
- `-v, --verbose` Increase log verbosity (`-v`, `-vv`, `-vvv`).

## Configuration file locations and precedence

If `--config` is provided, that file is used first. If `--config-dir` is also
provided, any `.toml` files in that directory are appended (sorted by name).

If `--config` is not provided, preload-rs searches in this order (later files
override earlier ones):

1. `/etc/preload-rs/config.toml` (if it exists)
2. `/etc/preload-rs/config.d/*.toml` (sorted)
3. `$XDG_CONFIG_HOME/preload-rs/config.toml` (or `$HOME/.config/preload-rs/config.toml`)
4. `./config.toml` (current directory)
5. `--config-dir` (if provided, sorted)

## Runtime controls (signals)

- **SIGHUP**: Reload configuration.
- **SIGUSR1**: Dump current config + state summary to logs, including the
  prefetch hit rate so far.
- **SIGUSR2**: Save state immediately.
- **SIGTERM** or **SIGINT** (Ctrl-C): Shut down (and save if
  `save_on_shutdown = true`). systemd stops the service with SIGTERM.

## Configuration reference

All values are in seconds unless noted.

### `[model]`

- `cycle`: Length of one observation/prediction cycle. Smaller values react
  faster but can increase CPU usage.
- `use_correlation`: Whether to use correlation between apps in prediction.
- `use_time_of_day`: Whether to expect apps at the hours of the week they
  usually start, by the local clock (`TZ` or `/etc/localtime`). Default: on.
- `minsize`: Minimum total mapped bytes to admit an executable.
- `active_window`: Time window for the active-set (limits Markov edges to recent
  executables). Edges of an executable not seen for this long are dropped with
  everything they learned, so keep it well above the gap between uses of an
  app you want predicted. Default: one week.
- `half_life`: Optional decay half-life. If set, it overrides `decay`.
- `decay`: Decay factor per second for exponential smoothing (ignored if
  `half_life` is set). Default: ln(2) / one week (about 1.146e-6), i.e. a
  one-week half-life as in the preload thesis. Large values make the model
  forget quickly: 0.01 is a 69-second half-life.

### `[model.memory]`

Controls the prefetch budget as a weighted sum of memory stats. Each value is a
percentage clamped to `-100..=100`.

- `memtotal`: Percent of total memory (`MemTotal`) to include in budget.
- `memfree`: Percent of free memory (`MemFree`) to include.
- `memavailable`: Percent of available memory (`MemAvailable`) to include. This
  is the kernel's estimate of memory that can be used without swapping,
  including page cache it can reclaim.
- `memcached`: Percent of cached memory (`Cached`) to include.

The defaults are `memtotal = -10`, `memavailable = 50`, `memfree = 0` and
`memcached = 0`: half of the available memory, minus 10% of RAM as a safety
margin. `MemFree` is a poor signal on a machine that has been up for a while,
because the page cache fills almost all free memory.

### `[system]`

- `doscan`: Enable or disable scanning of running processes.
- `dopredict`: Enable or disable prediction (planning still runs).
- `autosave`: Default autosave interval (seconds) if persistence is enabled.
- `exeprefix`: Allowed/denied executable prefixes. Use `!/path` to deny; the
  longest matching prefix wins.
- `mapprefix`: Allowed/denied map prefixes (same matching rules as `exeprefix`).
  Both apply to the paths at which preload sees files. A Flatpak or snap app
  sees its own `/usr` and `/app`; preload tracks the same files at their
  install paths, such as `/var/lib/flatpak/runtime/...` or
  `/snap/core22/1564/usr/...`, and leaves out files it cannot see. The
  defaults admit system-wide Flatpak installs (`/var/lib/flatpak/`). For
  per-user installs, add `/home/<user>/.local/share/flatpak/` to both lists.
- `sortstrategy`: `none | path | block | inode`.
- `prefetch_concurrency`: Number of parallel prefetch workers. Omit the field
  for auto (CPU cores). `0` disables prefetch entirely.
- `prefetch_rate`: How many MiB per second prefetching may read from disk
  (default `20`). Reading a whole plan at once competes with an app that
  starts at the same time: in our tests a 560 MB burst slowed a cold
  Chromium launch by 36%, and pacing it at 20 MiB/s did not measurably slow
  it. Only data that is not already in the page cache counts (this needs
  Linux 6.5 or newer; older kernels count every byte). Each plan may read for
  one `cycle`; what it hasn't read by then is left to the next plan, which
  ranks maps by the newest prediction. `0` reads the whole plan at once.
- `policy_cache_ttl`: Cache admission rejections for this many seconds. `0`
  disables caching.
- `interpreters`: File names of interpreters (default `python`, `perl`,
  `ruby`, `node`, `nodejs`, `java`, `gjs-console`, `electron`). A process of
  one is tracked by its script, the first argument that is not an option, so
  `python3 /usr/bin/meld` is learned as `/usr/bin/meld`. A process whose
  first argument is not a file, as in `python3 -m http.server`, keeps the
  interpreter's name. A name also matches the name followed by a version:
  `python` matches `python3.12`.
- `policy_cache_capacity`: Max number of cached rejection entries. `0` disables
  caching.
- `measure_hit_rate`: Measure how much of each app's mapped files is in memory
  when it starts (default `true`). After each prefetch, preload checks which
  pages of every known app that is not running are in the page cache. When
  one of those apps starts, it logs `app started` with `mapped_bytes` and
  `resident_bytes`; SIGUSR1 logs the totals. `mapped_bytes` counts the parts
  of each map the app was seen to touch (see `touched_scan_cycles`), or the
  whole map before preload has sampled it. It needs Linux 6.5 or newer
  (`cachestat(2)`) and turns itself off on older kernels. Apps that start for
  the first time are not counted, since the model knew none of their files.
- `touched_scan_cycles`: How often, in cycles, preload checks which parts of
  their mapped files running apps have touched (default `15`, about 5
  minutes). Apps map far more than they read: Chromium touched 126 MiB of its
  295 MiB binary in our tests. preload samples each process when it first
  sees it and then every this many cycles, keeps every 64 KiB block any
  sample saw, and prefetches and budgets only those blocks. A map it hasn't
  sampled yet is prefetched whole. It reads `/proc/<pid>/pagemap`, 8 bytes
  per page, and at most 8 MiB of it per scan. `0` stops sampling; blocks
  learned earlier stay in use until the map is forgotten.

### `[persistence]`

- `state_path`: Path to the SQLite state DB.
- `autosave_interval`: Optional override for autosave (seconds).
- `save_on_shutdown`: Save state when the process exits cleanly.

## Common recipes

- **Observe only (no I/O):**

  ```bash
  cargo run -p preload-rs -- --no-prefetch
  ```

- **Disable persistence:**

  ```bash
  cargo run -p preload-rs -- --no-persist
  ```

- **Run once (one tick):**

  ```bash
  cargo run -p preload-rs -- --once
  ```

- **Compare settings on your own usage:** record a trace while you work,
  then replay it with each config you want to compare.

  ```bash
  preload-rs --record ~/preload-trace.jsonl
  preload-rs --config a.toml --replay ~/preload-trace.jsonl
  preload-rs --config b.toml --replay ~/preload-trace.jsonl
  ```

  A replay starts from an empty model, plays the scans back in order and
  logs `replay finished` with `scans`, `launches`, `mapped_bytes` and
  `resident_bytes`. It reads no state, touches no disk cache and ignores
  `doscan`, `dopredict` and `measure_hit_rate`. A launch counts as resident
  only for the maps the plan just before it held, so the score measures the
  predictor and planner, not what the kernel cached by itself.

  The trace is a JSON-lines file: one line per scan naming the running
  processes, the blocks of their maps they had touched when sampled and the
  hour of the local week, plus a line for each set of maps the segment has
  not seen yet, so maps that do not change are written once. Traces from
  older versions still replay: without touched blocks their maps count
  whole, and without the hour the time of day plays no part. It lists every program you ran
  and every file they mapped, so preload creates it readable only by its
  owner; treat it as private. Recording appends a new segment each time the
  daemon starts. If a write fails, as on a full disk, recording stops and
  the daemon goes on; a replay of that trace names the line that was cut
  off, and deleting that line repairs it.

## Operational notes and safety

- **Linux only:** uses `/proc` and `posix_fadvise`.
- **Prefetching uses disk I/O:** it can increase I/O load on slow disks. Tune
  `prefetch_rate`, `prefetch_concurrency` and memory budget to fit your system.
- **Private state:** the state database lists every program each user ran
  and when, and which parts of each file those programs read, so preload
  creates it (and its `-wal` and `-shm` files) readable only by its owner,
  and narrows a database that an older version left world-readable.
- **Reading other users' apps:** to learn which parts of a file an app
  touched, preload reads `/proc/<pid>/pagemap`. The kernel opens it only for
  a reader allowed to inspect the process (a `PTRACE_MODE_READ` check):
  normally the same user, or root. preload reads only the "present" bit;
  the kernel hides physical page numbers from readers without
  `CAP_SYS_ADMIN`, and preload doesn't need them. Run as root, preload
  learns every app; run as a user, it learns that user's apps and logs one
  warning for the rest, which it prefetches whole.
- **Permissions:** prefetch uses `posix_fadvise` on files; lack of permission can
  cause warnings but should not crash the daemon.

## Troubleshooting

- **"no config files found"**: preload-rs falls back to defaults. Add a config
  file and rerun or pass `--config`.
- **No maps admitted**: check `minsize`, `exeprefix`, and `mapprefix` rules.
- **No state DB**: set `state_path` or pass `--state`.
