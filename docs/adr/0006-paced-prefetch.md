# 0006. Read prefetched files at a steady pace

Date: 2026-12-19
Status: Accepted
Pull request: #320

## The problem

preload asked the kernel to read a whole plan at once. That works when the
machine is idle, but you may start an app at the same moment, and then the
prefetch and the app compete for the disk.

We measured it on a test VM. A cold Chromium launch took 982 ms. With a
560 MB prefetch of other apps' files starting at the same moment, it took
1336 ms, 36% slower. preload made the launch it exists to speed up slower.

## What we decided

- Read at a steady rate instead of all at once. `system.prefetch_rate` sets
  the rate in MiB/s. The default is 20, and 0 turns pacing off.
- preload asks the kernel to read 2 MiB at a time and waits as needed to
  keep to the rate. All prefetch workers share one rate, so running several
  in parallel doesn't raise it.
- Each 2 MiB step counts only the bytes that aren't cached yet, as
  `cachestat` (0004) reports them. Asking for cached pages reads nothing, so
  it shouldn't use up the rate. Without `cachestat`, every byte counts.
- A plan may start reads for one cycle at most. Maps not reached by then are
  counted as `deferred` in the prefetch report and left to the next plan,
  which ranks maps with a fresher prediction. This also keeps a long
  prefetch from delaying the next scan.

## Consequences

- With the same 560 MB prefetch paced at 20 MB/s, Chromium launched in
  938 ms, the same as with no prefetch within noise.
- A large plan now takes longer to load. At 20 MiB/s, one 20-second cycle
  reads at most about 400 MiB that wasn't cached. An app you start soon after
  boot may find only part of its files loaded.
- On kernels before 6.5, preload can't tell which bytes are cached, so cached
  pages use up the rate too. Each cycle then covers at most about 400 MiB of
  the top of the plan, cached or not.
- 20 MiB/s is a guess that worked on one machine. A fast NVMe drive could
  take more; a slow SD card might need less. Replay (0005) can't test it,
  because it doesn't read from disk.

## Other options

- **Lower I/O priority (`ionice -c3`, the idle class).** It made no
  difference on our test VM: 1306 ms with the `none` scheduler and 1291 ms
  with `mq-deadline`. A priority helps only if the disk's I/O scheduler acts
  on it, and preload doesn't choose the scheduler.
- **Pause when the disk is busy, using pressure stall information (PSI).**
  PSI's shortest average covers 10 seconds, and triggers on our VM refused
  windows under 2 seconds. A launch takes about one second, so PSI noticed it
  too late: 1415 ms.
- **Limit preload with the cgroup I/O controller (`io.max`).** We didn't try
  it. It needs preload in its own cgroup with the I/O controller turned on,
  which preload can't count on.
