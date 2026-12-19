# 0013. Update only the edges a scan can change

Date: 2026-12-19
Status: Accepted
Pull request: #334

## The problem

preload keeps an edge for each pair of apps in the active set: the apps seen
in the last `model.active_window`, a week by default since ADR 0002. With N
apps in the set that is N × (N − 1) / 2 edges, so 1000 apps make about half
a million.

Each scan visited every edge three times: once to make sure it existed, once
to add running time to it, and once to move it to the pair's current state.
We timed this with 40 apps running and the rest of the set seen during the
week:

| Apps in the active set | Model update per scan |
|---:|---:|
| 300 | 4.5 ms |
| 1000 | 174 ms |

A scan runs every 20 seconds, so 1000 apps cost almost 1% of a core for
the update alone.

## What we decided

Visit only the edges a scan can change. After every scan, each edge is in
the state its two apps were in. An edge moves only when one of its apps
starts or stops, and it gains running time only when both run. So a scan
now:

- removes the edges of apps that left the active set,
- creates or moves the edges of apps that joined the set, started or
  stopped, one pass over the active set for each such app,
- adds running time to the edges between pairs of running apps.

After a restart, every app in the active set counts as having just joined.
The first scan then visits every pair once, as before. That creates the
edges a longer `active_window` brings back and fixes any edge a database
saved in an odd state.

The model is the same as before, bit for bit. A state-machine test runs
random scans, restarts with a new active window, and apps whose files
disappear. After every step it checks that the edges, apps and active set
equal those of the old update, which visits every pair.

## Consequences

| Apps in the active set | Before | After |
|---:|---:|---:|
| 300 | 4.5 ms | 0.26 ms |
| 1000 | 174 ms | 1.5 ms |
| 2000 | not measured | 3.3 ms |

- The cost now grows with the number of apps that change per scan times the
  size of the set, plus the square of the number of running apps.
- Prediction still visits every edge, because every edge votes on what to
  load next: 44 ms per scan at 1000 apps. Changing that means changing the
  model, which needs real usage traces (ADR 0005) to judge.
- Saving the model is now the largest cost. It writes every edge as a row
  that holds both apps' paths: at 1000 apps a save takes 19 seconds and the
  database grows to 200 MiB. That is the next thing to fix.

## Other options

- **Fewer edges**, for example only between apps that have run together.
  That would cut prediction and storage too, but it changes what preload
  predicts. We want real traces before we change the model.
- **A shorter default active window.** ADR 0002 chose a week so that preload
  remembers weekly habits.
