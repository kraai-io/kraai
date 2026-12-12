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

<!-- Remeasure with `just resources`. -->
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/resources-dark.svg">
  <img alt="Idle terminal UI memory and CPU for Kraai, Codex, Claude Code, Pi, OpenCode. 5.4× less memory: Kraai at 24.5 MB, Codex 0.172.0 at 212.9 MB, Claude Code 2.1.332 at 248.6 MB, Pi 1.7.0 at 132.7 MB, OpenCode 2.4.1 at 380.9 MB. 8.6× less CPU at startup: Kraai at 0.09 s, Codex 0.172.0 at 1.20 s, Claude Code 2.1.332 at 2.66 s, Pi 1.7.0 at 0.77 s, OpenCode 2.4.1 at 6.40 s. 0.05% CPU at idle: Kraai at 0.05%, Codex 0.172.0 at 0.12%, Claude Code 2.1.332 at 0.38%, Pi 1.7.0 at &lt;0.02%, OpenCode 2.4.1 at 1.13%." src="assets/readme/resources-light.svg" width="900">
</picture>

Each number is the median of three runs on Linux in a 200×50 tmux pane.
Startup CPU covers the first 30 seconds, idle CPU the 60 seconds after that, and
memory is the proportional set size at the end. Each agent runs in a sandbox
with a fresh home directory and a dummy API key, so it has no logins, plugins,
or MCP servers. An unmeasured launch comes first, so first-run setup doesn't
count. Every process an agent starts counts, including OpenCode's background
server. Each multiple compares Kraai with the closest other agent.

---

## In-house benchmark

Kraai, Codex, Claude Code, Pi and OpenCode on the six in-house benchmark
tasks, five attempts each, all running `gpt-6.2-sol` at medium reasoning
effort. Kraai ran with and without its open-file tool:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/readme/in-house-benchmark-dark.svg">
  <img alt="Kraai, Pi, OpenCode, Codex and Claude Code on 6 in-house benchmark tasks. 8% fewer tokens: Kraai, no open-file tool at 712k, Kraai at 768k, Pi 1.7.0 at 779k, OpenCode 2.4.1 at 2.32M, Codex 0.172.0 at 3.17M, Claude Code 2.1.336 at 4.32M. 5% lower estimated cost: Kraai, no open-file tool at $1.08, Kraai at $1.46, Pi 1.7.0 at $1.13, OpenCode 2.4.1 at $1.80, Codex 0.172.0 at $2.16, Claude Code 2.1.336 at $2.45. 13% fewer requests per attempt: Kraai, no open-file tool at 5.6, Kraai at 5.6, Pi 1.7.0 at 6.6, OpenCode 2.4.1 at 7.6, Codex 0.172.0 at 6.5, Claude Code 2.1.336 at 10.4. 6% less time per attempt: Kraai, no open-file tool at 47s, Kraai at 46s, Pi 1.7.0 at 50s, OpenCode 2.4.1 at 56s, Codex 0.172.0 at 57s, Claude Code 2.1.336 at 99s. 63% cache hit rate: Kraai, no open-file tool at 63%, Kraai at 38%, Pi 1.7.0 at 66%, OpenCode 2.4.1 at 78%, Codex 0.172.0 at 80%, Claude Code 2.1.336 at 84%. 6.6k peak context: Kraai, no open-file tool at 6.6k, Kraai at 7.3k, Pi 1.7.0 at 5.6k, OpenCode 2.4.1 at 12.4k, Codex 0.172.0 at 19.4k, Claude Code 2.1.336 at 15.4k." src="assets/readme/in-house-benchmark-light.svg" width="900">
</picture>

Every run passed all 30 attempts. When an open file changes, Kraai moves it to
the end of the conversation, and everything after its old position misses the
cache. On tasks this short that costs more than the tool saves, so Kraai
without it was the cheapest. The [write-up](docs/in-house-benchmark.md) has the
details.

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
