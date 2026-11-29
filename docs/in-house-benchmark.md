# In-house benchmark: Kraai and Codex

Run on 2026-11-26 with Kraai at `cb0bbf8b` and Codex 0.171.0. Both used
`particle-ai/particle-1` at its default reasoning effort, five attempts per
task, on `dependency-waves`, `event-stream`, `journal-recovery`,
`repository-repair`, `transactional-recovery` and `window-reassembly`. Codex
used [`codex-api-key.toml`](../evals/harnesses/codex-api-key.toml) with
`base_url` set to the same provider. Cost is an estimate at OpenRouter prices
($0.07/M input, $0.03/M cached input, $0.50/M output).

## Results

Means per attempt:

| | Kraai | Codex 0.171.0 |
|---|---|---|
| Attempts passed | 24 of 30 | 30 of 30 |
| Tokens | 146k | 204k |
| Uncached input | 18.0k | 9.6k |
| Cached input | 119k | 183k |
| Output | 4.4k | 4.6k |
| Reasoning | 4.6k | 7.3k |
| Requests | 12.0 | 10.0 |
| Estimated cost | $0.0094 | $0.0121 |

Kraai makes two more requests per attempt than Codex but sends far less cached
context with each one, which is where almost all of the token gap comes from.
It sends about twice as much uncached input, so the cost gap is smaller than
the token gap.

Kraai's failed attempts are short, which pulls its means down. Counting only
passed attempts, Kraai uses 170k tokens and $0.0107 per attempt, 17% fewer
tokens and 12% lower cost than Codex.

| Task | Kraai passed | Kraai tokens | Codex passed | Codex tokens |
|---|---|---|---|---|
| `dependency-waves` | 3 of 5 | 55k | 5 of 5 | 131k |
| `event-stream` | 3 of 5 | 266k | 5 of 5 | 228k |
| `journal-recovery` | 4 of 5 | 117k | 5 of 5 | 210k |
| `repository-repair` | 5 of 5 | 147k | 5 of 5 | 178k |
| `transactional-recovery` | 5 of 5 | 236k | 5 of 5 | 384k |
| `window-reassembly` | 4 of 5 | 55k | 5 of 5 | 91k |

Tokens are means per attempt. `event-stream` is the only task where Kraai used
more than Codex.

## Failures

In all six of Kraai's failed attempts, the model stopped partway through the
task and Kraai submitted unfinished code. In two of them it stopped after two
or three requests, while still reading the workspace. In the other four it
stopped before finishing its changes, either with an empty reply or by saying
what it would do next, such as "I'll write the full file again", without doing
it. The model stopped the same way in at least three passed attempts, after its
code already passed the hidden tests.

Codex finished every attempt. Its system prompt tells the model to keep going
until the task is solved. Kraai's doesn't, since you can tell the model to keep
going when it stops early.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
tokens, requests and estimated cost.
