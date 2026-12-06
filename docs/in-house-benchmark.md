# In-house benchmark: Kraai, Codex and Claude Code

Run with Kraai at `ab066fbc` through its OpenAI Responses provider, Codex 0.172.0
and Claude Code 2.1.336. All three used `gpt-6.2-sol` at medium reasoning
effort, five attempts per task, on `dependency-waves`, `event-stream`,
`journal-recovery`, `repository-repair`, `transactional-recovery` and
`window-reassembly`. `warehouse-ledger` is left out because it caps the model's
context window, which only Kraai supports. Cost is an estimate at gpt-6.2-sol's
list prices ($2/M input, $0.10/M cached input, $10/M output).

## Results

Means per attempt:

| | Kraai | Codex 0.172.0 | Claude Code 2.1.336 |
|---|---|---|---|
| Attempts passed | 30 of 30 | 30 of 30 | 30 of 30 |
| Tokens | 25.4k | 106k | 144k |
| Uncached input | 17.7k | 20.3k | 22.3k |
| Cached input | 5.9k | 83.0k | 119k |
| Output | 1.9k | 2.3k | 2.5k |
| Requests | 5.5 | 6.5 | 10.4 |
| Time | 45s | 57s | 99s |
| Estimated cost | $0.054 | $0.072 | $0.082 |

Output includes reasoning.

Kraai's first request is about 1.6k tokens. Codex's is 12.3k and Claude Code's
is 11.1k, almost all of it system prompt and tool definitions, and every later
request carries it again. That is most of the token gap. Claude Code also makes
the most requests, because its Edit tool replaces one string at a time: it
averaged 5.7 Edit calls and 5.5 Read calls per attempt.

The cost gap is smaller than the token gap because most of Codex's and Claude
Code's tokens are cached input, which costs a twentieth of uncached input.
Kraai also got far fewer cache hits. 70% of its requests after the first got no
cached tokens, against 5% for Codex and 4% for Claude Code. We haven't found
the cause yet. With Codex's hit rate, Kraai's cost would be lower.

| Task | Kraai | Codex | Claude Code |
|---|---|---|---|
| `dependency-waves` | 22k | 111k | 128k |
| `event-stream` | 19k | 91k | 122k |
| `journal-recovery` | 24k | 93k | 118k |
| `repository-repair` | 28k | 100k | 154k |
| `transactional-recovery` | 39k | 131k | 230k |
| `window-reassembly` | 20k | 108k | 114k |

Tokens are means per attempt.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
tokens, requests and estimated cost.
