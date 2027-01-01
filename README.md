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
  <img alt="Terminal memory, CPU and typing latency for Kraai, Codex, Claude Code, Pi, OpenCode. 65% less memory with 1 UI: Kraai at 26.2 MiB, Codex 0.180.0 at 232.1 MiB, Claude Code 2.1.358 at 144.7 MiB, Pi 1.12.0 at 75.8 MiB, OpenCode 2.6.7 at 340.3 MiB. 97% fewer instructions at startup: Kraai at 51 M, Codex 0.180.0 at 3.15 B, Claude Code 2.1.358 at 1.74 B, Pi 1.12.0 at 3.67 B, OpenCode 2.6.7 at 12.01 B. 65% fewer instructions, 180 s idle: Kraai at 37 M, Codex 0.180.0 at 240 M, Claude Code 2.1.358 at 107 M, Pi 1.12.0 at 456 M, OpenCode 2.6.7 at 1.51 B. 87% less memory with 8 UIs: Kraai at 47.7 MiB, Codex 0.180.0 at 612.9 MiB, Claude Code 2.1.358 at 374.3 MiB, Pi 1.12.0 at 501.3 MiB, OpenCode 2.6.7 at 1029.9 MiB. 59% fewer instructions, 60 keys: Kraai at 90 M, Codex 0.180.0 at 1.21 B, Claude Code 2.1.358 at 221 M, Pi 1.12.0 at 246 M, OpenCode 2.6.7 at 1.01 B. 3% more key latency at p95: Kraai at 1.85 ms, Codex 0.180.0 at 4.66 ms, Claude Code 2.1.358 at 1.80 ms, Pi 1.12.0 at 1.86 ms, OpenCode 2.6.7 at 4.94 ms." src="assets/readme/resources-light.svg" width="900">
</picture>

Each number is the median of [three runs](docs/resources.json) on Linux.
Each agent gets a fresh home directory and one warm-up launch. All its
200×50 tmux panes share that home and the same checkout. The sandbox has
dummy API keys and no external network access. No prompts go to a model.

Both charts use the `performance` CPU frequency governor. Under `powersave`
the clock dropped while a client waited for input, and Kraai's file reads
took 179 ms, not 66 ms.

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
Both charts compare Kraai with the lowest result among the other clients.

<details>
<summary>While the agents are working</summary>

<!-- Remeasure with `just active-resources`. -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/active-resources-dark.svg">
  <img alt="Terminal performance with a local streaming fixture for Kraai, Codex, Claude Code, Pi, OpenCode. 67% less time to first text: Kraai at 17.82 ms, Codex 0.180.0 at 76.03 ms, Claude Code 2.1.358 at 54.58 ms, Pi 1.12.0 at 83.06 ms, OpenCode 2.6.7 at 161.71 ms. 44% less time to display 32 KiB: Kraai at 20.54 ms, Codex 0.180.0 at 294.01 ms, Claude Code 2.1.358 at 36.37 ms, Pi 1.12.0 at 48.37 ms, OpenCode 2.6.7 at 173.97 ms. 11% more p95 key latency mid-reply: Kraai at 2.04 ms, Codex 0.180.0 at 8.93 ms, Claude Code 2.1.358 at 3.11 ms, Pi 1.12.0 at 1.85 ms, OpenCode 2.6.7 at 16.39 ms. 24% more time for 3 file reads: Kraai at 66.03 ms, Codex 0.180.0 at 254.68 ms, Claude Code 2.1.358 at 98.89 ms, Pi 1.12.0 at 53.45 ms, OpenCode 2.6.7 at 180.66 ms. 16% less time to text after 128 KiB: Kraai at 17.60 ms, Codex 0.180.0 at 56.22 ms, Claude Code 2.1.358 at 29.00 ms, Pi 1.12.0 at 21.02 ms, OpenCode 2.6.7 at 117.99 ms. 68% less time to reopen the chat: Kraai at 45.39 ms, Codex 0.180.0 at 147.38 ms, Claude Code 2.1.358 at 142.95 ms, Pi 1.12.0 at 408.14 ms, OpenCode 2.6.7 at 415.83 ms. 10% fewer instructions, 8 replies: Kraai at 2.18 B, Codex 0.180.0 at 31.15 B, Claude Code 2.1.358 at 2.41 B, Pi 1.12.0 at 13.39 B, OpenCode 2.6.7 at 34.86 B. 86% less peak PSS with 8 replies: Kraai at 55.6 MiB, Codex 0.180.0 at 637.9 MiB, Claude Code 2.1.358 at 392.2 MiB, Pi 1.12.0 at 673.5 MiB, OpenCode 2.6.7 at 1576.3 MiB. 85% less PSS 2 s after replies: Kraai at 56.4 MiB, Codex 0.180.0 at 644.4 MiB, Claude Code 2.1.358 at 387.8 MiB, Pi 1.12.0 at 675.3 MiB, OpenCode 2.6.7 at 1417.9 MiB." src="assets/readme/active-resources-light.svg" width="900">
</picture>

A local HTTP fixture streams the same text to each terminal. It speaks the
OpenAI Responses protocol to Kraai, Codex, Pi and OpenCode, and the Anthropic
Messages protocol to Claude Code. No external model runs. The numbers compare
the clients, not model speed or answer quality.

The chart shows medians of [three runs](docs/active-resources.json). We time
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

Kraai and Pi on the six in-house benchmark tasks, five attempts each, both
running `gpt-6.2-sol` at medium reasoning effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/in-house-benchmark-dark.svg">
  <img alt="Pi and Kraai on 6 in-house benchmark tasks. 4% fewer tokens: Pi 1.10.0 at 2.87M, Kraai at 2.74M. $2.03 estimated cost: Pi 1.10.0 at $1.80, Kraai at $2.03. 14% fewer requests per attempt: Pi 1.10.0 at 9.1, Kraai at 7.8. 6% less time per attempt: Pi 1.10.0 at 79s, Kraai at 74s. 84% cache hit rate: Pi 1.10.0 at 90%, Kraai at 84%. 13.0k peak context: Pi 1.10.0 at 9.5k, Kraai at 13.0k." src="assets/readme/in-house-benchmark-light.svg" width="900">
</picture>

Every run passed all 30 attempts. Kraai used a few percent fewer tokens than
Pi and made fewer requests, but more of its input missed the cache, so it cost
about 13% more. The [write-up](docs/in-house-benchmark.md) has the details.

---

## Terminal-Bench 4

Kraai and Codex on the same 50 Terminal-Bench 4.1 tasks, five trials each, both
running `gpt-6.3-astra` at max reasoning effort:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/terminal-bench-4-dark.svg">
  <img alt="Kraai and Codex on 50 Terminal-Bench 4.1 tasks. 19% lower cost per trial: Kraai at $3.37, Codex 0.177.1 at $4.17. 22% lower cost per passed trial: Kraai at $4.84, Codex 0.177.1 at $6.24. 4% more trials passed: Kraai at 70%, Codex 0.177.1 at 67%. 30% fewer output tokens: Kraai at 33k, Codex 0.177.1 at 47k. 16% less uncached input: Kraai at 97k, Codex 0.177.1 at 115k. 7% less cached input: Kraai at 3.19M, Codex 0.177.1 at 3.44M." src="assets/readme/terminal-bench-4-light.svg" width="900">
</picture>

Kraai was cheaper on 46 of the 50 tasks. It passed 174 of 250 trials and Codex
167, which is within the margin of error. Token counts are means per trial.
Codex's numbers are from its published leaderboard run. The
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
