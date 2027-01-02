# Terminal-Bench 4: Kraai and Codex

Kraai ran from 2026-12-29 to 2026-12-31 with `gpt-6.3-astra` at max reasoning
effort, five trials per task. The Codex numbers come from Codex 0.177.1's
[published leaderboard run](https://hub.harborframework.com/jobs/4b30c4e8-e97e-5c34-9e4f-05dfc27246f6)
with the same model and effort, also five trials per task, filtered to the same
tasks. That run was on a different machine.

Cost is an estimate at flat API prices ($8/M input, $0.40/M cached input, $40/M
output), worked out from token counts for both. It leaves out any surcharge for
long requests, so Codex's figures here are lower than the leaderboard's.

## Results

Means per trial:

| | Kraai | Codex 0.177.1 |
|---|---|---|
| Trials passed | 174 of 250 | 167 of 250 |
| Input tokens | 3.29M | 3.56M |
| Uncached input | 97k | 115k |
| Cached input | 3.19M | 3.44M |
| Output, with reasoning | 33k | 47k |
| Estimated cost | $3.37 | $4.17 |
| Estimated cost per passed trial | $4.84 | $6.24 |

Kraai costs 19% less per trial and is cheaper on 46 of the 50 tasks. Output is
most of the difference, $0.55 of the $0.80.

The margins in the README chart cover repeating these 50 tasks. By that
measure Kraai costs 15.5% to 22.8% less per trial, and the gaps in pass rate and
cached input are ties.

The choice of tasks matters too. Resampling the 50 tasks puts Kraai's pass rate
between 1.6 points behind and 7.6 points ahead, 95% of the time. The same method
puts the cost saving between 16% and 23%.

| Task | Kraai passed | Kraai cost | Codex passed | Codex cost |
|---|---|---|---|---|
| `atrx-vep-crispr` | 1 of 5 | $1.52 | 4 of 5 | $2.33 |
| `batched-eval-parity` | 0 of 5 | $3.11 | 0 of 5 | $3.90 |
| `biped-contact-dynamics` | 5 of 5 | $4.90 | 5 of 5 | $4.69 |
| `bun-sourcemap-leak` | 0 of 5 | $1.68 | 0 of 5 | $2.09 |
| `cad-model` | 5 of 5 | $0.86 | 5 of 5 | $1.07 |
| `cargo-flight-dispatch` | 0 of 5 | $1.50 | 0 of 5 | $1.99 |
| `coq-block-bound` | 5 of 5 | $0.77 | 5 of 5 | $1.66 |
| `data-anonymization` | 0 of 5 | $2.51 | 0 of 5 | $3.32 |
| `distributed-dedup` | 5 of 5 | $6.10 | 5 of 5 | $9.19 |
| `embedding-drift-monitor` | 5 of 5 | $1.84 | 5 of 5 | $1.77 |
| `fin-saccr-rwa` | 5 of 5 | $2.79 | 5 of 5 | $4.30 |
| `foodstuff-beta-activity` | 0 of 5 | $0.71 | 0 of 5 | $1.09 |
| `freecad-impeller` | 0 of 5 | $1.76 | 0 of 5 | $2.41 |
| `freecad-platform-drawing` | 5 of 5 | $1.09 | 5 of 5 | $1.46 |
| `freecad-spring-clip` | 5 of 5 | $1.19 | 5 of 5 | $1.73 |
| `freight-dispatch-shift` | 0 of 5 | $3.89 | 0 of 5 | $4.47 |
| `glycan-ms2-elucidation` | 0 of 5 | $0.35 | 0 of 5 | $0.61 |
| `gsea-proteomics` | 0 of 5 | $1.16 | 0 of 5 | $1.42 |
| `heat-pump-warranty` | 5 of 5 | $2.02 | 5 of 5 | $2.06 |
| `html-js-filter` | 3 of 5 | $2.67 | 0 of 5 | $4.82 |
| `intrastat-meldung` | 4 of 5 | $3.53 | 2 of 5 | $3.63 |
| `ks-solver-cpp` | 5 of 5 | $4.22 | 5 of 5 | $5.76 |
| `kv-live-surgery` | 5 of 5 | $3.30 | 5 of 5 | $4.98 |
| `lake-temp-glm` | 5 of 5 | $12.14 | 5 of 5 | $14.27 |
| `layout-config-recreation` | 5 of 5 | $7.69 | 5 of 5 | $9.85 |
| `layout-config-recreation2` | 5 of 5 | $0.73 | 5 of 5 | $1.12 |
| `legacy-utility-triage` | 5 of 5 | $3.95 | 5 of 5 | $4.51 |
| `mp-checkpoint-consolidation` | 5 of 5 | $3.28 | 5 of 5 | $4.11 |
| `music-harmony` | 4 of 5 | $4.54 | 3 of 5 | $4.93 |
| `mvcc-lsm-compaction` | 5 of 5 | $0.84 | 2 of 5 | $0.85 |
| `nextjs-performance` | 5 of 5 | $4.99 | 5 of 5 | $7.03 |
| `ontology-kg-querying` | 0 of 5 | $4.75 | 0 of 5 | $5.49 |
| `payments-pipeline-fix` | 5 of 5 | $5.64 | 5 of 5 | $5.08 |
| `photonic-waveguide-routing` | 5 of 5 | $2.51 | 5 of 5 | $2.77 |
| `pretrain-shard-corruption` | 5 of 5 | $0.97 | 5 of 5 | $1.44 |
| `production-planning` | 5 of 5 | $1.69 | 4 of 5 | $2.11 |
| `react-lead-form` | 3 of 5 | $3.48 | 3 of 5 | $5.13 |
| `retro-console-soc` | 5 of 5 | $4.95 | 5 of 5 | $6.31 |
| `risk-scorer-replay` | 5 of 5 | $2.34 | 5 of 5 | $2.95 |
| `roy-polymorph-cn` | 0 of 5 | $0.50 | 0 of 5 | $0.61 |
| `rs-archive-clone` | 5 of 5 | $5.48 | 5 of 5 | $7.40 |
| `satb-audio-transcription` | 5 of 5 | $0.72 | 5 of 5 | $1.21 |
| `session-window-debug` | 5 of 5 | $1.64 | 4 of 5 | $2.14 |
| `sglang-qwen-burst` | 0 of 5 | $12.71 | 0 of 5 | $14.79 |
| `sound-change-cascade` | 5 of 5 | $1.12 | 5 of 5 | $1.37 |
| `telecom-entity-resolution` | 5 of 5 | $3.82 | 5 of 5 | $4.66 |
| `vf2-speedup-networkx` | 4 of 5 | $5.45 | 5 of 5 | $6.68 |
| `vllm-deepseek-streaming` | 0 of 5 | $10.60 | 0 of 5 | $11.87 |
| `vpp-loss-divergence` | 5 of 5 | $2.26 | 5 of 5 | $2.17 |
| `wdm-design` | 5 of 5 | $6.02 | 5 of 5 | $6.78 |

Costs are means per trial. One `music-harmony` trial counts as a fail. Its
grader wrote a score of 0, then hit its time limit.

## Tasks left out

The benchmark has 66 tasks. These 16 are not in any number above:

- The model often refuses, or a provider's safety checks can block it:
  `formal-crypto`, `interleaved-vigenere`, `shadow-relay`, `uefi-bootkit`.
- Too slow to run five times here: `ctr-optimization`, `takens-embedding-lean`.
- Needs an H100 GPU: `fp8-rmsnorm-gemm`, `jax-speedrun-gpu`,
  `math-eval-grader`.
- Doesn't work under the eval's rootless Podman setup:
  `cumulative-layout-shift`, `live-database-cutover`, `vba-userform-port`,
  `wal-recovery-ordering`.
- Needs a Playwright MCP server: `medical-claims-processing`.
- Its reference solution needs a download that no longer exists:
  `protein-autointerp-disulfide`.
- Web search exposes the answers: `hof-topology-interpenetration`.

## Data

[`terminal-bench-4.json`](terminal-bench-4.json) has each trial's result, tokens
and estimated cost, for Kraai and Codex.
