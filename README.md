<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/kraai-logo-white.svg">
    <img alt="kraai" src="assets/brand/svg/kraai-logo-black.svg" width="360">
  </picture>
</p>

Kraai is a lightweight, cost-efficient AI agent harness.

It gets there with a short system prompt, a few tools, and intentional context
management, not with tricks that make the model worse.

---

Current priorities, in order:

1. **Efficiency.** Big wins so far.
   - Nushell scripts. One script can search a repo, filter the matches, and
     edit a file, where other agents need several tool calls.
   - Open files. A file the model is working on stays in context as one copy
     that Kraai re-reads from disk, instead of a new snapshot after every edit.
2. **Features.** Catching up.
   - MCP servers, including OAuth sign-in.
   - Agent Client Protocol, so ACP editors can use Kraai as their agent.
   - Skills, web search, and image input.
3. **Safety.** Solid base.
   - Every script runs in a sandbox (Bubblewrap, Seatbelt, or AppContainer)
     and asks for the access it needs. Anything beyond the agent profile
     prompts you first.
4. **UX.** Barely started.
   - Open as many clients as you want at once, in terminals or ACP editors,
     on the same sessions. Every client follows the same live stream and
     approval prompts, whichever one is running the turn.

---

## CPU and memory

Each agent's terminal UI, started fresh in the same repo and left idle:

<!-- Regenerate the charts with `python3 assets/readme/charts.py`. -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/resources-dark.svg">
  <img alt="Idle terminal UIs: Kraai uses 8.9 times less memory (26.6 MB, against 236.5 MB for Codex 0.171.0 and 269.1 MB for Claude Code 2.1.331), 29 times less CPU in the first 30 seconds (0.05 s, 1.44 s, 2.70 s) and 4.6 times less CPU while idle (0.083%, 2.08%, 0.38%)." src="assets/readme/resources-light.svg" width="900">
</picture>

Each number is the median of three runs on Linux in a 200×50 tmux pane, with
idle CPU measured over 60 seconds. Only each agent's own processes count, not
the MCP servers it starts. Each multiple compares Kraai with the closest other
agent.

---

## In-house benchmark

Kraai and Codex on six tasks from the in-house benchmark, five attempts each,
both running `particle-ai/particle-1` at its default reasoning effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/in-house-benchmark-dark.svg">
  <img alt="Kraai against Codex 0.171.0 on six in-house benchmark tasks, five attempts each: 28% fewer tokens (4.39M vs 6.12M) and 22% lower estimated cost ($0.28 vs $0.36)." src="assets/readme/in-house-benchmark-light.svg" width="900">
</picture>

Kraai passed 24 of 30 attempts and Codex passed all 30. In every failed attempt,
the model stopped partway through the task. The [write-up](docs/in-house-benchmark.md)
has the details.

---

## Terminal-Bench 4

Kraai and Codex on the same 20 Terminal-Bench 4 tasks, both running
`gpt-6-astra` at low reasoning effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/terminal-bench-4-dark.svg">
  <img alt="Kraai against Codex 0.151.0 on 20 Terminal-Bench 4 tasks: 59% lower cost per trial ($1.20 vs $2.96) and 70% fewer input tokens per trial (486k vs 1.63M)." src="assets/readme/terminal-bench-4-light.svg" width="900">
</picture>

These are the 20 tasks Codex finds easiest, so they say nothing about the hard
half of the benchmark. Kraai passed 36 of 40 trials and Codex 94 of 100, which
is within the margin of error. The [write-up](docs/terminal-bench-4.md) has the
details.

---

## Run it

```sh
nix run github:kraai-io/kraai
```

Run it from the directory you want to work in. Add a provider with
`/providers`, pick a model with `/model`, and type a task. Typing `/` lists the
other commands.

---

## Development

```sh
nix develop
just run
```

Run `just check` before pushing.

### Evals

`kraai-eval` runs an agent on a benchmark and grades the result. The in-house
benchmark's tasks in `evals/tasks` are Git repos with hidden tests the agent
never sees. Terminal-Bench 4 runs through [Harbor](https://harborframework.com).
Every model request goes through a local proxy that records its tokens.
`kraai-eval` needs Linux, plus Docker for Terminal-Bench.

```sh
just eval run in-house --model gpt-6-astra --reasoning low --tasks 3 --attempts 5 --price-input 10 --price-output 50 --price-cache-read 1
just eval run terminal-bench --model gpt-6-astra --reasoning low --tasks 20
just eval check in-house
just eval-view
```

Results go to `~/.kraai/eval/<benchmark>/<model>-<reasoning>/<first run date>-<harness>-<binary sha256>/`.
Rerunning a command resumes it, and raising `--tasks` or `--attempts` only runs
the new attempts. A new harness binary starts a new folder.

### Performance

`kraai-perf` times fixed offline workloads, such as startup, streaming a reply,
and running a Nushell script, without calling a model. It reports wall time,
CPU time, and peak memory, so you can compare a change against a saved
baseline.

```sh
just perf run --output before.json
just perf compare before.json after.json
just profile cpu --workload streaming-response    # flame graph
```

---

## License

Apache-2.0
