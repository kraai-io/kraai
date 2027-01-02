# In-house benchmark

Kraai at `8f136650`, Claude Code 2.1.358, Codex 0.180.0, OpenCode 2.6.7 and Pi
1.12.0 ran from 2026-12-31 to 2027-01-01. All five used `gpt-6.3-astra` at high
reasoning effort, one attempt at a time, five attempts per task. Cost is an
estimate at list prices ($8/M input, $0.40/M cached input, $40/M output).

Every tool passed all 30 of its attempts, so the comparison is about cost, tokens
and time.

## Results with equal task weights

The README chart gives each of the six tasks equal weight. We average a task's
five attempts, then take the geometric mean of the six averages. Cache hit rate
is the plain mean of the six task rates. Without this, `brook-features` would
decide the result. It costs 6 to 9 times as much as the average short task.

| | Kraai | Pi | OpenCode | Codex | Claude Code |
|---|---|---|---|---|---|
| Estimated cost | $0.214 | $0.199 | $0.297 | $0.322 | $0.386 |
| Tokens | 50k | 50k | 121k | 145k | 201k |
| Requests | 7.8 | 8.9 | 10.2 | 9.6 | 12.1 |
| Time | 68s | 74s | 87s | 81s | 100s |
| Cache hit rate | 74% | 81% | 86% | 86% | 88% |
| Peak context | 10.7k | 8.3k | 15.7k | 19.7k | 20.4k |

Pi is the cheapest. Kraai costs about 7% more, uses as many tokens, makes 12%
fewer requests and takes 9% less time. Kraai costs 28% less than OpenCode, 34%
less than Codex and 44% less than Claude Code.

The chart's margins are 95% and cover repeating these six tasks. They don't say
how the tools would compare on other tasks.

## Plain averages

Means over all 30 attempts, where long tasks count for more:

| | Kraai | Pi | OpenCode | Codex | Claude Code |
|---|---|---|---|---|---|
| Estimated cost | $0.359 | $0.298 | $0.427 | $0.463 | $0.549 |
| Tokens | 188k | 143k | 220k | 286k | 439k |
| Uncached input | 17.4k | 11.7k | 20.0k | 22.2k | 24.4k |
| Cached input | 167k | 127k | 196k | 259k | 410k |
| Output | 3.8k | 3.8k | 4.7k | 4.5k | 4.8k |
| Requests | 9.3 | 10.5 | 11.2 | 11.5 | 15.7 |
| Time | 93s | 101s | 118s | 113s | 139s |
| Cache hit rate | 91% | 92% | 91% | 92% | 94% |
| Peak context | 17.4k | 11.8k | 20.2k | 23.7k | 23.9k |

Output includes reasoning. Cache hit rate is cached input as a share of all
input. Peak context is the input of the attempt's largest request.

Here Kraai costs 21% more than Pi. Kraai and Pi write the same amount of output,
so the difference is input. Kraai sends 5.6k more uncached tokens per attempt,
which cost $0.045, and 40k more cached tokens, which cost $0.016.

## By task

Mean estimated cost per attempt:

| Task | Kraai | Pi | OpenCode | Codex | Claude Code |
|---|---|---|---|---|---|
| `brook-features` | $1.394 | $1.050 | $1.443 | $1.571 | $1.875 |
| `dependency-waves` | $0.192 | $0.170 | $0.249 | $0.261 | $0.320 |
| `event-stream` | $0.160 | $0.168 | $0.246 | $0.274 | $0.294 |
| `repository-repair` | $0.139 | $0.137 | $0.204 | $0.232 | $0.262 |
| `transactional-recovery` | $0.180 | $0.178 | $0.290 | $0.290 | $0.327 |
| `window-reassembly` | $0.090 | $0.086 | $0.133 | $0.149 | $0.217 |

Mean tokens per attempt:

| Task | Kraai | Pi | OpenCode | Codex | Claude Code |
|---|---|---|---|---|---|
| `brook-features` | 981k | 704k | 899k | 1230k | 1987k |
| `dependency-waves` | 28k | 32k | 83k | 102k | 149k |
| `event-stream` | 21k | 24k | 79k | 94k | 103k |
| `repository-repair` | 33k | 35k | 88k | 105k | 134k |
| `transactional-recovery` | 45k | 39k | 123k | 122k | 156k |
| `window-reassembly` | 19k | 23k | 49k | 60k | 105k |

`brook-features` is the long task, an interpreter where the agent implements the
features LANGUAGE.md lists as missing. Kraai's gap to Pi is widest there, at 33%.
On the five short tasks Kraai averages $0.152 and Pi $0.148.

## Attempts we replaced

- One Pi attempt at `transactional-recovery`. The model wrote only spaces and
  blank lines until the 15 minute limit. The rerun passed.
- One Codex attempt at `brook-features`. Another test ran on the machine at the
  same time, so its timing was wrong. It had passed at $1.13, and the rerun that
  replaced it passed at $1.40.
- All 18 of Claude Code's first attempts. The sandbox had no bash, so Claude Code
  couldn't run commands. We added bash to its sandbox and started it over.

Attempts that the provider refused over a usage limit also ran again.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
hidden tests passed and failed, tokens, requests, peak context, time and
estimated cost. Claude Code's reasoning tokens are `null` because we can't
separate them from the rest of its output.
