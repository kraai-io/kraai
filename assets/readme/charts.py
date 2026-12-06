"""The numbers come from docs/in-house-benchmark.json, docs/terminal-bench-4.json,
and docs/resources.json. `just resources` remeasures resources.json and runs this
script, which also writes the resources chart's alt text in README.md. After a new
benchmark run, update any README prose that quotes it, then run
`python3 assets/readme/charts.py` from the repository root.

The Codex, Claude, Pi and OpenCode logos in logos/ come from LobeHub's icon set
(MIT).
"""

import json
import re
import statistics
from dataclasses import dataclass
from html import escape
from pathlib import Path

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

THEMES = {
    "dark": {
        "background": "#000000",
        "border": "#1d1d1f",
        "halo": "#ffffff",
        "halo_opacity": 0.08,
        "text": "#f5f5f7",
        "muted": "#86868b",
        "other": "#333336",
        "bar": ["#636366", "#c7c7cc", "#ffffff"],
        "number": ["#ffffff", "#8e8e93"],
        "glow_opacity": 0.3,
    },
    "light": {
        "background": "#ffffff",
        "border": "#e5e5ea",
        "halo": "#000000",
        "halo_opacity": 0.03,
        "text": "#1d1d1f",
        "muted": "#6e6e73",
        "other": "#e3e3e8",
        "bar": ["#8e8e93", "#3a3a3c", "#1d1d1f"],
        "number": ["#1d1d1f", "#6e6e73"],
        "glow_opacity": 0.18,
    },
}

WIDTH = 900
PAD = 44
GAP = 44
FONT = "'SF Pro Display', -apple-system, BlinkMacSystemFont, Inter, 'Segoe UI', sans-serif"
BAR = 20
BAR_STEP = 52
BARS_TOP = 170
VALUE_ROOM = 76
LOGO = 18


@dataclass
class Bar:
    tool: str
    value: float
    label: str


@dataclass
class Panel:
    headline: str
    caption: str
    bars: list[Bar]


@dataclass
class Figure:
    name: str
    title: str
    panels: list[Panel]
    tool_names: dict[str, str]


def text(x, y, body, size, fill, weight=400, spacing=0.0):
    letter = f' letter-spacing="{spacing}"' if spacing else ""
    return (
        f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" font-weight="{weight}" '
        f'fill="{fill}"{letter}>{escape(body)}</text>'
    )


def pill_bar(x, y, length):
    r = BAR / 2
    return f'x="{x:.1f}" y="{y:.1f}" width="{length:.1f}" height="{BAR}" rx="{r}"'


def logo_symbol(tool: str) -> str:
    """Turns a single-color logo file into a <symbol> that takes the fill of its <use>."""
    source = LOGOS[tool].read_text(encoding="utf-8")
    view_box = re.search(r'viewBox="([^"]+)"', source).group(1)
    inner = source[source.index(">") + 1 : source.rindex("</svg>")]
    inner = re.sub(r"<title>.*?</title>", "", inner)
    inner = inner.replace(' fill="currentColor"', "")
    return f'<symbol id="logo-{tool}" viewBox="{view_box}"><g fill-rule="evenodd">{inner}</g></symbol>'


def stops(colors: list[str]) -> str:
    return "".join(
        f'<stop offset="{i / (len(colors) - 1):.2f}" stop-color="{color}"/>' for i, color in enumerate(colors)
    )


def defs(theme: dict, tools) -> str:
    return (
        "<defs>"
        f'<linearGradient id="kraai" x1="0" y1="0" x2="1" y2="0">{stops(theme["bar"])}</linearGradient>'
        f'<linearGradient id="number" x1="0" y1="0" x2="0" y2="1">{stops(theme["number"])}</linearGradient>'
        '<radialGradient id="halo" cx="0.5" cy="0" r="0.8">'
        f'<stop offset="0" stop-color="{theme["halo"]}" stop-opacity="{theme["halo_opacity"]}"/>'
        f'<stop offset="1" stop-color="{theme["halo"]}" stop-opacity="0"/>'
        "</radialGradient>"
        '<filter id="glow" filterUnits="userSpaceOnUse">'
        '<feGaussianBlur stdDeviation="8"/>'
        "</filter>"
        + "".join(logo_symbol(tool) for tool in tools)
        + "</defs>"
    )


