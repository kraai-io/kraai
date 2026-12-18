# In-house benchmark: Kraai and Pi

Run with Kraai at `bd75c1b2` through its OpenAI Responses provider and Pi
1.10.0. Kraai ran twice: once with its default commands, and once without
`kraai-open-files` and `kraai-close-files`. All of them used `gpt-6.2-sol` at
medium reasoning effort, five attempts per task, on `brook-features`,
`dependency-waves`, `event-stream`, `repository-repair`,
`transactional-recovery` and `window-reassembly`. Cost is an estimate at
gpt-6.2-sol's list prices ($2/M input, $0.10/M cached input, $10/M output).

## Results

Means per attempt:

| | Kraai, no open-file tool | Kraai | Pi 1.10.0 |
|---|---|---|---|
| Attempts passed | 30 of 30 | 30 of 30 | 30 of 30 |
| Tokens | 93.8k | 91.4k | 95.5k |
| Uncached input | 13.4k | 14.5k | 9.5k |
| Cached input | 77.1k | 73.8k | 82.8k |
| Cache hit rate | 85% | 84% | 90% |
| Output | 3.3k | 3.1k | 3.3k |
| Peak context | 12.7k | 13.0k | 9.5k |
| Requests | 7.6 | 7.8 | 9.1 |
| Time | 77s | 74s | 79s |
| Estimated cost | $0.067 | $0.068 | $0.060 |

Output includes reasoning. Cache hit rate is cached input as a share of all
input. Peak context is the input of the attempt's largest request.

Kraai used 4% fewer tokens than Pi and cost 13% more. The difference is
uncached input. Kraai makes fewer requests than Pi, but each one adds more new
input, so it paid full price for 14.5k input tokens per attempt where Pi paid
it for 9.5k. Uncached input costs 20 times as much as cached input, so those
extra 5k tokens cost more than everything Pi spent on its extra requests.

Some of Kraai's uncached input comes from closing files. When the model closes
a file or a snapshot goes stale, Kraai cuts it from the conversation and sends
everything after the cut again without the cache. That happened 9 times in
Kraai's 205 requests after the first and sent 53k tokens again, about 1.8k per
attempt. Without the open-file tool there were no cuts, but Kraai's first
request is about 1,010 tokens, just under the 1,024 tokens OpenAI needs before
it caches a prompt. So every attempt pays full price for them twice.

`brook-features` is the long task: an interpreter where the agent implements
the features LANGUAGE.md lists as missing. It takes about 4 minutes and 300k
to 650k tokens per attempt, more than the other five tasks put together. Each
Kraai run had one attempt above 630k tokens, which pulled its mean up. Kraai
took 16.6 requests on it to Pi's 21.4 and still cost more. On the five short
tasks Pi was also cheaper, $0.031 per attempt against Kraai's $0.034.

The model opened files with `kraai-open-files` in 26 of Kraai's 30 attempts.
Kraai with the tool used 3% fewer tokens than Kraai without it, and the two
cost the same. On `window-reassembly` and `dependency-waves` the tool saved
tokens and cost, and on `transactional-recovery` and `repository-repair` it
cost more. Five attempts per task can't separate that from noise.

| Task | Kraai, no open-file tool | Kraai | Pi |
|---|---|---|---|
| `brook-features` | 415k, $0.225 | 416k, $0.235 | 451k, $0.207 |
| `dependency-waves` | 26k, $0.033 | 21k, $0.031 | 27k, $0.032 |
| `event-stream` | 21k, $0.035 | 20k, $0.032 | 21k, $0.033 |
| `repository-repair` | 36k, $0.038 | 33k, $0.040 | 27k, $0.031 |
| `transactional-recovery` | 40k, $0.044 | 40k, $0.048 | 30k, $0.039 |
| `window-reassembly` | 24k, $0.029 | 18k, $0.020 | 17k, $0.018 |

Tokens and estimated cost are means per attempt.

## Data

[`in-house-benchmark.json`](in-house-benchmark.json) has each attempt's result,
hidden tests passed and failed, tokens, requests, peak context, time and
estimated cost.
