# preload-rs offline replay simulator: results

All numbers below come from a **synthetic** workload replayed through the **real**
`DefaultAdmissionPolicy`, `DefaultModelUpdater`, `MarkovPredictor` and
`GreedyPrefetchPlanner` (called directly, in the same order as `PreloadEngine::tick`).
The full tables are in `results/*.md`, with raw per-pattern counts in `results/*.csv`.
This file is a curated excerpt.

## Rerun

```sh
cd experiments/sim
nice -n 19 cargo build --release -j 2
nice -n 19 ./target/release/preload-sim all      # ~25 min on 2 threads: budget, probe, apps, 3 scenarios, bench
# pieces:
nice -n 19 ./target/release/preload-sim matrix --scenario desktop --seeds 1,2,3 --days 28 --warmup 3 [--key-variants] [--threads 2]
nice -n 19 ./target/release/preload-sim bench | probe | budget | apps
```

The crate has its own `[workspace]` table and a copy of the main `Cargo.lock`, so it is not
part of the main workspace or CI. It changes no file outside `experiments/sim`.

## Setup

**Scenario `desktop`** (`src/scenarios.rs`; adding a scenario takes one builder function):
28 days, 20 s cycle (120,960 ticks), always-on machine, 45 apps, 425 map segments,
4,140 MiB of distinct mapped bytes. Shared tiers: base libc/ssl (~12 MiB, used by every app), glib,
gtk3, gtk4, qt6, mesa (libLLVM 120 MiB + gallium), media (ffmpeg/pipewire), a system electron
runtime (~200 MiB, shared by slack/code/discord/obsidian/teams), python3, libreoffice core.
Private files per app range from 5 to 400 MiB. Total mapped size per app ranges from 26 to 596 MiB.

| pattern | apps | how they are generated |
|---|---|---|
| (a) always-on | gnome-shell, pipewire, evolution-data-server, gsd-xsettings, nextcloud, tracker | run from t=0 and never launch again (so they are never scored) |
| (b) daily | firefox 08:55±20m, thunderbird 09:00±10m (weekdays), slack 09:05, keepassxc 09:02 (3 min session), spotify 13:00±45m, deja-dup 18:00 (10 min), steam 20:15±30m (p=0.6) | Gaussian jitter, per-day probability, log-normal duration |
| (c) correlated | steam → game (p=.85, ~2 min); code → gnome-terminal (p=.85, ~1 min) → chromium (p=.6, ~3 min); darktable → gimp; lowriter → evince | follower launched after the leader with an exponential delay. Leaders launch at random within a time window (tag `seq-leader`) |
| (d) weekly | zoom Mon 10:00, teams Wed 14:00, localc Fri 16:30, kdenlive Sat 10:00, blender Sat 15:00, virt-manager Sun 19:00 | |
| (e) noise | 15 apps, 0.05–3 launches/day between 08:00 and 24:00 (Poisson), sessions of 3–120 min | |
| inadmissible | htop (< minsize), a flatpak app (signal-desktop under /var/lib/flatpak), an AppImage under /home | rejected by the default policy: 41 launches per seed, not scored |

Other scenarios: `no-noise` (desktop without (e)), `habit-shift` (on day 14 the evening game is
replaced by a new one). Seeds 1, 2, 3 for desktop and seeds 1, 2 for the others. Cells show the
mean over seeds; the full tables also give the min–max.

**Scoring.** A launch is an app going from not running at tick t-1 to running at tick t. It is scored
against the plan the planner produced at tick t-1. Days 0–2 are warmup and are not scored. Per seed
that leaves 502 scored launches: daily 124, weekly 13, correlated 81, seq-leader 40, noise 244.
Another 13 first-ever launches are excluded because no model can know an app's maps before its first run.
- *launch hit*: every map of the app (private and shared) was in the plan.
- *byte cov*: fraction of the app's mapped bytes that were in the plan.
- *cold*: the same, restricted to maps that no app running at t-1 maps. Those other pages are almost
  certainly already resident, so cold coverage is the number that relates to launch latency.
