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
  <img alt="Terminal memory, CPU and typing latency for Kraai, Codex, Claude Code, Pi, OpenCode. 77% less memory with 1 UI: Kraai at 28.3 MiB, Codex 0.175.0 at 209.8 MiB, Claude Code 2.1.345 at 137.7 MiB, Pi 1.10.0 at 121.3 MiB, OpenCode 2.5.0 at 327.7 MiB. 97% less CPU at startup: Kraai at 0.029 s, Codex 0.175.0 at 1.259 s, Claude Code 2.1.345 at 1.078 s, Pi 1.10.0 at 0.887 s, OpenCode 2.5.0 at 5.513 s. 53% less CPU in 180 s idle: Kraai at 57.45 ms, Codex 0.175.0 at 121.02 ms, Claude Code 2.1.345 at 254.43 ms, Pi 1.10.0 at 127.67 ms, OpenCode 2.5.0 at 1811.47 ms. 86% less memory with 8 UIs: Kraai at 49.8 MiB, Codex 0.175.0 at 564.4 MiB, Claude Code 2.1.345 at 349.8 MiB, Pi 1.10.0 at 694.5 MiB, OpenCode 2.5.0 at 998.9 MiB. 70% less CPU for 60 keys: Kraai at 0.045 s, Codex 0.175.0 at 0.364 s, Claude Code 2.1.345 at 0.316 s, Pi 1.10.0 at 0.152 s, OpenCode 2.5.0 at 1.150 s. 44% less key latency at p95: Kraai at 2.09 ms, Codex 0.175.0 at 18.53 ms, Claude Code 2.1.345 at 3.75 ms, Pi 1.10.0 at 3.88 ms, OpenCode 2.5.0 at 11.93 ms." src="assets/readme/resources-light.svg" width="900">
</picture>

Each number is the median of [three runs](docs/resources.json) on Linux.
Each agent gets a fresh home directory and one warm-up launch. All its
200×50 tmux panes share that home and the same checkout. The sandbox has
dummy API keys and no external network access. No prompts go to a model.

The top row covers one terminal. We measure CPU time for the first 30 seconds,
then for three idle minutes. An inherited Linux `perf` task clock counts
CPU time across threads and child processes, including those that exit
between samples. Memory is the proportional set size of all agent processes
at the end of the idle period, including background servers.

The idle window matters. In all three runs, Pi used less than 1 ms of CPU
in the first and third minutes, but 122 to 134 ms in the second. A separate
trace showed V8 compacting its heap about 106 seconds after launch.

For the bottom row, we open seven more terminals and wait 30 seconds before
measuring total memory. We verify that all eight accept text, then type 60
characters into the first. Key latency runs from sending a key until tmux
shows it, including a 1 ms polling interval. We wait 50 ms after each visible
character before sending the next. Typing CPU covers all eight terminals.
Each reduction compares Kraai with the next lowest result.

---

## In-house benchmark

Kraai and Pi on the six in-house benchmark tasks, five attempts each, both
running `gpt-6.2-sol` at medium reasoning effort. Kraai ran with and without
its open-file tool:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/in-house-benchmark-dark.svg">
  <img alt="Kraai and Pi on 6 in-house benchmark tasks. 2% fewer tokens: Kraai, no open-file tool at 2.81M, Pi 1.10.0 at 2.87M, Kraai at 2.74M. $2.01 estimated cost: Kraai, no open-file tool at $2.01, Pi 1.10.0 at $1.80, Kraai at $2.03. 16% fewer requests per attempt: Kraai, no open-file tool at 7.6, Pi 1.10.0 at 9.1, Kraai at 7.8. 2% less time per attempt: Kraai, no open-file tool at 77s, Pi 1.10.0 at 79s, Kraai at 74s. 85% cache hit rate: Kraai, no open-file tool at 85%, Pi 1.10.0 at 90%, Kraai at 84%. 12.7k peak context: Kraai, no open-file tool at 12.7k, Pi 1.10.0 at 9.5k, Kraai at 13.0k." src="assets/readme/in-house-benchmark-light.svg" width="900">
</picture>

Every run passed all 30 attempts. Kraai used a few percent fewer tokens than
Pi and made fewer requests, but more of its input missed the cache, so it cost
about 13% more. Kraai with and without the open-file tool came out even. The
[write-up](docs/in-house-benchmark.md) has the details.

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
just profile turns::streamed_reply             # target/flamegraph.svg
```

---

## License

Apache-2.0
