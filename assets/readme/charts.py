"""The numbers come from docs/in-house-benchmark.json, docs/terminal-bench-4.json,
docs/resources.json and docs/active-resources.json. `just resources` remeasures
the last two and runs this script, which also writes the charts' alt text in
README.md. After a new benchmark run, update any README prose that quotes it,
then run `python3 assets/readme/charts.py` from the repository root.

The Codex, Claude, Pi and OpenCode logos in logos/ come from LobeHub's icon set
(MIT).
"""

import json
import re
from collections.abc import Callable
from dataclasses import dataclass
from functools import cached_property
from html import escape
from pathlib import Path

from estimates import Estimate, equal_task_rate, equal_tasks, pooled, ratio, repeated

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = Path(__file__).parent
DOCS = ROOT / "docs"
LOGOS = {
    "kraai": ROOT / "assets" / "brand" / "svg" / "kraai-symbol-currentColor.svg",
    "codex": OUTPUT / "logos" / "codex.svg",
    "claude": OUTPUT / "logos" / "claude.svg",
    "pi": OUTPUT / "logos" / "pi.svg",
    "opencode": OUTPUT / "logos" / "opencode.svg",
}
TOOL_NAMES = {"kraai": "Kraai", "codex": "Codex", "claude": "Claude Code", "pi": "Pi", "opencode": "OpenCode"}

THEMES = {
    "dark": {
        "background": "#000000",
        "border": "#1d1d1f",
        "text": "#f5f5f7",
        "muted": "#8e8e93",
        "kraai": "#ffffff",
        "other": "#5a5a5f",
    },
    "light": {
        "background": "#ffffff",
        "border": "#e5e5ea",
        "text": "#1d1d1f",
        "muted": "#6e6e73",
        "kraai": "#1d1d1f",
        "other": "#b9b9c0",
    },
}

WIDTH = 900
PAD = 44
GAP = 44
COLUMNS = 3
PANEL_WIDTH = (WIDTH - 2 * PAD - GAP * (COLUMNS - 1)) / COLUMNS
FONT = "'SF Pro Display', -apple-system, BlinkMacSystemFont, Inter, 'Segoe UI', sans-serif"
PANELS_TOP = 104
ROWS_TOP = 134
ROW_STEP = 46
LOGO = 16
BAR = 14
WHISKER = 1.8
SMALLEST_WHISKER = 3
MARGIN_SIZE = 11
MARGIN_GAP = 7
INTER_TNUM_EM = {".": 0.28, " ": 0.28, "k": 0.56, "M": 0.9, "$": 0.64, "%": 0.98, "s": 0.54, "B": 0.65, "i": 0.25}


@dataclass(frozen=True)
class Scale:
    decimals: int = 0
    unit: float = 1
    prefix: str = ""
    suffix: str = ""

    def label(self, value: float) -> str:
        return f"{self.prefix}{value / self.unit:.{self.decimals}f}{self.suffix}"

    def margin(self, value: float) -> str:
        return f"±{self.label(max(value, self.unit * 10**-self.decimals))}"


@dataclass
class Metric:
    noun: str
    detail: str
    words: tuple[str, str]
    scale: Callable[[float], Scale]
    estimates: dict[str, Estimate]
    higher_is_better: bool = False

    @cached_property
    def against(self) -> dict[str, Estimate]:
        kraai = self.estimates["kraai"]
        return {tool: ratio(kraai, other) for tool, other in self.estimates.items() if tool != "kraai"}

    def tied(self, tool: str) -> bool:
        return self.against[tool].low <= 1 <= self.against[tool].high

    def beats_kraai(self, tool: str) -> bool:
        return not self.tied(tool) and (self.against[tool].value < 1) == self.higher_is_better

    @cached_property
    def order(self) -> list[str]:
        others = sorted(self.against, key=lambda tool: self.estimates[tool].value, reverse=self.higher_is_better)
        ahead = [tool for tool in others if self.beats_kraai(tool)]
        return [*ahead, "kraai", *(tool for tool in others if tool not in ahead)]

    @cached_property
    def rival(self) -> str:
        return next(tool for tool in self.order if tool != "kraai")

    @property
    def headline(self) -> str:
        return "Tied" if self.tied(self.rival) else f"{abs(self.against[self.rival].value - 1):.0%}"

    @property
    def headline_margin(self) -> str:
        if self.tied(self.rival):
            return ""
        points = 100 * self.against[self.rival].margin
        return f"±{points:.0f}" if points >= 0.95 else f"±{max(points, 0.1):.1f}"

    @property
    def caption(self) -> str:
        rival = TOOL_NAMES[self.rival]
        if self.tied(self.rival):
            return f"with {rival} on {self.noun}"
        return f"{self.words[self.against[self.rival].value > 1]} {self.noun} than {rival}"


