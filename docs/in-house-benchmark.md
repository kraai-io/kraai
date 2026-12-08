# In-house benchmark: Kraai, Codex, Claude Code, Pi and OpenCode

Run with Kraai at `296d43e7` through its OpenAI Responses provider, Codex
0.172.0, Claude Code 2.1.336, Pi 1.7.0 and OpenCode 2.4.1. Kraai ran twice:
once with its default commands, and once without `kraai-open-files` and
`kraai-close-files`. All of them used `gpt-6.2-sol` at medium reasoning effort,
five attempts per task, on `dependency-waves`, `event-stream`,
`journal-recovery`, `repository-repair`, `transactional-recovery` and
`window-reassembly`. `warehouse-ledger` is left out because it caps the model's
context window, which only Kraai supports. Cost is an estimate at gpt-6.2-sol's
list prices ($2/M input, $0.10/M cached input, $10/M output).

## Results

Means per attempt:

| | Kraai, no open-file tool | Kraai | Pi 1.7.0 | OpenCode 2.4.1 | Codex 0.172.0 | Claude Code 2.1.336 |
|---|---|---|---|---|---|---|
| Attempts passed | 30 of 30 | 30 of 30 | 30 of 30 | 30 of 30 | 30 of 30 | 30 of 30 |
| Tokens | 23.8k | 25.6k | 26.0k | 77.4k | 106k | 144k |
| Uncached input | 8.2k | 14.7k | 8.2k | 16.3k | 20.3k | 22.3k |
| Cached input | 13.7k | 9.1k | 15.8k | 59.0k | 83.0k | 119k |
| Cache hit rate | 63% | 38% | 66% | 78% | 80% | 84% |
| Output | 1.8k | 1.8k | 2.0k | 2.2k | 2.3k | 2.5k |
| Peak context | 6.6k | 7.3k | 5.6k | 12.4k | 19.4k | 15.4k |
| Requests | 5.6 | 5.6 | 6.6 | 7.6 | 6.5 | 10.4 |
| Time | 47s | 46s | 50s | 56s | 57s | 99s |
| Estimated cost | $0.036 | $0.049 | $0.038 | $0.060 | $0.072 | $0.082 |

Output includes reasoning. Cache hit rate is cached input as a share of all
input. Peak context is the input of the attempt's largest request.

Kraai's first request is about 1.6k tokens and Pi's is 1.7k. OpenCode's is
6.8k, Codex's 12.3k and Claude Code's 11.1k, almost all of it system prompt and
tool definitions, and every later request carries it again. That is most of the
token gap. Claude Code also makes the most requests, because its Edit tool
replaces one string at a time: it averaged 5.7 Edit calls and 5.5 Read calls
per attempt.

Kraai with its default commands paid full price for 14.7k input tokens per
attempt, where Pi paid it for 8.2k. 39% of its requests after the first got no
cached tokens, against 14% for Pi. The cause is the open-file tool. Kraai keeps
each open file's current contents in the conversation, and when a file changes,
it moves that file to the end. Everything after the file's old position then
misses the cache. Without the tool, 17% of Kraai's requests got no cached
tokens, and it was the cheapest of the six. On tasks this short, moving files
costs more than the tool saves. The tool is meant for longer sessions, where it
saves the model from reading the same files again after every change.

| Task | Kraai, no open-file tool | Kraai | Pi | OpenCode | Codex | Claude Code |
|---|---|---|---|---|---|---|
| `dependency-waves` | 17k | 22k | 23k | 77k | 111k | 128k |
| `event-stream` | 18k | 21k | 22k | 66k | 91k | 122k |
| `journal-recovery` | 26k | 26k | 29k | 62k | 93k | 118k |
| `repository-repair` | 31k | 27k | 27k | 83k | 100k | 154k |
| `transactional-recovery` | 32k | 37k | 34k | 92k | 131k | 230k |
| `window-reassembly` | 19k | 20k | 22k | 84k | 108k | 114k |

Tokens are means per attempt.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
tokens, requests, peak context, time and estimated cost.
