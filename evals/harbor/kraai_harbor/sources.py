import json
import re
from pathlib import Path

_URL = re.compile(r"https?://[^\s\"'<>\\`()\[\]{}]+")


def repositories(registry: Path) -> set[str]:
    if not registry.is_file():
        return set()
    return {
        re.sub(r"^https?://|\.git$", "", task["git_url"])
        for dataset in json.loads(registry.read_text())
        for task in dataset.get("tasks", [])
        if isinstance(task.get("git_url"), str)
    }


def source_urls(trial: Path, task: str, known: set[str]) -> list[str]:
    name = re.compile(rf"/{re.escape(task.split('/')[-1])}(?:[/?#.]|$)")
    repository = re.compile(
        rf"://(?:{'|'.join(map(re.escape, known))})(?:\.git)?(?:[/?#]|$)"
    )
    found = set()
    for path in sorted((trial / "agent").rglob("*")):
        if path.is_symlink() or not path.is_file():
            continue
        text = path.read_bytes().decode(errors="replace")
        for url in _URL.findall(text):
            url = url.rstrip(".,;:!?")
            if name.search(url) or (known and repository.search(url)):
                found.add(url)
    return sorted(found)