- *plan MiB*: average plan size, sampled every 15th tick after warmup.

**Budgets.** The planner is configured as memtotal=0, memfree=100, memcached=0 and fed MemFree equal
to the budget: 256 MiB, 1 GiB, or unlimited. Sort strategy is `None` because the synthetic files do
not exist on disk. Three planner input modes:
1. *shipped*: `GreedyPrefetchPlanner` as-is. Every known map is a candidate, and score-0 maps fill
   whatever budget is left.
2. *what-if: score>0*: only maps with a score above 0 are passed in.
3. *what-if: cold*: only maps with a score above 0 that no running exe maps.

**Variants.** `w` is `model.active_window` and `decay`/`hl` is `model.decay` or `model.half_life`.
"real" means the unmodified `DefaultModelUpdater`. The two **what-if** training rules (`src/fixed.rs`)
wrap the real updater with decay=0, so it keeps maintaining states, edges and pruning, and then
rewrite only `time_to_leave`/`transition_prob`:
- *row-local*: the same fading mean, but only the row of the state being left is updated.
- *counting*: per-row transition counts and a running-mean dwell time, with no forgetting.

The unmodified `MarkovPredictor` reads the result in both cases. Baselines (`src/baselines.rs`)
implement `Predictor` and learn from the same `Stores` each tick.

## 1. Main results (scenario `desktop`, 3 seeds)

Columns 2–5 use the shipped planner. Columns 6–8 use the "cold" what-if mode.

| predictor / variant | 256 MiB: hit % | 256 MiB: byte cov % | 1 GiB: hit % | 1 GiB: byte cov % | 256 MiB: cold cov % (plan MiB) | 1 GiB: cold cov % (plan MiB) | unlimited: cold cov % (plan MiB) |
|---|---:|---:|---:|---:|---:|---:|---:|
| **shipped default** (w=6h, decay=0.01/s, corr on) | 5.0 | 22.5 | 5.2 | 40.7 | 5.2 (11) | 5.2 (11) | 5.2 (11) |
| real, w=24h | 19.0 | 45.3 | 20.2 | 59.2 | 20.3 (66) | 20.5 (70) | 20.5 (70) |
| real, w=7d | 33.8 | 54.4 | 40.3 | 68.3 | 39.7 (158) | 42.0 (184) | 42.0 (184) |
| real, w=∞ | 33.6 | 54.3 | 40.7 | 68.5 | 40.3 (178) | 43.1 (216) | 43.1 (216) |
| real, w=6h, half-life 168h | 6.6 | 26.7 | 8.7 | 45.0 | 8.9 (43) | 9.3 (51) | 9.3 (51) |
| real, w=∞, half-life 168h (thesis defaults) | 4.1 | 47.7 | 40.0 | 79.3 | 24.9 (256) | 58.3 (1019) | 96.7 (2559) |
| real, w=∞, half-life 168h, corr off | 0.9 | 53.3 | 50.3 | 85.1 | 40.3 (256) | 73.0 (1019) | 96.7 (2559) |
| real, w=∞, decay=0.01/s, corr off | 35.0 | 54.9 | 48.2 | 73.3 | 44.7 (233) | 52.6 (402) | 52.6 (402) |
| what-if row-local fading, w=∞, hl 168h | 4.1 | 47.8 | 40.7 | 79.7 | 25.2 (256) | 58.5 (1019) | 96.7 (2559) |
| what-if counting, w=6h | 6.2 | 26.3 | 8.7 | 45.3 | 8.9 (43) | 9.3 (51) | 9.3 (51) |
| what-if counting, w=∞ | 6.0 | 50.3 | 49.7 | 83.2 | 31.9 (256) | 64.3 (1019) | 96.7 (2559) |
| what-if counting, w=∞, corr off | 2.7 | 54.7 | 54.5 | 85.5 | 41.0 (256) | 76.4 (1019) | 96.7 (2559) |
| blend real-Markov(w=∞, 0.01/s) + hour-of-day + hour-of-week | 19.6 | 60.5 | 75.5 | 92.1 | 50.2 (239) | 89.4 (739) | 95.0 (890) |
| blend counting-Markov(w=∞) + hour-of-day + hour-of-week | 10.3 | 58.4 | 71.1 | 91.8 | 48.5 (256) | 84.5 (1020) | 98.3 (2609) |
| baseline: naive (all known maps) | 0.0 | 9.1 | 0.0 | 30.2 | 12.0 (256) | 38.6 (1024) | 100.0 (2972) |
| baseline: frequency (decayed launch count, hl 7d) | 6.4 | 55.1 | 54.1 | 85.8 | 44.0 (256) | 75.3 (1024) | 100.0 (2972) |
| baseline: recency (MRU) | 4.0 | 49.9 | 30.4 | 77.9 | 21.9 (256) | 56.9 (1024) | 100.0 (2972) |
| baseline: hour-of-day prior | 15.9 | 60.3 | 71.7 | 91.5 | 49.6 (191) | 86.8 (654) | 91.9 (787) |
| baseline: hour-of-week prior | 14.6 | 51.7 | 48.6 | 77.3 | 36.5 (133) | 53.4 (270) | 53.6 (273) |
| oracle (apps that launch next cycle) | 66.4 | 88.1 | 100.0 | 100.0 | 97.5 (0) | 100.0 (0) | 100.0 (0) |

