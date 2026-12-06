# In-house benchmark: Kraai, Codex, Claude Code, Pi and OpenCode

Run with Kraai at `ab066fbc` through its OpenAI Responses provider, Codex
0.172.0, Claude Code 2.1.336, Pi 1.7.0 and OpenCode 2.4.1. All five used
`gpt-6.2-sol` at medium reasoning effort, five attempts per task, on
`dependency-waves`, `event-stream`, `journal-recovery`, `repository-repair`,
`transactional-recovery` and `window-reassembly`. `warehouse-ledger` is left
out because it caps the model's context window, which only Kraai supports. Cost
is an estimate at gpt-6.2-sol's list prices ($2/M input, $0.10/M cached input,
$10/M output).

## Results

Means per attempt:

| | Kraai | Codex 0.172.0 | Claude Code 2.1.336 | Pi 1.7.0 | OpenCode 2.4.1 |
|---|---|---|---|---|---|
| Attempts passed | 30 of 30 | 30 of 30 | 30 of 30 | 30 of 30 | 30 of 30 |
| Tokens | 25.4k | 106k | 144k | 33.7k | 77.8k |
| Uncached input | 17.7k | 20.3k | 22.3k | 9.3k | 15.6k |
| Cached input | 5.9k | 83.0k | 119k | 22.4k | 60.1k |
| Output | 1.9k | 2.3k | 2.5k | 2.0k | 2.1k |
| Requests | 5.5 | 6.5 | 10.4 | 6.8 | 7.5 |
| Time | 45s | 57s | 99s | 50s | 55s |
| Estimated cost | $0.054 | $0.072 | $0.082 | $0.041 | $0.059 |

Output includes reasoning.

Kraai's first request is about 1.6k tokens and Pi's is 1.7k. OpenCode's is
6.8k, Codex's 12.3k and Claude Code's 11.1k, almost all of it system prompt and
tool definitions, and every later request carries it again. That is most of the
token gap. Claude Code also makes the most requests, because its Edit tool
replaces one string at a time: it averaged 5.7 Edit calls and 5.5 Read calls
per attempt.

Kraai used the fewest tokens, but Pi was the cheapest. Most of the other
agents' tokens are cached input, which costs a twentieth of uncached input, and
Kraai got far fewer cache hits. 70% of its requests after the first got no
cached tokens, against 11% for Pi, 5% for Codex and OpenCode, and 4% for Claude
Code. So Kraai paid full price for 17.7k input tokens per attempt, where Pi paid
it for 9.3k. We haven't found the cause yet.

| Task | Kraai | Codex | Claude Code | Pi | OpenCode |
|---|---|---|---|---|---|
| `dependency-waves` | 22k | 111k | 128k | 24k | 77k |
| `event-stream` | 19k | 91k | 122k | 23k | 74k |
| `journal-recovery` | 24k | 93k | 118k | 28k | 64k |
| `repository-repair` | 28k | 100k | 154k | 32k | 77k |
| `transactional-recovery` | 39k | 131k | 230k | 37k | 93k |
| `window-reassembly` | 20k | 108k | 114k | 58k | 81k |

Tokens are means per attempt. Three of Pi's `window-reassembly` attempts used
about 82k tokens and the other two 22k.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
tokens, requests and estimated cost.
