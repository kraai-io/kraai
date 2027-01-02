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

## CPU, memory and typing latency

How much does it cost to keep one terminal open? What about eight in the
same repo, and how long does a keystroke take to appear?

<!-- Remeasure with `just resources`. -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/resources-dark.svg">
  <img alt="Memory, CPU and typing latency. 3 runs of every tool. 67% ±5 less memory than Pi. With 1 terminal open, less is better: Kraai at 26.0 MiB ±0.9 MiB, Pi 1.12.0 at 78.4 MiB ±11.7 MiB, Claude Code 2.1.358 at 145 MiB ±3 MiB, Codex 0.180.0 at 233 MiB ±7 MiB, OpenCode 2.6.7 at 340 MiB ±3 MiB. 97% ±0.2 less CPU work than Claude Code. Instructions at startup, fewer is better: Kraai at 51M ±1M, Claude Code 2.1.358 at 1.73B ±0.09B, Codex 0.180.0 at 3.14B ±0.02B, Pi 1.12.0 at 3.68B ±0.01B, OpenCode 2.6.7 at 11.98B ±0.38B. 65% ±2 less CPU work than Claude Code. Instructions in 180 s idle, fewer is better: Kraai at 37M ±1M, Claude Code 2.1.358 at 106M ±5M, Codex 0.180.0 at 240M ±1M, Pi 1.12.0 at 457M ±5M, OpenCode 2.6.7 at 1.53B ±0.05B. 87% ±0.1 less memory than Claude Code. With 8 terminals open, less is better: Kraai at 47.7 MiB ±0.4 MiB, Claude Code 2.1.358 at 374 MiB ±4 MiB, Pi 1.12.0 at 501 MiB ±15 MiB, Codex 0.180.0 at 617 MiB ±30 MiB, OpenCode 2.6.7 at 1030 MiB ±2 MiB. 59% ±1 less CPU work than Claude Code. Instructions for 60 keys, fewer is better: Kraai at 90M ±1M, Claude Code 2.1.358 at 219M ±7M, Pi 1.12.0 at 246M ±1M, OpenCode 2.6.7 at 1.02B ±0.09B, Codex 0.180.0 at 1.21B ±0.01B. Tied with Claude Code on key latency. Key latency at p95, lower is better: Kraai at 1.84 ms ±0.05 ms, Claude Code 2.1.358 at 1.81 ms ±0.10 ms, Pi 1.12.0 at 1.85 ms ±0.03 ms, Codex 0.180.0 at 4.66 ms ±0.07 ms, OpenCode 2.6.7 at 4.95 ms ±0.05 ms." src="assets/readme/resources-light.svg" width="900">
</picture>

Each number is the average of [three runs](docs/resources.json) on Linux.
We compared Claude Code 2.1.358, Codex 0.180.0, OpenCode 2.6.7 and Pi 1.12.0.
Each agent gets a fresh home directory and one warm-up launch. All its
200×50 tmux panes share that home and the same checkout. The sandbox has
dummy API keys and no external network access. No prompts go to a model.

We measured both charts with the `performance` CPU frequency governor. Under
`powersave` the clock dropped while a client waited for input, and Kraai's
file reads took 179 ms, not 66 ms. The scripts now keep one core busy with a
lowest-priority loop, which brought them to 65 ms under `powersave`.

The top row covers one terminal. We count the instructions it runs in the
first 30 seconds, then in three idle minutes. An inherited Linux `perf` counter
covers threads and child processes, including those that exit between samples.
It doesn't count work the kernel does for the agent. Memory is the proportional
set size of all agent processes at the end of the idle period, including
background servers.

We count instructions because CPU time depends on the clock speed. The same 60
characters took Kraai 43 ms of CPU time on a quiet machine and 20 ms with five
cores busy, when the cores ran faster. The instruction counts were 5% apart.
The raw data has CPU time too.

