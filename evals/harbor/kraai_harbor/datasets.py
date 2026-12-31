import hashlib
import json
from pathlib import Path


TERMINAL_BENCH = "terminal-bench/terminal-bench@4.1.0"
SOURCE_REPOSITORIES = {TERMINAL_BENCH: {"github.com/harbor-framework/terminal-bench"}}
DISABLED_TASKS = {
    TERMINAL_BENCH: {
        "hof-topology-interpenetration": "Temporarily disabled: web search exposes benchmark solutions and expected answers",
        "fp8-rmsnorm-gemm": "Requires an H100 GPU; disabled for local evaluation",
        "jax-speedrun-gpu": "Requires an H100 GPU; disabled for local evaluation",
        "math-eval-grader": "Requires an H100 GPU; disabled for local evaluation",
        "protein-autointerp-disulfide": "Temporarily disabled: the reference solution's RCSB download (12GC.pdb) returns 404",
        "live-database-cutover": "Temporarily disabled: the reference solution fails stage A with transport errors under rootless Podman",
        "wal-recovery-ordering": "Temporarily disabled: the reference solution's worker gets connection refused under rootless Podman",
        "cumulative-layout-shift": "Disabled: the verifier picks user IDs up to 2^30, beyond the usual rootless Podman range",
        "vba-userform-port": "Disabled: the verifier picks user IDs up to 1,000,000,000, beyond the usual rootless Podman range",
        "shadow-relay": "Disabled: the model often refuses to recover the session key, in Codex as well as Kraai",
        "medical-claims-processing": "Disabled: needs a Playwright MCP server, which the runner does not support",
        "uefi-bootkit": "Disabled: firmware malware task that provider safety checks can block",
        "interleaved-vigenere": "Disabled: code-breaking task that provider safety checks can block",
        "formal-crypto": "Disabled: the model refuses to write the plaintext-recovery attack",
        "ctr-optimization": "Disabled: too slow, the simulated campaign takes at least 4.8 hours",
        "takens-embedding-lean": "Disabled: too slow, and its verifier can fail on slow disks",
    }
}


def disabled_tasks(dataset: str) -> dict[str, str]:
    return DISABLED_TASKS.get(dataset, {})


def source_repositories(dataset: str) -> set[str]:
    return SOURCE_REPOSITORIES.get(dataset, set())


def eligible_tasks(dataset: str, available: set[str], requested: list[str]) -> set[str]:
    disabled = disabled_tasks(dataset)
    rejected = sorted(set(requested) & disabled.keys())
    if rejected:
        raise ValueError("Tasks are temporarily disabled: " + ", ".join(rejected))
    return available - disabled.keys()


def select_tasks(dataset: str, tasks: list[str], count: int) -> list[str]:
    if not 1 <= count <= len(tasks):
        raise ValueError(f"Task count must be between 1 and {len(tasks)}")
    if dataset == TERMINAL_BENCH:
        return order_tasks(dataset, tasks)[:count]
    return sorted(
        tasks, key=lambda task: hashlib.sha256(f"{dataset}/{task}".encode()).digest()
    )[:count]


def order_tasks(dataset: str, tasks: list[str]) -> list[str]:
    if dataset != TERMINAL_BENCH:
        return list(tasks)
    path = Path(__file__).parent / "datasets/terminal-bench-4.1.0-priority.json"
    stats = json.loads(path.read_text())["tasks"]
    unknown = sorted(set(tasks) - stats.keys())
    if unknown:
        raise ValueError(f"Tasks missing from {path.name}: " + ", ".join(unknown))
    return sorted(tasks, key=lambda task: (stats[task]["mean_cost_usd"], task))


def harbor_task_name(dataset: str, task: str) -> str:
    return f"terminal-bench/{task}" if dataset == TERMINAL_BENCH else task


def local_task_name(dataset: str, task: str) -> str:
    return task.removeprefix("terminal-bench/") if dataset == TERMINAL_BENCH else task