@dataclass
class Figure:
    name: str
    title: str
    subtitle: str
    metrics: list[Metric]
    versions: dict[str, str]

    def describe(self) -> str:
        names = {tool: f"{name} {self.versions.get(tool, '')}".strip() for tool, name in TOOL_NAMES.items()}
        panels = []
        for metric in self.metrics:
            rows = []
            for tool in metric.order:
                estimate = metric.estimates[tool]
                scale = metric.scale(estimate.value)
                rows.append(f"{names[tool]} at {scale.label(estimate.value)} {scale.margin(estimate.margin)}")
            headline = " ".join(filter(None, [metric.headline, metric.headline_margin, metric.caption]))
            panels.append(f"{headline}. {metric.detail}: {', '.join(rows)}.")
        return f"{self.title}. {self.subtitle}. {' '.join(panels)}"


def text(x, y, body, size, fill, weight=400, anchor="", spacing=-0.1):
    extra = f' text-anchor="{anchor}"' if anchor else ""
    return (
        f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" font-weight="{weight}" '
        f'fill="{fill}" letter-spacing="{spacing}"{extra}>{body}</text>'
    )


def text_width(body: str, size: float) -> float:
    return sum(INTER_TNUM_EM.get(character, 0.64) * size for character in body)


def rect(x, y, width, height, fill):
    return f'<rect x="{x:.2f}" y="{y:.2f}" width="{width:.2f}" height="{height:.2f}" fill="{fill}"/>'


def logo_symbol(tool: str) -> str:
    """Turns a single-color logo file into a <symbol> that takes the fill of its <use>."""
    source = LOGOS[tool].read_text(encoding="utf-8")
    view_box = re.search(r'viewBox="([^"]+)"', source).group(1)
    inner = source[source.index(">") + 1 : source.rindex("</svg>")]
    inner = re.sub(r"<title>.*?</title>", "", inner)
    inner = inner.replace(' fill="currentColor"', "")
    return f'<symbol id="logo-{tool}" viewBox="{view_box}"><g fill-rule="evenodd">{inner}</g></symbol>'


def error_bar(low, average, high, y, inside, outside) -> list[str]:
    if high - low < SMALLEST_WHISKER:
        return []
    middle = y + (BAR - WHISKER) / 2
    cap = BAR - 5
    return [
        rect(low, middle, average - low, WHISKER, inside),
        rect(low - WHISKER / 2, y + 2.5, WHISKER, cap, inside),
        rect(average, middle, high - average, WHISKER, outside),
        rect(high - WHISKER / 2, y + 2.5, WHISKER, cap, outside),
    ]


def render_metric(metric: Metric, x: float, top: float, theme: dict) -> list[str]:
    margin = metric.headline_margin and (
        f'<tspan dx="9" font-size="22" font-weight="500" letter-spacing="0" fill="{theme["muted"]}">'
        f"{metric.headline_margin}</tspan>"
    )
    parts = [
        text(x - 2, top + 50, metric.headline + margin, 54, theme["text"], 700, spacing=-2.5),
        text(x, top + 78, escape(metric.caption), 15, theme["text"], 500, spacing=-0.2),
        text(x, top + 98, escape(metric.detail), 12.5, theme["muted"]),
    ]
    margins = {
        tool: metric.scale(estimate.value).margin(estimate.margin) for tool, estimate in metric.estimates.items()
    }
    step = min(
        (PANEL_WIDTH - MARGIN_GAP - text_width(margins[tool], MARGIN_SIZE)) / estimate.high
        for tool, estimate in metric.estimates.items()
    )
    kraai_end = x + step * metric.estimates["kraai"].value
    for index, tool in enumerate(metric.order):
        y = top + ROWS_TOP + index * ROW_STEP
        estimate = metric.estimates[tool]
        kraai = tool == "kraai"
        color = theme["text"] if kraai else theme["muted"]
        weight = 600 if kraai else 400
        label = metric.scale(estimate.value).label(estimate.value)
        average = x + step * estimate.value
        bar_top = y + 9
        margin_start = max(x + step * estimate.high, kraai_end if tool != "kraai" else 0) + MARGIN_GAP
        parts += [
            f'<use href="#logo-{tool}" x="{x:.1f}" y="{y - 12:.1f}" width="{LOGO}" height="{LOGO}" fill="{color}"/>',
            text(x + LOGO + 7, y + 1, TOOL_NAMES[tool], 13, color, weight),
            text(x + PANEL_WIDTH, y + 1, label, 13, color, weight, "end"),
            rect(x, bar_top, average - x, BAR, theme["kraai" if kraai else "other"]),
            text(margin_start, bar_top + 11, margins[tool], MARGIN_SIZE, theme["muted"], spacing=0),
        ]
        if not kraai:
            parts.append(
                f'<line x1="{kraai_end:.2f}" x2="{kraai_end:.2f}" y1="{bar_top - 3}" y2="{bar_top + BAR + 3}" '
                f'stroke="{theme["text"]}" stroke-width="1.25" stroke-dasharray="3 2.5"/>'
            )
        parts += error_bar(
            x + step * estimate.low,
            average,
            x + step * estimate.high,
            bar_top,
            theme["background" if kraai else "text"],
            theme["text"],
        )
    return parts


