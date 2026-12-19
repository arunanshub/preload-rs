# 0014. Save each app's edges in one row

Date: 2026-12-19
Status: Accepted
Pull request: #335

## The problem

With the update fixed (ADR 0013), saving became preload's largest cost. A
save rewrote every edge as a row of its own, and each row held the full
paths of both apps. We timed it with the same workload as ADR 0013:

| Apps in the active set | Save | On disk | Peak memory |
|---:|---:|---:|---:|
| 300 | 1.7 s | 19 MiB | 31 MiB |
| 1000 | 19 s | 202 MiB | 290 MiB |
| 2000 | 88 s | 826 MiB | 1.1 GiB |

The run loop does nothing else while it saves, once an hour and at
shutdown. systemd kills a service that takes more than 90 seconds to stop.

Almost all the time went into the edge rows: 21 of the 22 seconds at 1000
apps, about 43 µs a row. The disk use was doubled by SQLite's write-ahead
log, which keeps its largest size for reuse.

## What we decided

- **One row per app.** The new `exe_edges` table holds a row for each app
  with its edges to the apps after it in the list. A save numbers the apps,
  and each edge is the other app's number followed by the edge's fields, in
  a fixed little-endian layout (`MarkovEdge::to_bytes`). The paths are kept
  once, in the `exes` table.
- **Snapshots name an edge's apps by their position** in the snapshot's list
  of apps, not by path. That saves two path copies per edge during a save.
- **Empty the write-ahead log after each save**, with
  `PRAGMA wal_checkpoint(TRUNCATE)`. SQLite's documentation says this copies
  the log into the database and truncates it to zero bytes.
- **Older databases still load.** Their edges stay in the old `markovs`
  table until the next save moves them to `exe_edges` and empties it.
- A row that does not decode is dropped, and its edges are rebuilt as the
  apps run again. A new fuzz target, `edge_row`, checks that any row decodes
  to edges that save back to the same bytes, or to nothing.

## Consequences

| Apps in the active set | Save | On disk | Peak memory |
|---:|---:|---:|---:|
| 300 | 0.15 s | 6.2 MiB | 27 MiB |
| 1000 | 0.9 s | 65 MiB | 254 MiB |
| 2000 | 3.3 s | 257 MiB | 963 MiB |

- Each edge takes 133 bytes on disk, and there are N × (N − 1) / 2 of them.
  Storage still grows with the square of the number of apps. Only fewer
  edges would change that, which changes the model (ADR 0013).
- Peak memory barely moved. It is the model plus a snapshot of it during a
  save, and both hold every edge. Writing the edges straight from the model
  would avoid the copy, but needs a repository that reads the model instead
  of a snapshot.
- The rows that link apps to their files cost the same 40 µs each: about
  0.7 s for 300 apps with 60 files each. They grow with the number of apps,
  not its square, so we left them as they are.
- An older version of preload does not start with a database this version
  has opened: sqlx refuses a database with a migration it does not know.
  That was already true of every earlier migration.

## Other options

- **Insert many edge rows per statement.** It cuts the time per row, but
  keeps the paths in every row and the size on disk.
- **Save only the edges that changed.** Every app that starts or stops
  changes all its edges, so most of them change within an hour.
- **Compress the rows.** It would need a new dependency for a size that
  only fewer edges can really fix.