All of Pi's idle CPU time falls in the first of the three minutes. The raw data
breaks CPU time down by minute. We count context switches on a separate warmed
launch so the probe cannot affect the CPU results. Voluntary switches give
us a rough idea of how often the client wakes up, not an exact count.

For the bottom row, we open eight new terminals and wait 30 seconds before
measuring total memory. We verify that all eight accept text, then type 60
characters into the first. Key latency runs from sending a key until tmux
shows it, including a 1 ms polling interval. We wait 50 ms after each visible
character before sending the next. Typing instructions cover all eight terminals.
Each headline compares Kraai with the best of the other clients.

<details>
<summary>While the agents are working</summary>

<!-- Remeasure with `just active-resources`. -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/active-resources-dark.svg">
  <img alt="While the agents are working. 10 runs of every tool. 68% ±0.6 less time than Claude Code. Time to first text, less is better: Kraai at 17.6 ms ±0.3 ms, Claude Code 2.1.358 at 55.2 ms ±0.4 ms, Codex 0.180.0 at 73.8 ms ±4.4 ms, Pi 1.12.0 at 85.5 ms ±3.1 ms, OpenCode 2.6.7 at 165 ms ±2 ms. 47% ±3 less time than Claude Code. Time to display 32 KiB, less is better: Kraai at 20.4 ms ±0.3 ms, Claude Code 2.1.358 at 38.8 ms ±2.2 ms, Pi 1.12.0 at 43.9 ms ±3.6 ms, OpenCode 2.6.7 at 173 ms ±2 ms, Codex 0.180.0 at 294 ms ±3 ms. Tied with Pi on key latency. Key latency mid-reply, p95, lower is better: Kraai at 2.03 ms ±0.02 ms, Pi 1.12.0 at 1.96 ms ±0.13 ms, Claude Code 2.1.358 at 2.62 ms ±0.47 ms, Codex 0.180.0 at 8.71 ms ±0.37 ms, OpenCode 2.6.7 at 16.7 ms ±0.4 ms. 26% ±2 more time than Pi. Time for 3 file reads, less is better: Pi 1.12.0 at 52.4 ms ±0.6 ms, Kraai at 66.2 ms ±0.2 ms, Claude Code 2.1.358 at 99.0 ms ±0.6 ms, OpenCode 2.6.7 at 185 ms ±2 ms, Codex 0.180.0 at 252 ms ±4 ms. 11% ±2 less time than Pi. First text after 128 KiB, less is better: Kraai at 17.8 ms ±0.2 ms, Pi 1.12.0 at 20.0 ms ±0.3 ms, Claude Code 2.1.358 at 29.8 ms ±1.1 ms, Codex 0.180.0 at 57.4 ms ±0.7 ms, OpenCode 2.6.7 at 120 ms ±6 ms. 68% ±0.2 less time than Claude Code. Time to reopen the chat, less is better: Kraai at 45.2 ms ±0.2 ms, Claude Code 2.1.358 at 142 ms ±1 ms, Codex 0.180.0 at 149 ms ±4 ms, OpenCode 2.6.7 at 408 ms ±6 ms, Pi 1.12.0 at 408 ms ±3 ms. 10% ±0.3 less CPU work than Claude Code. Instructions for 8 replies, fewer is better: Kraai at 2.18B ±0.01B, Claude Code 2.1.358 at 2.43B ±0.01B, Pi 1.12.0 at 13.72B ±0.31B, Codex 0.180.0 at 31.18B ±0.10B, OpenCode 2.6.7 at 34.04B ±2.48B. 86% ±0.1 less memory than Claude Code. Peak with 8 replies, less is better: Kraai at 54.7 MiB ±0.1 MiB, Claude Code 2.1.358 at 390 MiB ±1 MiB, Codex 0.180.0 at 642 MiB ±2 MiB, Pi 1.12.0 at 680 MiB ±7 MiB, OpenCode 2.6.7 at 1590 MiB ±10 MiB. 86% ±0.1 less memory than Claude Code. 2 s after 8 replies, less is better: Kraai at 55.5 MiB ±0.2 MiB, Claude Code 2.1.358 at 384 MiB ±1 MiB, Codex 0.180.0 at 649 MiB ±2 MiB, Pi 1.12.0 at 680 MiB ±5 MiB, OpenCode 2.6.7 at 1410 MiB ±6 MiB." src="assets/readme/active-resources-light.svg" width="900">