def describe(figure: Figure) -> str:
    return " ".join(
        f"{panel.headline} {panel.caption}: "
        + ", ".join(f"{figure.tool_names[bar.tool]} at {bar.label}" for bar in panel.bars)
        + "."
        for panel in figure.panels
    )


def render(figure: Figure, theme: dict) -> str:
    count = len(figure.panels)
    panel_width = (WIDTH - 2 * PAD - GAP * (count - 1)) / count
    bar_room = panel_width - VALUE_ROOM
    bar_count = max(len(panel.bars) for panel in figure.panels)
    height = BARS_TOP + bar_count * BAR_STEP + 14

    parts = [
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{height - 1}" rx="20" '
        f'fill="{theme["background"]}" stroke="{theme["border"]}"/>',
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{height - 1}" rx="20" fill="url(#halo)"/>',
    ]
    for index, panel in enumerate(figure.panels):
        x = PAD + index * (panel_width + GAP)
        parts.append(text(x, 104, panel.headline, 68, "url(#number)", 700, -2.5))
        parts.append(text(x, 134, panel.caption, 15, theme["text"], 500, -0.2))
        maximum = max(bar.value for bar in panel.bars)
        for b, bar in enumerate(panel.bars):
            y = BARS_TOP + b * BAR_STEP
            kraai = bar.tool == "kraai"
            name_color = theme["text"] if kraai else theme["muted"]
            parts.append(
                f'<use href="#logo-{bar.tool}" x="{x:.1f}" y="{y - LOGO + 5:.1f}" '
                f'width="{LOGO}" height="{LOGO}" fill="{name_color}"/>'
            )
            parts.append(
                text(x + LOGO + 7, y + 2, figure.tool_names[bar.tool], 13, name_color, 600 if kraai else 400)
            )
            length = max(bar_room * bar.value / maximum, BAR)
            shape = pill_bar(x, y + 12, length)
            if kraai:
                parts.append(
                    f'<rect {shape} fill="{theme["halo"]}" opacity="{theme["glow_opacity"]}" filter="url(#glow)"/>'
                )
                parts.append(f'<rect {shape} fill="url(#kraai)"/>')
            else:
                parts.append(f'<rect {shape} fill="{theme["other"]}"/>')
            parts.append(
                text(x + length + 10, y + 27, bar.label, 14, name_color, 600 if kraai else 400, -0.2)
            )

    body = "\n  ".join(parts)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" '
        f'viewBox="0 0 {WIDTH} {height}" font-family="{FONT}" role="img" aria-labelledby="title desc">\n'
        f'  <title id="title">{escape(figure.title)}</title>\n'
        f'  <desc id="desc">{escape(describe(figure))}</desc>\n'
        f"  {defs(theme, figure.tool_names)}\n"
        f'  <g style="font-variant-numeric: tabular-nums">\n  {body}\n  </g>\n</svg>\n'
    )


TOOLS = ["kraai", "codex"]
TOOL_NAMES = {"kraai": "Kraai", "codex": "Codex", "claude": "Claude Code", "pi": "Pi", "opencode": "OpenCode"}


def runs(data: dict, tools: list[str]) -> dict[str, list[dict]]:
    return {tool: [run for task in data["tasks"].values() for run in task[tool]] for tool in tools}


def mean(values: list[float]) -> float:
    return sum(values) / len(values)


def reduction_panel(values: dict[str, float], caption: str, plain_caption: str, label) -> Panel:
    closest = min(value for tool, value in values.items() if tool != "kraai")
    bars = [Bar(tool, value, label(value)) for tool, value in values.items()]
    if values["kraai"] >= closest:
        return Panel(label(values["kraai"]), plain_caption, bars)
    return Panel(f"{100 * (1 - values['kraai'] / closest):.0f}%", caption, bars)


def dollars(value: float) -> str:
    return f"${value:.2f}"


def tokens_label(value: float) -> str:
    return f"{value / 1e6:.2f}M" if value >= 1e6 else f"{value / 1e3:.0f}k"


