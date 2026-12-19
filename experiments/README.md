# preload-rs experiments

Exploratory experiments run on 2026-12-18 to find out what limits preload-rs on
modern Linux and which features would make it more useful. Nothing here is part
of the build or CI. `io/probe` and `sim` are standalone crates, each with its own
`[workspace]`.

## Test machine

- Firecracker VM, kernel 6.18, 4 vCPUs, 16 GiB RAM, virtio disk (`vda`).
- `read_ahead_kb=128`, `max_sectors_kb=4096`, default I/O scheduler `none`.
- Root, with `CAP_SYS_ADMIN`.
- cgroup v1 memory controller (hybrid hierarchy).
- PSI triggers reject windows shorter than 2 s, so this root is probably not
  root in the initial user namespace.

The host may cache the virtio disk, so "cold" reads here are faster than on a
real SSD. Absolute timings are specific to this machine. The relative
differences are what matter.

Apps tested: Chromium 1243 (headless), LibreOffice (headless convert), javac
(OpenJDK 21), Node 22, CPython 3.13. Every timing is the median of 5–7 runs and
is run with caches dropped first (`echo 3 > /proc/sys/vm/drop_caches`) unless
noted otherwise.

## Results

### 1. Bugs in today's code (measured)

| # | Finding | Evidence |
|---|---------|----------|
| B1 | **One `posix_fadvise(WILLNEED)` per map loads at most `max(io_pages, ra_pages)`** (4 MiB here, 128 KiB to a few MiB on typical disks). The kernel clamps the request: `mm/readahead.c`, `force_page_cache_ra()`, `nr_to_read = min(nr_to_read, max_pages)`. preload-rs issues one call per map (`prefetcher.rs:38`). | WILLNEED on the 309 MB Chromium binary leaves 4 MiB resident; issuing it in chunks of 2 MiB or less leaves 309 MB resident. With the real `PosixFadvisePrefetcher` on Chromium's 533 learned maps (382 MiB planned), 66 MiB is read and startup is unchanged (786 vs 799 ms cold). Chunked: 379 MiB read, 501 ms. |
| B2 | **`MemStat` unit mismatch.** The `procfs` crate's `Meminfo` fields are bytes ("All sizes are converted to bytes"). The planner treats them as kB (`planner.rs:40`). The budget is 1024× too large. | Real scanner MemStat on this machine: budget = 5.2 TiB instead of about 5.3 GiB. |
| B3 | **The prefetcher drops in-flight work.** `stream.by_ref().buffer_unordered(c).next()` builds a new buffer on every loop iteration. Each iteration starts up to `c` tasks, keeps one result, and detaches the rest. | `PrefetchReport.num_maps` = ⌈533 / c⌉ exactly (c = 1, 2, 4, 8 → 533, 267, 134, 67). Failures from detached tasks are lost, `execute()` returns before the I/O has been issued, and `prefetch_concurrency` does not bound anything. |
| B4 | **The budget uses `MemFree`.** Defaults are −10% of total + 50% of free. | Page cache filled with 12 GB of reclaimable data: MemFree 2.8 GiB, MemAvailable 15.4 GiB, default budget **0**. |
| B5 | **No eviction.** Maps of deleted or upgraded files are never removed (`remove_exe` is only called in tests). | 5 simulated library upgrades with the real scanner and updater: 5 `libfoo` maps in the model, 4 deleted on disk, 4 prefetch failures every cycle. |
| B6 | **The default admission policy rejects `/opt`, `/snap`, `/var/lib/flatpak` and `~/.local`.** | Chromium in `/opt`: 13 processes seen, 0 exes admitted with the default config. |
| B7 | **No probability threshold.** The planner fills the budget with maps scored 0. With B2, every cycle prefetches every map ever seen. | End-to-end daemon run: each plan held all 1,056 known maps (1 GiB). |

B2 and B4 combine: the budget is either effectively unlimited (the formula is
positive, so everything is prefetched and the Markov ranking does nothing) or
zero (a lived-in machine, so nothing is prefetched).

### 2. End to end: the real daemon (`e2e/`)

The daemon was trained on "node starts, then Chromium starts" with a 2 s cycle,
a permissive prefix config and a 480 MiB budget policy. Then: drop caches, let
the daemon run, time a Chromium launch.

| daemon | Chromium bytes resident 6 s after node starts | Chromium launch (median of 7) |
|---|---|---|
| none | n/a | 968 ms |
| stock | 66 MiB | 817 ms (−16%) |
| B1 + B2 patched (`patches/chunked-fadvise-and-kb-units.patch`) | 375 MiB of 409 | **578 ms (−40%)** |