</picture>

A local HTTP fixture streams the same text to each terminal. It speaks the
OpenAI Responses protocol to Kraai, Codex, Pi and OpenCode, and the Anthropic
Messages protocol to Claude Code. No external model runs. The numbers compare
the clients, not model speed or answer quality.

The chart shows averages of [ten runs](docs/active-resources.json), after one
uncounted warm-up run of each terminal. We time
replies from Enter to visible text in tmux. That includes local HTTP and
fixture work. The raw data reports request parsing and reply preparation
separately as `fixture_ms`. The file test includes three tool calls and the
final reply. The fixture checks the file contents and verifies that each
client sends the earlier replies in order as the chat grows. We close the
terminal, reopen that chat and type 60 keys during a reply paced at 40 chunks
per second.

For the last row, eight terminals stream at once. We stop counting instructions
when all eight final markers appear. We sample proportional memory about every
100 ms during streaming and again two seconds after the replies. We can
miss peaks between samples.

</details>

---

## In-house benchmark

Kraai, Claude Code 2.1.358, Codex 0.180.0, OpenCode 2.6.7 and Pi 1.12.0 on six
coding tasks, five attempts each, all running `gpt-6.3-astra` at high reasoning
effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/in-house-benchmark-dark.svg">
  <img alt="In-house benchmark. 6 coding tasks, each run 5 times with every tool. Tied with Pi on tokens. Tokens per attempt, fewer is better: Kraai at 50k ±5k, Pi 1.12.0 at 50k ±3k, OpenCode 2.6.7 at 121k ±7k, Codex 0.180.0 at 145k ±12k, Claude Code 2.1.358 at 201k ±12k. 7% ±7 higher cost than Pi. Cost per attempt, lower is better: Pi 1.12.0 at $0.199 ±$0.008, Kraai at $0.214 ±$0.011, OpenCode 2.6.7 at $0.297 ±$0.009, Codex 0.180.0 at $0.322 ±$0.017, Claude Code 2.1.358 at $0.386 ±$0.017. 12% ±6 fewer requests than Pi. Requests per attempt, fewer is better: Kraai at 7.8 ±0.4, Pi 1.12.0 at 8.9 ±0.3, Codex 0.180.0 at 9.6 ±0.5, OpenCode 2.6.7 at 10.2 ±0.5, Claude Code 2.1.358 at 12.1 ±0.6. 9% ±6 less time than Pi. Time per attempt, less is better: Kraai at 68 s ±3 s, Pi 1.12.0 at 74 s ±4 s, Codex 0.180.0 at 81 s ±3 s, OpenCode 2.6.7 at 87 s ±4 s, Claude Code 2.1.358 at 100 s ±4 s. 16% ±2 fewer cache hits than Claude Code. Cache hit rate, higher is better: Claude Code 2.1.358 at 88% ±1%, Codex 0.180.0 at 86% ±2%, OpenCode 2.6.7 at 86% ±1%, Pi 1.12.0 at 81% ±1%, Kraai at 74% ±1%. 30% ±9 more context than Pi. Peak context, smaller is better: Pi 1.12.0 at 8.3k ±0.2k, Kraai at 10.7k ±0.7k, OpenCode 2.6.7 at 15.7k ±0.4k, Codex 0.180.0 at 19.7k ±0.6k, Claude Code 2.1.358 at 20.4k ±0.3k." src="assets/readme/in-house-benchmark-light.svg" width="900">
</picture>

Every tool passed all 30 attempts. The chart gives each task equal weight, so
the one long task doesn't decide the result. Pi was the cheapest. Kraai cost
about 7% more than Pi and 28% to 44% less than the other three. With plain
averages Kraai cost 21% more than Pi, and the gap is widest on the long task. The
[write-up](docs/in-house-benchmark.md) has both averages and every task.

