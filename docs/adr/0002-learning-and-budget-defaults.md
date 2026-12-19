# 0002. Learning and memory budget defaults for today's desktops

Date: 2026-12-19
Status: Accepted
Pull requests: #308, #309, #310

## The problem

Three settings stopped preload from doing anything useful on a desktop that
had been running for a while.

- **The memory budget used free memory.** The budget was 50% of `MemFree`
  minus 10% of total memory. Linux fills free memory with page cache it can
  drop at any time, so `MemFree` is small on a busy machine. On a 16 GiB
  machine we measured 2.8 GiB free, and the budget came out at 0. preload
  prefetched nothing.
- **The planner prefetched apps it didn't predict.** It filled the budget with
  every map it knew, including maps with a predicted chance of 0. With a big
  budget, every plan held all 1,056 known maps (1 GiB).
- **The model forgot almost at once.** The default decay halved what the
  model had learned every 69 seconds; the thesis uses one week. And the model
  dropped what it knew about any app unused for 6 hours, so an app you open
  once a day was never learned.

## What we decided

- Size the budget from `MemAvailable`, the kernel's estimate of the memory
  that can be used without swapping. New defaults: `memavailable = 50`,
  `memtotal = -10`, `memfree = 0`, `memcached = 0`. On kernels before 3.14,
  which lack `MemAvailable`, preload uses `MemFree`.
- Plan only maps whose predicted score is above 0.
- Default to a one-week half-life, as in the thesis, and keep an app's
  statistics until it has gone unused for a week.

## Consequences

- In a 28-day synthetic replay with a 1 GiB budget, the plan held 40-58% of
  the bytes each app needed at launch (counting only files no running app
  already had open), up from 5%.
- The 16 GiB machine above had 15.4 GiB available, so its budget is now about
  6 GiB (50% of 15.4 GiB minus 1.6 GiB) instead of 0.
- The cost of the model grows with the square of the number of apps used in
  the last week. With 200 apps it took about 3 ms per cycle.
- A config that sets `memfree` keeps working, but its weight now adds to
  `memavailable = 50` unless it also sets `memavailable`.

## Other options

- **Keep the 6-hour window and remember old statistics elsewhere.** This adds
  a second store for little gain once the window is a week.
- **Keep `MemFree` and drop the negative weight.** The budget would still
  shrink to a fraction of the usable memory once the page cache fills it,
  which is the normal state of a desktop.
