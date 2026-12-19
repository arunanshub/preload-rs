# Architecture decision records

Each file here records one decision, or a few closely related ones: what
problem we had, what we chose, what it costs, and what else we tried. Read
them to learn why preload-rs works the way it does before you change it.

## Words used in these records

- **Page cache**: the memory where Linux keeps parts of files it has read, so
  the next read doesn't touch the disk. preload's job is to get an app's
  files into it before you start the app.
- **Map**: one file region a running program has mapped into its memory, such
  as its executable or a shared library. preload reads them from
  `/proc/<pid>/maps`.
- **Scan** and **cycle**: every cycle (20 seconds by default) preload scans
  the running programs, updates its model, and prefetches.
- **Model**: what preload has learned about which apps you run and in what
  order. It predicts which apps you'll start next.
- **Plan**: the maps preload decides to load in one cycle, ranked by
  prediction and capped by a memory budget.
- **Prefetch**: asking the kernel to read a file region into the page cache
  ahead of time, with `posix_fadvise(POSIX_FADV_WILLNEED)`.

## Records

| No. | Decision | Pull requests |
|---|---|---|
| [0001](0001-engine-domain-model.md) | Engine domain model and orchestration | |
| [0002](0002-learning-and-budget-defaults.md) | Learning and memory budget defaults for today's desktops | #308, #309, #310 |
| [0003](0003-mutation-testing.md) | Judge tests with mutation testing | #314 to #317 |
| [0004](0004-measure-hit-rate.md) | Measure how much of each app is in memory when it starts | #318 |
| [0005](0005-record-and-replay.md) | Record real usage and replay it through the model | #319 |
| [0006](0006-paced-prefetch.md) | Read prefetched files at a steady pace | #320 |
| [0007](0007-touched-ranges.md) | Prefetch only the parts of files that apps touch | #325 |
| [0008](0008-restart-restores-the-model.md) | A restart carries on with the same model | #327 |
| [0009](0009-time-of-day.md) | Expect apps at the hours they usually start | #328 |
| [0010](0010-app-identity.md) | Know which app a process is, inside a sandbox or an interpreter | #330 |
| [0011](0011-fuzzing.md) | Fuzz the code that reads untrusted input | #331 |
| [0012](0012-systemd-service.md) | Ship a systemd unit that does not starve preload | #333 |
| [0013](0013-update-only-changed-edges.md) | Update only the edges a scan can change | #334 |
| [0014](0014-edge-rows.md) | Save each app's edges in one row | #335 |

## Adding a record

Copy the sections of a recent record (The problem, What we decided,
Consequences, Other options) and give it the next number. Write for someone
who knows Linux a little but has never seen this code: short sentences, plain
words, and a measurement wherever you have one. A pull request that changes
how preload behaves adds or updates a record.
