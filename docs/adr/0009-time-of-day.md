# 0009. Expect apps at the hours they usually start

Date: 2026-12-19
Status: Accepted
Pull request: #328

## The problem

preload predicts from the apps that run now. For each pair of apps it learns
how often one starts while the other runs (the Markov chains of the thesis).
That misses the most common pattern on a desktop: habits tied to the clock.
You open mail at 9, a chat app after lunch, a game on Saturday night. At 8:59
nothing that runs points to mail, so preload has no reason to load it. Right
after boot, when nothing runs yet, it has nothing to go on at all.

In a simulated 28-day desktop (45 apps, run through the real updater,
predictor and planner), the Markov chains alone loaded 4% of the apps before
they started with a 256 MiB budget, and 40% with 1 GiB. A predictor that only
knew how often each app starts in each hour of the day did better than both:
16% and 72%.

## What we decided

- **Count launches by the local hour of the week.** Each scan adds one to a
  count of scans for the current hour (0 is Monday 00:00 to 00:59, 167 is
  Sunday 23:00 to 23:59). When an app starts, its own count for that hour
  goes up by one. An app that is already running when preload first sees it
  is not counted: it may have started long before.
- **Divide one by the other.** An app's launches in an hour divided by the
  scans in that hour is the chance that it starts at a scan in that hour.
  preload computes it twice: once for the same hour of the week (sees weekly
  habits, has little data), and once for the same hour of every day (seven
  times the data, but blurs weekdays and weekends). The hours just before and
  after count half, so a habit at 9:55 one day and 10:05 the next still adds
  up.
- **Combine it with the Markov chains** the way preload already combines two
  chains: the app is needed if either says so, `1 - (1 - p_markov)(1 - p_hour)`.
- **Let old habits fade** with the model's half-life (one week by default),
  like everything else preload learns.
- **Read the hour from the system clock with jiff.** The scanner reports the
  hour as part of each scan, like it reports memory. jiff reads the time zone
  from `TZ` or `/etc/localtime`, so the hour follows the clock you see.
- **Keep `use_correlation` on.** It scales each chain by how often the two
  apps run together. Alone, the chains did better without it at 1 GiB (51%
  against 40%). Combined with the hours, correlation on is better at every
  budget we tried. The chains' numbers are much larger without it, and they
  then drown out the hours.
- **Make it a switch:** `model.use_time_of_day`, on by default.

## Consequences

Measured in the same simulation, 3 seeds, with the shipped planner:

| Budget | Markov alone | Markov and hours, correlation on | Markov and hours, correlation off |
|---|---:|---:|---:|
| 256 MiB | 4.3% | 14.1% | 1.7% |
| 1 GiB | 40.1% | 68.8% | 57.6% |
| Unlimited | 94.2% | 95.1% | 95.1% |

The hours alone, with no chains, did a little better at the smaller budgets
(16.0% and 71.8%) and worse with no limit (90.8%), where the chains find the
apps the hours miss. These are synthetic habits, and real ones will be
noisier. Record a trace of
your own use and replay it to check (see `GUIDE.md`).

- The state grows by one array of 168 numbers per app that has started at
  least once, and one for the scans: under 700 bytes each. A migration adds
  `exes.launches_by_hour` and `state.scans_by_hour`. A database from an older
  version loads with no counts and starts learning.
- Each scan fades every count, 168 per app. The simulator measured no change
  in update time (141 against 147 µs per scan with 45 apps).
- The trace format goes to version 3, which records the hour of each scan, so
  a replay sees the hours the daemon saw. Older traces still replay; without
  the hour, the time of day plays no part.
- The counts follow the clock, not the model's own time. Change the time zone
  and preload keeps its counts but files new scans under the new hours.
- An hour with only a few scans gives a rough estimate: one launch in the
  first five minutes of a new hour reads as a high chance. The estimate
  settles as scans add up.

## Other options

- **Hour of the day only (24 counts).** It did as well in the simulation, but
  it can't tell a Saturday habit from a weekday one. Keeping 168 counts gives
  both views from the same numbers.
- **Divide by days instead of counting scans.** The simulator's first version
  divided launches by the number of days. That counts the hours the machine
  was off as hours the app was not used. Counting scans only counts the time
  preload saw.
- **The hours alone, without the Markov chains.** In the simulation they did
  slightly better with a small budget, but the synthetic week repeats its
  habits more neatly than people do, and the chains catch what follows from
  what runs now: the debugger after the editor, whatever the hour. We keep
  both and can drop the chains later if replays of real traces say so.
- **A separate predictor.** The prior could run as its own predictor with
  its own scores. Folding it into the existing one keeps one place that turns
  evidence into a score, and the planner unchanged.
