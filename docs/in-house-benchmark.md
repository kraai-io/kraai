# In-house benchmark: Kraai, Codex and Claude Code

Run with Kraai at `0000c8ed`, Codex 0.172.0 and Claude Code 2.1.336. All three
used `gpt-6.2-sol` at medium reasoning effort, five attempts per task, on
`dependency-waves`, `event-stream`, `journal-recovery`, `repository-repair`,
`transactional-recovery` and `window-reassembly`. `warehouse-ledger` is left out because it caps the model's
context window, which only Kraai supports. Cost is an estimate at gpt-6.2-sol's
list prices ($2/M input, $0.10/M cached input, $10/M output).

## Results

Means per attempt:

| | Kraai | Codex 0.172.0 | Claude Code 2.1.336 |
|---|---|---|---|
| Attempts passed | 30 of 30 | 30 of 30 | 30 of 30 |
| Tokens | 27.5k | 106k | 144k |
| Uncached input | 16.2k | 20.3k | 22.3k |
| Cached input | 9.1k | 83.0k | 119k |
| Output | 2.1k | 2.3k | 2.5k |
| Requests | 5.6 | 6.5 | 10.4 |
| Time | 53s | 57s | 99s |
| Estimated cost | $0.055 | $0.072 | $0.082 |

Output includes reasoning. Claude Code talks to the model in Anthropic's
format, which doesn't report reasoning separately.

Kraai's first request is about 1.6k tokens. Codex's is 12.3k and Claude Code's
is 11.1k, almost all of it system prompt and tool definitions, and every later
request carries it again. That is most of the token gap. Claude Code also makes
the most requests, because its Edit tool replaces one string at a time: it
averaged 5.7 Edit calls and 5.5 Read calls per attempt.

The cost gap is smaller than the token gap because most of Codex's and Claude
Code's tokens are cached input, which costs a twentieth of uncached input. The
backend these runs went through also caches small prompts unreliably. 42% of
Kraai's requests after the first got no cached tokens, against 5% for Codex and
4% for Claude Code. When we repeated Kraai's first request unchanged, 6 of 14
repeats got a cache hit. Padded to 12k tokens, the same request got a hit on 13
of 14. On a backend that caches small prompts reliably, Kraai's cost would be
lower.

| Task | Kraai | Codex | Claude Code |
|---|---|---|---|
| `dependency-waves` | 20k | 111k | 128k |
| `event-stream` | 26k | 91k | 122k |
| `journal-recovery` | 25k | 93k | 118k |
| `repository-repair` | 26k | 100k | 154k |
| `transactional-recovery` | 40k | 131k | 230k |
| `window-reassembly` | 27k | 108k | 114k |

Tokens are means per attempt.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
tokens, requests and estimated cost.
