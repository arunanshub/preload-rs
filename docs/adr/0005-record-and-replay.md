# 0005. Record real usage and replay it through the model

Date: 2026-12-19
Status: Accepted
Pull request: #319

## The problem

0004 tells you how well preload did on your machine today. It can't tell you
whether a different setting would have done better, because you can't live
the same day twice. Our earlier tuning used a simulator with made-up users,
and its results partly reflected how we wrote those users.

## What we decided

- `preload --record FILE` saves every scan to a trace file while the daemon
  runs normally.
- `preload --replay FILE` reads a trace and runs the real admission, model,
  predictor and planner over it, then logs the hit rate. It starts from an
  empty model, reads no saved state and prefetches nothing, so you can run
  the same trace with two configs and compare them.
- During a replay, preload scores each launch against the last plan: a byte
  counts as in memory only if the plan included it. That measures the
  prediction and the plan alone, without the pages the kernel would have kept
  cached anyway.
- The trace is JSON lines. A scan lists every map of every process, but a
  process's maps rarely change, so each distinct set of maps is written once
  with an id, and each scan names the sets by id. Each start of the daemon
  appends a new segment with its own ids, so one file can hold many runs.
- The trace lists every program you ran, so preload creates it readable only
  by its owner (mode 0600).
- If a write fails, preload stops recording and keeps running. Each scan goes
  out in one write, a new segment always starts on a new line, and read
  errors give the line number, so you can repair a cut-off trace by deleting
  that line.

## Consequences

- We can tune settings on real usage, and a bug report can come with a trace
  that reproduces it.
- A replay's hit rate is not the daemon's hit rate. The daemon also gets
  credit for pages that were already cached; a replay doesn't.
- A trace is private data. Anyone you send one to learns which programs you
  ran and when.
- The trace format is now a file format we have to keep reading. The header
  carries a version number for that.

## Other options

- **Replay from the saved state.** The state database keeps only the model's
  summary, not the order of events, so it can't be replayed.
- **Keep improving the simulator.** It's still useful for patterns you can't
  record, but it can't tell you how real people use their machines.
- **A binary format.** It would be smaller, but you couldn't read or repair it
  with a text editor, and JSON lines are easy to append to.
