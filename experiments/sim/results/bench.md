### CPU per tick vs. number of tracked exes (all exes active; thread CPU time)

Each exe launches ~24x/day for ~30 min, so all are seen within a few hours; active_window=∞ so edges = n(n-1)/2. Measured over ticks after the first 2 h.

| exes | edges | maps | updater ms/tick | predict ms/call corr=on | predict ms/call corr=off | edge memory (lower bound) |
|---:|---:|---:|---:|---:|---:|---:|
| 50 | 1225 | 436 | 0.41 | 0.14 | 0.12 | 0.2 MiB |
| 200 | 19900 | 1465 | 3.01 | 1.43 | 1.31 | 2.9 MiB |
| 1000 | 418155 | 6412 | 94.54 | 31.38 | 29.24 | 61.0 MiB |