def render(figure: Figure, theme: dict) -> str:
    rows = -(-len(figure.metrics) // COLUMNS)
    panel_height = ROWS_TOP + ROW_STEP * max(len(metric.estimates) for metric in figure.metrics)
    height = PANELS_TOP + rows * (panel_height + GAP) + PAD - GAP - 18
    parts = [
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{height - 1}" rx="20" '
        f'fill="{theme["background"]}" stroke="{theme["border"]}"/>',
        text(PAD, 54, escape(figure.title), 20, theme["text"], 600, spacing=-0.4),
        text(PAD, 76, escape(figure.subtitle), 13, theme["muted"]),
    ]
    for index, metric in enumerate(figure.metrics):
        x = PAD + index % COLUMNS * (PANEL_WIDTH + GAP)
        parts += render_metric(metric, x, PANELS_TOP + index // COLUMNS * (panel_height + GAP), theme)
    logos = "".join(logo_symbol(tool) for tool in figure.metrics[0].estimates)
    body = "\n  ".join(parts)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" '
        f'viewBox="0 0 {WIDTH} {height}" font-family="{FONT}" role="img" aria-labelledby="title desc">\n'
        f'  <title id="title">{escape(figure.title)}</title>\n'
        f'  <desc id="desc">{escape(figure.describe())}</desc>\n'
        f"  <defs>{logos}</defs>\n"
        f'  <g style="font-variant-numeric: tabular-nums">\n  {body}\n  </g>\n</svg>\n'
    )


COUNT = ("fewer", "more")
AMOUNT = ("less", "more")
LEVEL = ("lower", "higher")


def fixed(*args, **kwargs) -> Callable[[float], Scale]:
    scale = Scale(*args, **kwargs)
    return lambda _: scale


def tokens(value: float) -> Scale:
    return Scale(2, 1e6, suffix="M") if value >= 1e6 else Scale(0 if value >= 2e4 else 1, 1e3, suffix="k")


def instructions(value: float) -> Scale:
    if value >= 1e9:
        return Scale(2, 1e9, suffix="B")
    return Scale(0 if value >= 1e7 else 1, 1e6, suffix="M")


def memory(value: float) -> Scale:
    return Scale(0 if value >= 100 else 1, suffix=" MiB")


def milliseconds(value: float) -> Scale:
    return Scale(0 if value >= 100 else 1 if value >= 10 else 2, suffix=" ms")


PERCENT = fixed(unit=0.01, suffix="%")


def in_house_benchmark() -> Figure:
    data = json.loads((DOCS / "in-house-benchmark.json").read_text(encoding="utf-8"))
    tasks = list(data["tasks"].values())
    versions = data["versions"]

    def equal_weight(metric: str) -> dict[str, Estimate]:
        return {tool: equal_tasks([[run[metric] for run in task[tool]] for task in tasks]) for tool in versions}

    def hit_rate(run: dict) -> float:
        return run["cached_input_tokens"] / (run["cached_input_tokens"] + run["uncached_input_tokens"])

    cache_hits = {tool: equal_task_rate([[hit_rate(run) for run in task[tool]] for task in tasks]) for tool in versions}
    attempts = len(tasks[0]["kraai"])
    return Figure(
        name="in-house-benchmark",
        title="In-house benchmark",
        subtitle=f"{len(tasks)} coding tasks, each run {attempts} times with every tool",
        metrics=[
            Metric("tokens", "Tokens per attempt, fewer is better", COUNT, tokens, equal_weight("total_tokens")),
            Metric(
                "cost",
                "Cost per attempt, lower is better",
                LEVEL,
                fixed(3, prefix="$"),
                equal_weight("cost_usd"),
            ),
            Metric("requests", "Requests per attempt, fewer is better", COUNT, fixed(1), equal_weight("requests")),
            Metric("time", "Time per attempt, less is better", AMOUNT, fixed(suffix=" s"), equal_weight("duration_s")),
            Metric("cache hits", "Cache hit rate, higher is better", COUNT, PERCENT, cache_hits, True),
            Metric(
                "context",
                "Peak context, smaller is better",
                AMOUNT,
                fixed(1, 1e3, suffix="k"),
                equal_weight("peak_context_tokens"),
            ),
        ],
        versions={tool: version for tool, version in versions.items() if tool != "kraai"},
    )


def terminal_bench() -> Figure:
    data = json.loads((DOCS / "terminal-bench-4.json").read_text(encoding="utf-8"))
    tasks = list(data["tasks"].values())

    def per(metric: str, count: Callable[[dict], float] = lambda _: 1) -> dict[str, Estimate]:
        return {
            tool: pooled([[(run[metric], count(run)) for run in task[tool]] for task in tasks])
            for tool in ("kraai", "codex")
        }

    dollars = fixed(2, prefix="$")
    return Figure(
        name="terminal-bench-4",
        title="Terminal-Bench 4.1",
        subtitle=f"{len(tasks)} tasks, each run {len(tasks[0]['kraai'])} times with both tools",
        metrics=[
            Metric("cost", "Cost per trial, lower is better", LEVEL, dollars, per("cost_usd")),
            Metric(
                "cost",
                "Cost per passed trial, lower is better",
                LEVEL,
                dollars,
                per("cost_usd", lambda run: run["passed"]),
            ),
            Metric("passes", "Trials passed, more is better", COUNT, PERCENT, per("passed"), True),
            Metric("output tokens", "Output tokens per trial, fewer is better", COUNT, tokens, per("output_tokens")),
            Metric(
                "uncached input",
                "Uncached input per trial, less is better",
                AMOUNT,
                tokens,
                per("uncached_input_tokens"),
            ),
            Metric(
                "cached input", "Cached input per trial, less is better", AMOUNT, tokens, per("cached_input_tokens")
            ),
        ],
        versions=data["versions"],
    )


def resources(active=False) -> Figure:
    name = "active-resources" if active else "resources"
    data = json.loads((DOCS / f"{name}.json").read_text(encoding="utf-8"))

    def measured(metric: str) -> dict[str, Estimate]:
        def value(run):
            for field in metric.split("."):
                run = run[field]
            return run

        return {tool: repeated([value(run) for run in data["runs"][tool]]) for tool in TOOL_NAMES}

    def time(metric: str, detail: str) -> Metric:
        return Metric("time", f"{detail}, less is better", AMOUNT, milliseconds, measured(metric))

    def work(metric: str, detail: str) -> Metric:
        return Metric("CPU work", f"Instructions {detail}, fewer is better", AMOUNT, instructions, measured(metric))

    def space(metric: str, detail: str) -> Metric:
        return Metric("memory", f"{detail}, less is better", AMOUNT, memory, measured(metric))

    def latency(metric: str, detail: str) -> Metric:
        return Metric("key latency", f"{detail}, lower is better", LEVEL, milliseconds, measured(metric))

    if active:
        title = "While the agents are working"
        metrics = [
            time("first.first_ms", "Time to first text"),
            time("stream.last_ms", "Time to display 32 KiB"),
            latency("typing.key_p95_ms", "Key latency mid-reply, p95"),
            time("tools.last_ms", "Time for 3 file reads"),
            time("after_history.first_ms", "First text after 128 KiB"),
            time("reopen_ms", "Time to reopen the chat"),
            work("parallel.instructions", "for 8 replies"),
            space("parallel.peak_sampled_mib", "Peak with 8 replies"),
            space("parallel.settled_mib", "2 s after 8 replies"),
        ]
    else:
        title = "Memory, CPU and typing latency"
        metrics = [
            space("memory_mib", "With 1 terminal open"),
            work("startup_instructions", "at startup"),
            work("idle_instructions", f"in {data['idle_seconds']} s idle"),
            space("total_memory_mib", f"With {data['terminals']} terminals open"),
            work("typing_instructions", f"for {data['keys']} keys"),
            latency("key_p95_ms", "Key latency at p95"),
        ]
    return Figure(
        name=name,
        title=title,
        subtitle=f"{len(data['runs']['kraai'])} runs of every tool",
        metrics=metrics,
        versions={tool: version for tool, version in data["versions"].items() if tool != "kraai"},
    )


def write_readme_alt(figure: Figure) -> None:
    readme = ROOT / "README.md"
    alt = escape(figure.describe())
    source = f"assets/readme/{figure.name}-light.svg"
    pattern = re.compile(rf'<img alt="[^"]*" src="{re.escape(source)}"')
    updated, count = pattern.subn(lambda _: f'<img alt="{alt}" src="{source}"', readme.read_text(encoding="utf-8"))
    if count != 1:
        raise SystemExit(f"README.md has {count} images of {source}, expected 1")
    readme.write_text(updated, encoding="utf-8")
    print(readme.relative_to(ROOT))


def main() -> None:
    figures = resources(), in_house_benchmark(), terminal_bench(), resources(active=True)
    for figure in figures:
        for mode, theme in THEMES.items():
            path = OUTPUT / f"{figure.name}-{mode}.svg"
            path.write_text(render(figure, theme), encoding="utf-8")
            print(path.relative_to(ROOT))
    for figure in figures:
        write_readme_alt(figure)


if __name__ == "__main__":
    main()
