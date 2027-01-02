import hashlib
import json
from collections.abc import Callable
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def cpu_model() -> str:
    lines = Path("/proc/cpuinfo").read_text().splitlines()
    return next((line.split(":", 1)[1].strip() for line in lines if line.startswith("model name")), "")


def cpu_governor() -> str:
    governors = {path.read_text().strip() for path in Path("/sys/devices/system/cpu").glob("cpu*/cpufreq/scaling_governor")}
    return ", ".join(sorted(governors))


def measurement_key(sources: list[str], programs: list[Path], governor: str) -> str:
    digest = hashlib.sha256()
    parts = [(Path(__file__).parent / source).read_bytes() for source in sources]
    machine = [cpu_model().encode(), governor.encode()]
    for part in [*parts, *(str(program).encode() for program in programs), *machine]:
        digest.update(len(part).to_bytes(8) + part)
    return digest.hexdigest()[:16]


class Progress:
    def __init__(self, name: str, keys: dict[str, str], governor: str, check: Callable[[], None]):
        self.path = ROOT / "target" / "readme" / f"{name}.json"
        self.keys = keys
        self.governor = governor
        self.check = check
        saved = json.loads(self.path.read_text()) if self.path.exists() else {}
        self.done: list[dict] = saved["done"] if saved.get("keys") == keys else []

    def add(self, result: dict) -> None:
        self.check()
        if cpu_governor() != self.governor:
            raise RuntimeError(f"The CPU governor changed from {self.governor} during the measurement")
        self.done.append(result)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        partial = self.path.with_suffix(".tmp")
        partial.write_text(json.dumps({"keys": self.keys, "done": self.done}))
        partial.replace(self.path)

    def clear(self) -> None:
        self.path.unlink(missing_ok=True)
