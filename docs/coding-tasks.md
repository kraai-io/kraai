# Coding tasks: Kraai and Codex CLI

Run on 2026-11-26 with Kraai at `cb0bbf8b` plus the headless model-list fix,
and Codex CLI 0.171.0. Both used `particle-ai/particle-1:free` through
cliproxyapi and OpenRouter at the model's default reasoning effort, with five
attempts per task and a 64-request proxy cap. Kraai used the default
[`kraai.toml`](../evals/harnesses/kraai.toml) profile and Codex used
[`codex-kraai-provider.toml`](../evals/harnesses/codex-kraai-provider.toml),
which sends its requests to the same cliproxyapi provider.

The comparison covers six tasks: `dependency-waves`, `event-stream`,
`journal-recovery`, `repository-repair`, `transactional-recovery` and
`window-reassembly`. The seventh, `warehouse-ledger`, caps the model context
at 16k tokens. The eval can only apply that cap through a Kraai provider
config, so Codex can't run it. Kraai passed 3 of 5 attempts there.

Codex passed all 30 attempts and Kraai passed 24. In three of Kraai's six
failures the model ended its turn early, either with an empty reply or by
describing its next step without calling a tool, and Kraai submitted what it
had. In the other three it finished and the hidden tests failed.

Kraai sent each request about half the context Codex did, 9.2k tokens on
average against 18.1k, but it made more requests. Counting only passed
attempts, Kraai used 10% fewer tokens at about the same cost.

[`coding-tasks.json`](coding-tasks.json) has every attempt's token breakdown,
request count, mean context size and estimated cost, plus the names of the
result folders under `~/.kraai/eval/in-house/particle-ai-particle-1-free`.

Token totals include cached input. Costs use OpenRouter's price for the paid
`particle-ai/particle-1`: $0.07/M input, $0.03/M cached input and $0.50/M
output. The free model is rate limited, so 71 of the 731 requests got a 429
and wall time says nothing useful. No attempt came near the request cap.
