# 0007. Prefetch only the parts of files that apps touch

Date: 2026-12-19
Status: Accepted
Pull request: #325

## The problem

preload prefetched every map whole. Apps map far more than they read when
they start. Chromium maps its 295 MiB binary and touched 126 MiB of it in our
tests. Reading the rest costs disk time, and it takes memory that the plan's
budget could have spent on another app, or that held your own cached files.

In the experiments, prefetching only the parts Chromium had touched (learned
there from one launch, by a cruder method) read 32% less (278 MiB instead of
409 MiB) and kept about 85% of the speedup: a cold launch took 674 ms,
against 611 ms with whole files and 1036 ms with no prefetch.

## What we decided

- **Learn what each app touched from its page table.** For every page of a
  process's address space, `/proc/<pid>/pagemap` has an entry whose top bit
  says the page is mapped in that process. For a file mapping, that means the
  process read the page, or the kernel mapped it next to one the process read.
  A page that is only in the page cache doesn't count. preload reads these
  entries for each file mapping, with plain reads and no `unsafe` code.
- **Record it in 64 KiB blocks.** When a process reads a file page, the kernel
  also maps the cached pages around it, 64 KiB by default ("fault-around").
  A finer grain would record the kernel's choice, not the app's. A 295 MiB map
  needs a 590-byte bitmap.
- **Sample, don't watch.** preload samples a process when it first sees it,
  then every `system.touched_scan_cycles` cycles (default 15, about 5
  minutes). It reads at most 8 MiB of pagemap entries per scan, which covers
  4 GiB of mappings; a process that doesn't fit waits for the next scan. A
  single map bigger than that is never sampled and stays prefetched whole.
- **Keep every block any sample saw.** Each sample adds to the map's blocks.
  Nothing is forgotten until the map itself is, for example when a package
  upgrade replaces the file.
- **Use the blocks everywhere a map's size mattered.** The planner charges the
  budget only for touched blocks and skips a map with none. The prefetcher
  reads only those blocks, still paced as in 0006. The hit rate from 0004
  counts only those blocks too. A map preload hasn't sampled yet is treated
  whole, as before.
- **Save them.** The state database gets a `touched` column (a migration adds
  it; older databases load with every map unsampled). Traces from 0005 move
  to version 2, which lists the blocks each sampled process touched. Version 1
  traces still replay.
- **Guard what is read back.** A saved bitmap or a trace line that claims
  blocks past the end of its map is rejected, so a damaged or hostile file
  can't make preload allocate without bound.

## Consequences

- The same memory budget covers more apps, and a prefetch reads less from
  disk and evicts less of your own cached data. We checked it with the real
  daemon: we trained it on "start Node, then Chromium" and then timed a cold
  Chromium launch 10 times per setting. preload needed 283 MiB of Chromium's
  files instead of 410 MiB (31% less). The median launch took 520 ms, against
  603 ms with whole maps and 678 ms with preload off. The earlier experiment
  had whole maps a little ahead, so read this as "no slower", not "faster".
- Sampling costs CPU. In that test, with a sample every 6 seconds, the daemon
  used about 12% more CPU time than without sampling. The default samples
  each app every 5 minutes.
- The hit rate means something new: the share of the touched blocks that was
  cached at launch, not of the whole maps. Numbers from before this change
  aren't comparable with numbers after it.
- The state database now records which parts of each file each user's apps
  read. Page access patterns are sensitive enough that Linux hides physical
  page numbers in pagemap from unprivileged readers, so the database has to
  be private. #322 made it readable only by its owner before this change.
- preload needs to be allowed to inspect a process to read its pagemap: the
  same user, or root. A per-user instance learns only that user's apps and
  prefetches other apps whole.
- A sample taken right after an app starts may miss parts it reads later.
  Later samples add them, but until then preload prefetches too little of
  that map.
- Blocks only accumulate. An app whose use changes over months will collect
  blocks it no longer reads. At worst that is the whole map, which is what
  preload read before.

## Other options

- **Ask the page cache instead (`cachestat`, `mincore`).** They say what is
  cached, not what an app used. On a busy machine much of a file is cached
  for other reasons, and the touched set could grow toward the whole file.
- **The `PAGEMAP_SCAN` ioctl.** It returns ranges instead of one entry per
  page, which would cut the cost of sampling. It needs a second `unsafe`
  wrapper, and the kernel documentation we checked doesn't say which kernel
  added it or what it needs to run. We can add it later behind the same
  interface if sampling costs too much.
- **eBPF.** The kernel's `filemap` tracepoints report every page fault on a
  file page, and `sched` tracepoints report every program start and exit.
  An eBPF program could record exactly what each app faults in, with no
  sampling, and see launches the moment they happen. But it needs root or the
  `CAP_BPF` and `CAP_PERFMON` capabilities, a BPF build step (Aya or
  libbpf-rs), and tracepoint fields that are not a stable kernel interface.
  It would load code into the kernel, a larger risk than reading `/proc`, and
  CI couldn't test it without privileges. It could become a second scanner
  later, if an experiment shows it beats sampling by enough to pay for that.
- **fanotify.** It reports which files a program opens or reads, not which
  parts of a mapping it touched. For compiled apps, mapped files were 97-100%
  of the startup reads in our experiments.
- **Forget blocks over time.** It would keep the touched set current, but it
  needs a rule for how fast to forget. Replay (0005) can tell us whether that
  helps before we add it.