With the shipped planner and an unlimited budget, every predictor scores 100% and every plan is the
entire known map set (about 3.7 GB each cycle), so that column is left out. Under the shipped planner
the plan is always the full budget (256 or 1024 MiB).

Spread across seeds is small. For the shipped default at 1 GiB, cold coverage is 31–35% in the shipped
mode and 4.8–5.8% in the cold mode. For the hour-of-day prior at 1 GiB cold, it is 86–88%.

## 2. Per-pattern breakdown (`desktop`)

**256 MiB, what-if cold mode.** Each cell is cold hit % / cold-byte cov %. This is the setting where
ranking quality decides the result.

| predictor / variant | daily | weekly | correlated (B after A) | seq-leader (A) | noise |
|---|---:|---:|---:|---:|---:|
| **shipped default** (w=6h, decay=0.01/s) | 0 / 0 | 0 / 0 | 2 / 2 | 1 / 1 | 9 / 10 |
| real, w=24h | 1 / 1 | 0 / 4 | 9 / 10 | 3 / 3 | 36 / 37 |
| real, w=∞ (decay 0.01/s) | 24 / 27 | 0 / 13 | 12 / 14 | 3 / 14 | 60 / 61 |
| real, w=6h, hl 168h | 0 / 0 | 0 / 0 | 12 / 12 | 4 / 7 | 11 / 13 |
| real, w=∞, hl 168h (thesis) | 10 / 23 | 0 / 9 | 42 / 45 | 32 / 51 | 7 / 16 |
| what-if counting, w=6h | 0 / 0 | 0 / 0 | 12 / 13 | 4 / 7 | 11 / 13 |
| what-if counting, w=∞ | 14 / 23 | 0 / 10 | **75 / 83** | 32 / 50 | 8 / 18 |
| blend real-Markov(w=∞) + hour-of-day + hour-of-week | 51 / 64 | 48 / 61 | 36 / 49 | 25 / 41 | 37 / 44 |
| blend counting-Markov(w=∞) + hour-of-day + hour-of-week | 43 / 52 | 20 / 41 | 71 / 80 | 33 / 52 | 27 / 36 |
| baseline: frequency | 1 / 15 | 0 / 13 | 56 / 60 | 4 / 25 | 47 / 58 |
| baseline: recency (MRU) | 2 / 12 | 0 / 12 | 19 / 22 | 12 / 31 | 17 / 26 |
| baseline: hour-of-day | **55 / 66** | 0 / 19 | 38 / 52 | 22 / 43 | 33 / 43 |
| baseline: hour-of-week | 31 / 49 | **60 / 82** | 26 / 36 | 17 / 31 | 23 / 29 |
| oracle | 87 / 95 | 78 / 91 | 84 / 94 | 79 / 99 | 100 / 100 |

