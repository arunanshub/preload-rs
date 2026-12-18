### Planner budget per memory state (GreedyPrefetchPlanner::plan budget_bytes)

| memory state | preload-rs default (-10, 50, 0) | thesis default (-10, 100, 30) |
|---|---:|---:|
| fresh boot: 16 GiB, 12 GiB free, 2 GiB cached | 4506 MiB | 11264 MiB |
| steady state: 16 GiB, 1 GiB free, 10 GiB cached | 0 MiB | 3072 MiB |
| full cache: 16 GiB, 300 MiB free, 12 GiB cached | 0 MiB | 3686 MiB |
| 8 GiB laptop: 400 MiB free, 4 GiB cached | 0 MiB | 1229 MiB |
| 64 GiB workstation: 8 GiB free, 40 GiB cached | 0 MiB | 13926 MiB |