The whole fix stack (PRs #305–#312) was then checked with the default config,
changing only `cycle = 2` (`e2e/defaults.toml`, `e2e/launch_defaults.sh`), on a
new VM, so absolute times differ from the table above. Chromium's launch went
from 655 ms with no daemon to 426 ms with the stack (−35%, medians of 7), and no
prefetch failures were logged.

### 3. What an app's startup I/O looks like (`io/strace_anatomy.py`, `io/touched.sh`)

Each launch starts cold and is measured with the disk read count (`pgpgin`) plus
`cachestat(2)` on every file the app touched.

| app | disk read | in mmapped files (preload can see) | in read()-only files (preload can't see) | file bytes mapped | stat calls | getdents |
|---|---|---|---|---|---|---|
| Chromium | 242 MB | 241 MB | 0.2 MB | 412 MB | 1,748 | 256 |
| LibreOffice | 131 MB | 128 MB | 1.8 MB | 238 MB | 1,688 | 100 |
| javac | 49 MB | 51 MB | 0.1 MB | 183 MB | 156 | 6 |
| Node | 38 MB | 41 MB | 0 | 123 MB | 29 | 0 |
| Python | 15 MB | 12 MB | **5.0 MB** (241 `.pyc`) | 35 MB | 558 | 40 |

- mmap tracking covers 97–100% of startup I/O for compiled apps and about 70–80%
  for Python. Only interpreted apps gain much from read() tracking (fanotify).
- Startup touches only 28–58% of the mapped bytes, so whole-map prefetch reads
  about 2–3.5× more than needed.

### 4. Prefetch benefit by method (`io/timing.sh`, chunked)

| app | cold | warm | prefetch mmapped | prefetch mmapped + read-only |
|---|---|---|---|---|
| Chromium | 759 | 321 | 350 | 345 |
| LibreOffice | 628 | 312 | 358 | 314 |
| javac | 862 | 621 | 693 | 602 |
| Node | 117 | 38 | 44 | 38 |
| Python | 168 | 104 | 155 | **98** |

(ms. javac is CPU-bound and noisy.)

### 5. Prefetching only the touched ranges (`io/ranges.c`)

Touched ranges were learned at 128 KiB granularity with `cachestat` after one
cold launch.

| prefetch | MiB read | Chromium launch |
|---|---|---|
| none | 0 | 1036 ms |
| whole mapped files | 409 | 611 ms |
| touched ranges only | 278 (−32%) | 674 ms |

Touched ranges give about 85% of the benefit for about two-thirds of the memory.

### 6. Does prefetching hurt foreground work? (`io/interference*.sh`, `io/pacing.sh`)

A cold Chromium launch, with a 560 MB background prefetch of other apps' files
starting at the same moment:

| background | Chromium launch |
|---|---|
| none | 982 ms |
| burst (all WILLNEED at once) | 1336 ms (+36%) |
| paced at 20 MB/s | 938 ms (within noise) |
| paced at 5 MB/s | 1033 ms |
| gated on PSI io `some avg10 > 5` | 1415 ms (avg10 is too slow) |
| burst, `ionice -c3` (idle class), scheduler `none` | 1306 ms |
| burst, `ionice -c3`, scheduler `mq-deadline` | 1291 ms |

- Self-pacing works.
- The idle I/O class did not help on either available scheduler (BFQ isn't built
  into this kernel).
- PSI windows of 2 s or more can't react to a launch that takes about 1 s.

### 7. fanotify (`io/fan.c`)

- With `FAN_MARK_FILESYSTEM` on `/` and `FAN_OPEN | FAN_OPEN_EXEC`, recording 4
  launches produced 1,634 events. Every event carries the PID.
- Overhead on a Chromium launch: 959 → 995 ms (+4%, within noise).
- **Prefetch at exec time** (on `FAN_OPEN_EXEC` of Chromium, WILLNEED its files):
  1017 ms vs 959 ms cold, so no benefit. Once the app is starting, its own page
  faults compete with the prefetch. This supports predicting launches ahead of
  time (the thesis design) over the "Windows XP style" approach of prefetching
  at launch (thesis §7.2).

### 8. Other measurements

- **CPU cost per cycle** (`probe cycle`): with 430 processes, scan + update takes
  31 ms and predict + plan 0.4 ms. At a 20 s cycle that is about 0.16% of one
  core.
- **Steady state** (`probe prefetch`, everything already resident): re-advising
  533 maps takes 7–19 ms. A `cachestat` check of 159 files takes about 5 ms.
  Skipping resident files saves no meaningful CPU; `cachestat`'s value is
  measurement.
- **cgroup charging:** a prefetcher in a memory cgroup limited to 96 MiB keeps
  only 95 MiB of a 309 MB file resident. Without the limit it keeps all of it.
  Page cache is charged to the prefetcher (cgroup v1 here; the v2 docs describe
  the same rule).
- **App identity:** 20 Python and 10 Node processes running different scripts
  collapse into a single exe each.
- **Learning touched pages from a running app** (`io/pagemap_ranges.py`): the
  present bits in `/proc/<pid>/pagemap`, joined with `/proc/<pid>/maps`, show
  that Chromium's browser process touched 126 of the binary's 295 MiB (cachestat
  across all processes, including readahead: 203 MiB). The daemon can learn
  page-granular working sets without a cold start.
- **`cachestat(2)`** works (Linux 6.5+). `rustix` lists it as not implemented
  and `nix` lacks it. Using it under `#![forbid(unsafe_code)]` needs a small
  isolated syscall wrapper.

### 9. Prediction quality: offline replay simulator (`sim/`, full detail in `sim/RESULTS.md`)

A synthetic 28-day desktop workload: 45 apps, shared library tiers, and five
launch patterns (always-on, daily routine, correlated sequence, weekly, noise).
It is replayed through the **real** admission, updater, predictor and planner,
with 3 seeds and 3 warmup days. "Cold cov" counts only maps that no running app
already has mapped.

| variant | 256 MiB byte cov | 1 GiB launch hit | 1 GiB cold cov (planner fed only useful maps) |
|---|---:|---:|---:|
| shipped defaults (6h window, decay 0.01/s, correlation on) | 22.5% | 5.2% | 5.2% |
| window ∞ | 54.3% | 40.7% | 43.1% |
| thesis settings (window ∞, half-life 168h) | 47.7% | 40.0% | 58.3% |
| thesis settings, correlation off | 53.3% | 50.3% | 73.0% |
| frequency baseline | 55.1% | 54.1% | 75.3% |
| hour-of-day baseline | 60.3% | 71.7% | 86.8% |
| Markov + hour-of-day + hour-of-week blend | 60.5% | 75.5% | 89.4% |
| oracle | 88.1% | 100% | 100% |

Model findings. All were reproduced in the simulator; I checked the first two
against the code and the thesis.

- **The default `decay = 0.01` per second is a 69 s half-life.** The thesis default
  is `model.halflife = 168` hours (thesis §5.2). Learned transitions are erased
  within minutes; an app used daily 09:00–17:00 scores exactly 0.
- **Snapshot restore resets every edge to `Neither`** (`engine.rs:404`).
- **The 6h active window gives 0% on daily and weekly apps.** Edges are
  recreated after the app is already running, so the "not running → running"
  transition is never learned (`model_updater.rs:157-171`).
- **`use_correlation = true` lowered coverage in every variant** (up to −15 pts).
  It hides apps with short sessions.
- **The planner spends budget on resident and zero-score maps.** Skipping maps
  that a running app already maps raised the thesis settings' 256 MiB cold
  coverage from 7.4% to 24.9%.
- **Correlated sequences are where Markov wins** (83% cold cov at 256 MiB vs at
  most 60% for any baseline), but only with long memory.
- **Time-of-day priors win on routine apps.** The model has no time context.
  This part of the result is partly built into the synthetic workload.
- **Cost grows with the square of the number of exes:** 1,000 exes → 418k edges,
  95 ms update + 31 ms predict per tick. 45 apps cost about 0.2 ms.

The workload is synthetic and there is no page-cache model, so recording a real
`ProcfsScanner` trace is the next step before tuning anything.

## Reproducing

```
cd experiments/io
gcc -O2 -o cachestat cachestat.c   # likewise fadvise, fadvise_chunked, fadvise_paced, fan, ranges, psitrig
(cd probe && cargo build --release)
./touched.sh        # needs out/<app>.anatomy.json from the strace step in strace_anatomy.py's header
./timing.sh; ./realpf.sh out/chrome.maps "<cmd>"; ./interference2.sh; ./exectrig.sh
cd ../e2e && ./run.sh && ./launch.sh none
./launch_defaults.sh none; ./launch_defaults.sh <path-to-preload-binary>
```

Everything needs root, and drops the page cache.