**1 GiB, shipped planner.** Each cell is launch hit % / cold-byte cov %.

| predictor / variant | daily | weekly | correlated | seq-leader | noise |
|---|---:|---:|---:|---:|---:|
| **shipped default** | 0 / 28 | 0 / 30 | 2 / 30 | 1 / 25 | 10 / 37 |
| real, w=∞ (decay 0.01/s) | 28 / 46 | 0 / 35 | 17 / 36 | 4 / 36 | 63 / 72 |
| real, w=∞, hl 168h (thesis) | 48 / 54 | 0 / 9 | 57 / 62 | 59 / 62 | 30 / 41 |
| what-if counting, w=∞ | 47 / 53 | 0 / 12 | 94 / 95 | 62 / 66 | 37 / 46 |
| blend real-Markov(w=∞) + hour-of-day + hour-of-week | 96 / 97 | 93 / 94 | 78 / 82 | 67 / 76 | 65 / 71 |
| baseline: hour-of-day | 98 / 98 | 31 / 45 | 78 / 83 | 67 / 77 | 59 / 68 |
| baseline: frequency | 21 / 41 | 0 / 23 | 76 / 78 | 60 / 74 | 65 / 73 |

The `no-noise` scenario gives the same ordering. At 256 MiB in the cold mode, counting w=∞ reaches
75/85 on correlated launches, the hour-of-day prior 62/74 on daily, and the shipped default stays
at 0–2 everywhere except noise (9).

`habit-shift`, 1 GiB, cold mode: the new game has 8 launches after the switch, so treat these numbers
with caution. Its cold coverage is 0% for the default and for the thesis configuration (w=∞, hl
168h), 37% for counting w=∞, and 42% for the hour-of-day prior.

## 3. The two suspected weaknesses

**#1 `active_window` = 6h. Confirmed, large effect.**
- Measured: daily, weekly and seq-leader launches get 0–1% cold coverage at w=6h, whatever the
  training rule: real decay=0.01, real hl=168h and what-if counting all score 0. Overall cold
  coverage at 1 GiB in the cold mode, as the window grows:
  - real updater: 5.2% (6h), 20.5% (24h), 42.0% (7d), 43.1% (∞).
  - counting rule: 9.3% (6h), 64.3% (∞).
  - hl 168h: 9.3% (6h), 58.3% (∞).
- Mechanism (code): `stores.active.prune` and `markov.prune_inactive` (`observation/model_updater.rs:151-153`,
  `stores/markov_graph.rs:34-36`) delete every edge of an exe idle for more than 6 h. When the exe
  comes back, `ensure_markov_edge` (`model_updater.rs:157-171`) recreates the edges with the
  *current* (already-running) state. The not-running → running transition that should have been
  learned is never recorded, so an app used less often than every 6 h can never accumulate start statistics.

**#2 Budget formula. Confirmed, from code and measured** (`results/budget.md`, the real planner's `budget_bytes`):

| memory state | preload-rs default (memtotal -10, memfree 50, memcached 0) | thesis default (-10, 100, 30) |
|---|---:|---:|
| fresh boot: 16 GiB, 12 GiB free, 2 GiB cached | 4506 MiB | 11264 MiB |
| steady state: 16 GiB, 1 GiB free, 10 GiB cached | **0** | 3072 MiB |
| full cache: 16 GiB, 300 MiB free, 12 GiB cached | **0** | 3686 MiB |
| 8 GiB laptop: 400 MiB free, 4 GiB cached | **0** | 1229 MiB |
| 64 GiB workstation: 8 GiB free, 40 GiB cached | **0** | 13926 MiB |

