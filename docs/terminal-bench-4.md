# Terminal-Bench 4: Kraai and Codex

Kraai ran on 2026-10-04 with `gpt-6-astra` at low reasoning effort, two trials
per task. The Codex numbers come from Codex 0.151.0's
[published leaderboard run](https://hub.harborframework.com/jobs/a538f69d-7756-444a-9dfe-43a0ab10b3a8)
with the same model and effort, five trials per task, filtered to the same
tasks. Cost is an estimate at API prices ($10/M input, $1/M cached input, $50/M
output).

The 20 tasks are the ones Codex finds easiest. Codex passes 94 of 100 trials on
them but only 167 of 330 (51%) across all 66 tasks, so these results say
nothing about the hard half of the benchmark.

## Results

Means per trial:

| | Kraai | Codex 0.151.0 |
|---|---|---|
| Trials passed | 36 of 40 | 94 of 100 |
| Input tokens | 486k | 1.63M |
| Uncached input | 42k | 75k |
| Cached input | 444k | 1.55M |
| Output, with reasoning | 6.7k | 13.2k |
| Estimated cost | $1.20 | $2.96 |

Kraai uses fewer input tokens than Codex on every task. Cached input is the
biggest part of Codex's cost, $1.55 of its $2.96, against $0.44 for Kraai.
Kraai also writes about half as much output.

The gap in pass rate is within the margin of error. With 40 trials, the 95%
interval for Kraai's 90% runs from about 77% to 96%, which includes Codex's
94%.

| Task | Kraai passed | Kraai input | Codex passed | Codex input |
|---|---|---|---|---|
| `cad-model` | 2 of 2 | 26k | 5 of 5 | 261k |
| `coq-block-bound` | 1 of 2 | 381k | 4 of 5 | 1.08M |
| `embedding-drift-monitor` | 1 of 2 | 73k | 4 of 5 | 511k |
| `fin-saccr-rwa` | 2 of 2 | 76k | 5 of 5 | 1.73M |
| `formal-crypto` | 2 of 2 | 1.21M | 5 of 5 | 3.15M |
| `freecad-platform-drawing` | 2 of 2 | 51k | 5 of 5 | 491k |
| `heat-pump-warranty` | 2 of 2 | 639k | 5 of 5 | 2.42M |
| `interleaved-vigenere` | 2 of 2 | 109k | 3 of 5 | 661k |
| `kv-live-surgery` | 2 of 2 | 1.77M | 4 of 5 | 2.44M |
| `layout-config-recreation2` | 2 of 2 | 435k | 5 of 5 | 1.32M |
| `mvcc-lsm-compaction` | 2 of 2 | 31k | 5 of 5 | 363k |
| `nextjs-performance` | 2 of 2 | 140k | 5 of 5 | 2.24M |
| `pretrain-shard-corruption` | 2 of 2 | 1.25M | 5 of 5 | 2.35M |
| `risk-scorer-replay` | 2 of 2 | 525k | 5 of 5 | 909k |
| `satb-audio-transcription` | 1 of 2 | 467k | 5 of 5 | 1.58M |
| `shadow-relay` | 2 of 2 | 131k | 5 of 5 | 462k |
| `sound-change-cascade` | 2 of 2 | 323k | 5 of 5 | 840k |
| `uefi-bootkit` | 2 of 2 | 1.77M | 5 of 5 | 8.55M |
| `vpp-loss-divergence` | 2 of 2 | 245k | 5 of 5 | 932k |
| `wal-recovery-ordering` | 1 of 2 | 50k | 4 of 5 | 286k |

Input tokens are means per trial and include cache reads.

## Failures

In all four of Kraai's failed trials, the model finished and reported the task
done, but its work failed the hidden tests. It failed one test each on
`coq-block-bound`, `embedding-drift-monitor` and `wal-recovery-ordering`, and
12 of 40 on `satb-audio-transcription`. Codex also failed trials on
`coq-block-bound`, `embedding-drift-monitor` and `wal-recovery-ordering`, plus
`interleaved-vigenere` and `kv-live-surgery`.

## Data

[`terminal-bench-4.json`](terminal-bench-4.json) has each trial's result,
tokens and estimated cost.