---

## Terminal-Bench 4

Kraai and Codex on the same 50 Terminal-Bench 4.1 tasks, five trials each, both
running `gpt-6.3-astra` at max reasoning effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/terminal-bench-4-dark.svg">
  <img alt="Terminal-Bench 4.1. 50 tasks, each run 5 times with both tools. 19% ±4 lower cost than Codex. Cost per trial, lower is better: Kraai at $3.37 ±$0.12, Codex 0.177.1 at $4.17 ±$0.12. 22% ±5 lower cost than Codex. Cost per passed trial, lower is better: Kraai at $4.84 ±$0.22, Codex 0.177.1 at $6.24 ±$0.29. Tied with Codex on passes. Trials passed, more is better: Kraai at 70% ±2%, Codex 0.177.1 at 67% ±2%. 30% ±2 fewer output tokens than Codex. Output tokens per trial, fewer is better: Kraai at 33k ±1k, Codex 0.177.1 at 47k ±1k. 16% ±3 less uncached input than Codex. Uncached input per trial, less is better: Kraai at 97k ±2k, Codex 0.177.1 at 115k ±3k. Tied with Codex on cached input. Cached input per trial, less is better: Kraai at 3.19M ±0.23M, Codex 0.177.1 at 3.44M ±0.17M." src="assets/readme/terminal-bench-4-light.svg" width="900">
</picture>

Kraai was cheaper on 46 of the 50 tasks. It passed 174 of 250 trials and Codex
167, which is a tie. Token counts are means per trial. Codex's numbers are from
its published leaderboard run. The
[write-up](docs/terminal-bench-4.md) has the details and the 16 tasks left out.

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
benchmark's tasks in `evals/tasks/in-house` are Git repos with hidden tests the
agent never sees. Terminal-Bench 4 runs through [Harbor](https://harborframework.com).
Every model request goes through a local proxy that records its tokens.
`kraai-eval` needs Linux, plus rootless Podman for Terminal-Bench, whose
verifiers need container root to own the files they write. Podman 4.9 breaks
Compose healthchecks, so use a newer one, such as `nixpkgs#podman`. Some
verifiers run as random user IDs up to 2^30, so give your user at least
1,100,000,000 subordinate IDs in `/etc/subuid` and `/etc/subgid`.

Each agent has a profile in `evals/harnesses`. Profiles that use an API key
send requests to `KRAAI_EVAL_BASE_URL` with the key in `KRAAI_EVAL_API_KEY`,
and a run stops before it starts if either is unset. `kraai-openai-codex.toml`
and `codex.toml` use the ChatGPT login saved by Kraai instead.

```sh
just eval run in-house --harness evals/harnesses/kraai-openai-responses.toml --model gpt-6-astra --reasoning low --tasks 3 --attempts 5 --price-input 10 --price-output 50 --price-cache-read 1
just eval run terminal-bench --harness evals/harnesses/kraai-openai-responses.toml --model gpt-6-astra --reasoning low --tasks 20 --concurrency 4
just eval check in-house
just eval-view
```

Results go to `~/.kraai/eval/<benchmark>/<model>-<reasoning>/<first run date>-<harness>-<binary sha256>/`.
Rerunning a command resumes it, and raising `--tasks` or `--attempts` only runs
the new attempts. A new harness binary starts a new folder.

### Performance

The tests in `kraai-perf` run fixed offline workloads, such as startup,
streaming a reply, and running a Nushell script, without calling a model.
`just perf` builds them for another revision and for your working copy, and
compares wall time, CPU time, instructions, and peak memory.

```sh
just perf --against main
just perf --against main chat::                # only tests with this in their name
just perf allocs turns::streamed_reply        # allocation calls and requested bytes
just perf profile acp::shared_server --callers --runs 20
just profile turns::streamed_reply             # target/flamegraph.svg
```

---

## License

Apache-2.0