With the shipped defaults, any machine whose page cache has filled gets an empty plan, whatever
the predictor does (`prefetch/planner.rs:40-45`, `config/src/memory_policy.rs:19-21`).

## 4. Other bugs and surprising behaviours

Each item is labelled *measured* (from the simulator or the probe) or *code* (read, not simulated).

1. **Default decay erases almost everything the model learns.** *measured + code.* `model.decay` defaults to
   0.01/s (`config/src/model.rs:44`), a half-life of 69 s. The thesis default is a half-life of 168 h
   (thesis §5.2.1, `model.halflife`). `MarkovEdge::update_state` (`domain/markov.rs:82-90`) also decays
   **all four rows** of `transition_prob` on every transition, not only the row being left. That
   follows thesis Algorithm 4.4 literally; the prose ("every outgoing edge from the current state")
   describes a row-local update. Combined, any dwell longer than a few minutes resets the matrix to
   one-hot on the last transition. Probe (`results/probe.md`): an app that runs daily from 09:00 to
   17:00 has `tp[Neither][AOnly] = 0` on days 1, 3 and 7, so P(start) = 0. Simulation: the shipped
   default gives any map a score above 0 for only ~11–26 MiB of maps on average, against 2.5–3 GB with
   hl=168h. Side effect: with w=∞ and decay=0.01 the model mostly remembers apps whose last session was
   short. It does well on short-lived noise apps (60% at 256 MiB) for that reason, not because it models anything.
2. **`use_correlation = true` (the default) lowered coverage in every comparable variant.** *measured.*
   At 1 GiB in the cold mode, thesis configuration 58.3% → 73.0% with corr off, counting 64.3% → 76.4%,
   decay 0.01 43.1% → 52.6%. The |φ| factor (`prediction/predictor.rs:92-108`, `:28-56`) grows with the
   apps' running-time fractions, so short-session apps are suppressed. keepassxc, with a 3-min daily
   session, gets 4% under the thesis configuration.
3. **The planner spends budget on maps that are already resident and on maps with score 0.** *measured + code.*
   `MarkovPredictor` scores every map (`predictor.rs:127-135`) and the planner considers all of them
   (`planner.rs:80-100`). With an unlimited budget each cycle's plan is all ~3.7 GB of known maps.
   Under a budget, 1-Π(1-p) boosts big libraries shared by many idle apps (libLLVM, electron) even when
   a running process already maps them. Removing those maps raises the 256 MiB cold coverage of the
   thesis configuration from 7.4% to 24.9%, and of the hour-of-day prior from 23.4% to 49.6%. Thesis
   Algorithm 4.2 also uses every map; the thesis notes the "already running" case but does not handle it.
4. **Fading means start at 0 with no bias correction.** *measured + code.* `MarkovEdge::new` sets tt=0 and tp=0
   (`domain/markov.rs:51-58`). With hl=168h, a new edge needs weeks to approach its true transition
   probability: the probe shows tp[N][A]=0.31 after 7 days of identical behaviour. In `habit-shift`
   the new game gets 0% under the thesis configuration and 37% under the counting rule.
5. **Memoryless model and time of day.** *measured, interpretation.* With hl=168h the probe predicts
   P(start) ≈ 2.4e-4 per cycle at every hour. The model cannot express "at 09:00". The hour-of-day
   prior beats every Markov variant on daily launches (98% versus ≤49% hit at 1 GiB, shipped mode).
   Markov counting beats every baseline on correlated launches (83% versus ≤60% cold coverage at 256 MiB).
6. **Admission defaults miss modern app packaging.** *code + measured.* `exeprefix`/`mapprefix`
   (`config/src/system.rs:46-58`) reject `/var/lib/flatpak`, `/snap` and AppImage mounts/home. In this
   scenario that is 41 launches per seed (about 8% of all launches) that can never be predicted.
7. **CPU cost is O(active²) per tick even when nothing changes.** *measured.* The pair loop at
   `model_updater.rs:157-171` runs every tick, plus two full passes over the edges (`:185-201`).
   See section 5.
