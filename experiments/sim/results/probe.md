### Probe: one Markov edge (A = daily app, B = always-off) through `MarkovEdge::update_state`

Sequence per day: A starts at 09:00, stops at 17:00 (Neither -> AOnly -> Neither). Shown: transition_prob row for `Neither` (index 0) and P(A starts within one 20s cycle | Neither) = (1-exp(-20/tt[Neither])) * (tp[Neither][AOnly] + tp[Neither][Both]) as computed by MarkovPredictor::p_needed.

| decay | after day | tp[Neither] row | tt[Neither] s | tp[AOnly] row | P(A starts next cycle \| Neither) |
|---|---:|---|---:|---|---:|
| 0.01/s (default) | 1 | [0.000, 0.000, 0.000, 0.000] | 32400 | [1.000, 0.000, 0.000, 0.000] | 0.00e0 |
| 0.01/s (default) | 3 | [0.000, 0.000, 0.000, 0.000] | 57600 | [1.000, 0.000, 0.000, 0.000] | 0.00e0 |
| 0.01/s (default) | 7 | [0.000, 0.000, 0.000, 0.000] | 57600 | [1.000, 0.000, 0.000, 0.000] | 0.00e0 |
| hl=168h | 1 | [0.000, 0.035, 0.000, 0.000] | 1181 | [0.032, 0.000, 0.000, 0.000] | 5.92e-4 |
| hl=168h | 3 | [0.000, 0.147, 0.000, 0.000] | 11318 | [0.089, 0.000, 0.000, 0.000] | 2.59e-4 |
| hl=168h | 7 | [0.000, 0.313, 0.000, 0.000] | 26454 | [0.172, 0.000, 0.000, 0.000] | 2.37e-4 |

With the default decay (half-life ln2/0.01 = 69 s) the Neither->AOnly probability learned at 09:00 is overwritten 8 h later when the edge leaves AOnly: update_state decays *every* row, not just the row of the state being left (domain/markov.rs:82-90), and with a 69 s half-life an 8 h dwell makes the mixing factor ~0.
