# 0008. A restart carries on with the same model

Date: 2026-12-19
Status: Accepted
Pull request: #327

## The problem

preload stops at every shutdown, and a package upgrade restarts it while you
work. When it starts again it loads the model from the state database. It
should then learn exactly what it would have learned had it never stopped.
It didn't, in three ways.

- **Edge clocks were reset.** For each pair of apps, preload keeps a small
  record (an edge) of how the pair moves between "neither runs", "only one
  runs" and "both run". Each move it sees counts for more the longer the pair
  had stayed put before it. Loading reset that "time since the last move" to
  zero. So the first launch after a boot counted for almost nothing. With the
  default one-week half-life, an app opened 10 minutes after boot counted
  about 24 times less than it would have if preload had remembered that the
  pair last moved 4 hours before shutdown. (preload counts only the time it
  runs, so the hours the machine was off don't add to that.) Those launches
  right after boot are the ones preload exists to speed up.
- **Running apps and edge states were forgotten.** Every edge restarted as
  "neither runs", and every app as not running. If you kept your apps open
  through the restart, the next scan recorded each pair starting up again: a
  move that never happened. The active set (the apps seen in the last
  `model.active_window`, 7 days by default) was rebuilt as if each app had
  been seen at the moment of loading. That kept apps and their edges in the
  model longer than the window allows.
- **An edge's two ends could swap.** An edge stores its numbers from the point
  of view of one app, A, chosen by an internal id. Ids are handed out again on
  every load, in the order the database returns the apps. SQL promises no
  order unless you ask for one, so the same edge could come back with A and B
  swapped and every "only A" number read as "only B". SQLite happens to
  return rows in the order they were written, so this hasn't caused harm yet.

## What we decided

- **Save what a restart needs.** A migration adds a `running` column to
  `exes`, and `state`, `last_change_time` and `state_last_left` to `markovs`.
- **Rebuild the active set from when each app was last seen,** not from the
  moment of loading.
- **Check each edge's ends on load.** If the app saved as A got the larger id,
  preload swaps the edge's "only A" and "only B" numbers to match.
- **Test the promise directly.** One test runs a script of scans straight
  through, and again with a save and reload in the middle, and checks that
  both runs learned the same model. A property test saves random models,
  shuffles the order the apps come back in, and checks that loading rebuilds
  the same model.

## Consequences

- After a reboot, the apps that were running at shutdown show as stopped at
  the first scan. That is a real "stopped" move, and the model records it.
  Before, it was lost.
- A database from an older version still loads. Its edges have no saved
  state or clocks, so they start as they did before: in the state their apps
  were saved in (none, in an old database) and with their clocks at the
  moment of loading. The next save stores the real values.
- The model lost a field it never read (`Exe::change_time`).

## Other options

- **Save the state but not the clocks.** That fixes the made-up moves but
  keeps the main problem: the first launch after boot would still count for
  almost nothing.
- **Load the apps in the order they were saved instead of checking each
  edge.** `ORDER BY rowid` would do that, and today it would match the order
  the ids were first handed out in. But it ties the edges to how the save and
  the id store happen to order things. Checking each edge holds whatever the
  order.