def in_house_benchmark() -> Figure:
    data = json.loads((DOCS / "in-house-benchmark.json").read_text(encoding="utf-8"))
    tools = list(data["versions"])
    attempts = runs(data, tools)
    tokens = {tool: sum(run["total_tokens"] for run in attempts[tool]) for tool in tools}
    cost = {tool: sum(run["cost_usd"] for run in attempts[tool]) for tool in tools}
    listed = [TOOL_NAMES[tool] for tool in tools]
    names = {
        tool: TOOL_NAMES[tool] if tool == "kraai" else f"{TOOL_NAMES[tool]} {data['versions'][tool]}"
        for tool in tools
    }
    return Figure(
        name="in-house-benchmark",
        title=f"{', '.join(listed[:-1])} and {listed[-1]} on {len(data['tasks'])} in-house benchmark tasks",
        panels=[
            reduction_panel(tokens, "fewer tokens", "tokens", tokens_label),
            reduction_panel(cost, "lower estimated cost", "estimated cost", dollars),
        ],
        tool_names=names,
    )


def terminal_bench() -> Figure:
    data = json.loads((DOCS / "terminal-bench-4.json").read_text(encoding="utf-8"))
    trials = runs(data, TOOLS)
    cost = {tool: mean([run["cost_usd"] for run in trials[tool]]) for tool in TOOLS}
    tokens = {
        tool: mean([run["uncached_input_tokens"] + run["cached_input_tokens"] for run in trials[tool]])
        for tool in TOOLS
    }
    return Figure(
        name="terminal-bench-4",
        title=f"Kraai and Codex on {len(data['tasks'])} Terminal-Bench 4 tasks",
        panels=[
            reduction_panel(cost, "lower cost per trial", "cost per trial", dollars),
            reduction_panel(tokens, "fewer input tokens", "input tokens", tokens_label),
        ],
        tool_names={"kraai": "Kraai", "codex": f"Codex {data['versions']['codex']}"},
    )


def multiple(values: dict[str, float]) -> str | None:
    closest = min(value for tool, value in values.items() if tool != "kraai")
    if values["kraai"] >= closest:
        return None
    ratio = closest / values["kraai"]
    return f"{ratio:.0f}×" if ratio >= 10 else f"{ratio:.1f}×"


def resources() -> Figure:
    data = json.loads((DOCS / "resources.json").read_text(encoding="utf-8"))
    tools = list(TOOL_NAMES)

    def panel(metric: str, caption: str, label) -> Panel:
        values = {tool: statistics.median(run[metric] for run in data["runs"][tool]) for tool in tools}
        headline = multiple(values)
        return Panel(
            headline or label(values["kraai"]),
            f"less {caption}" if headline else caption,
            [Bar(tool, values[tool], label(values[tool])) for tool in tools],
        )

    idle_resolution = 100 * data["cpu_tick_seconds"] / data["idle_seconds"]

    def idle_label(value: float) -> str:
        return f"<{idle_resolution:.2f}%" if value == 0 else f"{value:.2f}%"

    return Figure(
        name="resources",
        title="Idle terminal UI memory and CPU for " + ", ".join(TOOL_NAMES.values()),
        panels=[
            panel("memory_mb", "memory", lambda value: f"{value:.1f} MB"),
            panel("startup_cpu_s", "CPU at startup", lambda value: f"{value:.2f} s"),
            panel("idle_cpu_percent", "CPU at idle", idle_label),
        ],
        tool_names={
            tool: name if tool == "kraai" else f"{name} {data['versions'][tool]}"
            for tool, name in TOOL_NAMES.items()
        },
    )


def write_readme_alt(figure: Figure) -> None:
    readme = ROOT / "README.md"
    alt = escape(f"{figure.title}. {describe(figure)}")
    source = f"assets/readme/{figure.name}-light.svg"
    pattern = re.compile(rf'<img alt="[^"]*" src="{re.escape(source)}"')
    updated, count = pattern.subn(lambda _: f'<img alt="{alt}" src="{source}"', readme.read_text(encoding="utf-8"))
    if count != 1:
        raise SystemExit(f"README.md has {count} images of {source}, expected 1")
    readme.write_text(updated, encoding="utf-8")
    print(readme.relative_to(ROOT))


def main() -> None:
    figures = resources(), in_house_benchmark(), terminal_bench()
    for figure in figures:
        for mode, theme in THEMES.items():
            path = OUTPUT / f"{figure.name}-{mode}.svg"
            path.write_text(render(figure, theme), encoding="utf-8")
            print(path.relative_to(ROOT))
    write_readme_alt(figures[0])


if __name__ == "__main__":
    main()