8. *code, not simulated:* restoring from a snapshot recreates every edge in state `Neither` with
   timestamps set to the restore time (`engine.rs:404-408`), and resets the active-set timestamp of every exe
   inside the window to the restore time, which extends its window (`engine.rs:373-379`).
9. *code, minor:* when scores tie, plan order follows `HashMap` iteration order (`planner.rs:80-84`), so
   plans are not deterministic across runs. This adds a little run-to-run noise to the shipped-mode
   numbers. The planner skips a map that does not fit and keeps going (`continue`, `planner.rs:96-97`);
   thesis Algorithm 4.2 stops (`break`).

## 5. CPU per tick (thread CPU time, release, nice 19)

In the desktop scenario (45 apps, 861 edges at w=∞) the updater takes 0.12–0.25 ms per tick and
`predict` 0.07–0.12 ms. Scaling bench (`results/bench.md`): every exe active, w=∞, measured after the first 2 h:

| exes | edges | maps | updater ms/tick | predict ms/call (corr on) | predict ms/call (corr off) | edge memory (lower bound) |
|---:|---:|---:|---:|---:|---:|---:|
| 50 | 1,225 | 436 | 0.41 | 0.14 | 0.12 | 0.2 MiB |
| 200 | 19,900 | 1,465 | 3.0 | 1.4 | 1.3 | 2.9 MiB |
| 1000 | 418,155 | 6,412 | 95 | 31 | 29 | 61 MiB |

The 1000-exe case is not a realistic desktop. It shows that costs grow quadratically: at 1000 exes
one tick takes about 0.6% of one core with a 20 s cycle, plus at least 61 MiB of edges.

## 6. Interpretation (opinion, not measured fact)

- In this workload the shipped defaults predict almost nothing. Three independent defaults
  each cripple prediction: the 6 h window, decay=0.01/s with all-row decay, and the budget policy.
  With the budget policy alone, a typical steady-state machine plans 0 bytes.
- Even the thesis configuration loses to a plain decayed-frequency baseline under a budget
  (58% versus 75% cold coverage at 1 GiB). A 24-bucket hour-of-day prior reaches 87%. The pairwise
  Markov chain earns its keep on correlated sequences (B shortly after A), and only with count-like
  statistics and no pruning.
- Candidate directions to test next, in order of expected value per effort:
  1. defaults: half-life of about a week (or counts), a much longer `active_window` with a cap on edge count, `use_correlation = false`, and a cached-aware budget;
  2. drop score-0 maps and maps mapped by running processes from the plan (or check residency with `mincore`/`cachestat`);
  3. add a wall-clock time-of-day/week prior. `model_time` is not wall time, so timestamps are needed;
  4. learn how to combine the prior and Markov. The noisy-OR blends here never clearly beat the best single
     component per pattern, so the outputs are not calibrated;
  5. bias-corrected fading means;
  6. sparse edges (only pairs that co-occur);
  7. flatpak/snap path support.

## 7. Limits of this evidence

- **Everything is synthetic.** The patterns, their jitter and the session lengths were chosen by
  hand. The time-of-day prior's lead is partly built in, because daily apps launch at fixed times
  with ±5–45 min jitter. The decay=0.01 results depend on noise apps having short sessions. A real
  trace (for example, logged by `ProcfsScanner`) is needed before drawing product conclusions.
- There is no page-cache model. An app closed an hour ago is often still cached, which the "cold"
  metric ignores, and eviction caused by prefetching is not charged. Coverage is all-or-nothing per
  launch at tick granularity; it does not check whether the I/O finished before the app started.
- Each app's map set is constant across runs. The machine never suspends or reboots, so model time
  equals wall time and persistence/restore is not exercised. There is one user profile with 45 apps.
- Weekly patterns have only 12–15 scored launches per seed, and the habit-shift game has 8.
  Treat those cells as indicative only.
