# 0004. Measure how much of each app is in memory when it starts

Date: 2026-12-19
Status: Accepted
Pull request: #318

## The problem

preload had no way to tell whether its prefetching helped. Every setting in
0002 was tuned on a simulator. To tune on real machines, the daemon needs a
number that goes up when it does its job.

The job is to have an app's files in the page cache before you start it. So
the number we want is: when an app started, how much of its files was
already in memory?

## What we decided

- After each prefetch, preload asks the kernel how much of each map of every
  app that is not running is in the page cache, and keeps that sample.
- When the next scan finds one of those apps running, preload scores the
  launch from the sample: the bytes of the maps it knew for the app, and how
  many of them were in memory. It logs each launch as "app started", and
  SIGUSR1 logs the totals since the daemon started.
- An app preload has never seen before has no sample and is not scored.
- It asks with the `cachestat(2)` system call (Linux 6.5 and later), which
  reports how many pages of a byte range of a file are cached. No Rust
  library offered it (rustix 1.1.6 lists it as not implemented; nix and libc
  lack it), so a small crate, `crates/cachestat`, makes the raw call. It holds
  the only `unsafe` code in the workspace, with its safety argument written
  beside it. Every other crate forbids `unsafe`.
- On kernels without `cachestat`, or where a seccomp filter blocks it, preload
  stops measuring and logs one warning. `system.measure_hit_rate = false`
  turns it off.

## Consequences

- Each launch now has a hit rate, and 0005 builds on it to compare settings
  on recorded usage.
- In the experiments a sample cost about 5 ms per cycle.
- The sample is taken just after a prefetch, up to one cycle before the
  launch. Pages the kernel drops in between still count as hits.
- The number counts bytes in memory, not seconds saved. It also credits
  pages that were cached for other reasons, such as a library another app
  had loaded.
- Machines on kernels older than 6.5 get no measurement.

## Other options

- **`mincore(2)`.** It reports which pages of a memory range are cached, but
  only for memory the caller has mapped, so preload would have to map every
  file it checks.
- **Time each launch.** Launch time depends on much more than the page cache
  (CPU, the app's own startup work), and preload can't see when an app
  finishes starting.
- **eBPF to watch page-cache events.** It would be exact, but it needs root
  or BPF capabilities and a BPF build step. We'd reconsider it if preload
  adopts eBPF to scan processes too.
