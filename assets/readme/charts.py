"""The benchmark numbers come from docs/in-house-benchmark.json and
docs/terminal-bench-4.json; the resource numbers live only in this file. After a
new run, update them and any README prose that quotes them, then run
`python3 assets/readme/charts.py` from the repository root.

The Codex and Claude logos in logos/ come from LobeHub's icon set (MIT).
"""

import json
import re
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
        '<filter id="glow" x="-30%" y="-150%" width="160%" height="400%">'
        '<feGaussianBlur stdDeviation="8"/>'
        "</filter>"
        + "".join(logo_symbol(tool) for tool in tools)
        + "</defs>"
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

    description = " ".join(
        f"{panel.headline} {panel.caption}: "
        + ", ".join(f"{figure.tool_names[bar.tool]} {bar.label}" for bar in panel.bars)
        + "."
        for panel in figure.panels
    )
    body = "\n  ".join(parts)
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{height}" '
        f'viewBox="0 0 {WIDTH} {height}" font-family="{FONT}" role="img" aria-labelledby="title desc">\n'
        f'  <title id="title">{escape(figure.title)}</title>\n'
        f'  <desc id="desc">{escape(description)}</desc>\n'
        f"  {defs(theme, figure.tool_names)}\n"
        f'  <g style="font-variant-numeric: tabular-nums">\n  {body}\n  </g>\n</svg>\n'
    )


TOOLS = ["kraai", "codex"]


def runs(data: dict) -> dict[str, list[dict]]:
    return {tool: [run for task in data["tasks"].values() for run in task[tool]] for tool in TOOLS}


def mean(values: list[float]) -> float:
    return sum(values) / len(values)


def reduction(values: dict[str, float]) -> str:
    return f"{100 * (1 - values['kraai'] / values['codex']):.0f}%"


def tokens_label(value: float) -> str:
    return f"{value / 1e6:.2f}M" if value >= 1e6 else f"{value / 1e3:.0f}k"


def in_house_benchmark() -> Figure:
    data = json.loads((DOCS / "in-house-benchmark.json").read_text(encoding="utf-8"))
    attempts = runs(data)
    tokens = {tool: sum(run["total_tokens"] for run in attempts[tool]) for tool in TOOLS}
    cost = {tool: sum(run["cost_usd"] for run in attempts[tool]) for tool in TOOLS}
    return Figure(
        name="in-house-benchmark",
        title=f"Kraai and Codex on {len(data['tasks'])} in-house benchmark tasks",
        panels=[
            Panel(reduction(tokens), "fewer tokens", [
                Bar(tool, tokens[tool], tokens_label(tokens[tool])) for tool in TOOLS
            ]),
            Panel(reduction(cost), "lower estimated cost", [
                Bar(tool, cost[tool], f"${cost[tool]:.2f}") for tool in TOOLS
            ]),
        ],
        tool_names={"kraai": "Kraai", "codex": f"Codex {data['versions']['codex']}"},
    )


def terminal_bench() -> Figure:
    data = json.loads((DOCS / "terminal-bench-4.json").read_text(encoding="utf-8"))
    trials = runs(data)
    cost = {tool: mean([run["cost_usd"] for run in trials[tool]]) for tool in TOOLS}
    tokens = {
        tool: mean([run["uncached_input_tokens"] + run["cached_input_tokens"] for run in trials[tool]])
        for tool in TOOLS
    }
    return Figure(
        name="terminal-bench-4",
        title=f"Kraai and Codex on {len(data['tasks'])} Terminal-Bench 4 tasks",
        panels=[
            Panel(reduction(cost), "lower cost per trial", [
                Bar(tool, cost[tool], f"${cost[tool]:.2f}") for tool in TOOLS
            ]),
            Panel(reduction(tokens), "fewer input tokens", [
                Bar(tool, tokens[tool], tokens_label(tokens[tool])) for tool in TOOLS
            ]),
        ],
        tool_names={"kraai": "Kraai", "codex": f"Codex {data['versions']['codex']}"},
    )


def resources() -> Figure:
    tools = ["kraai", "codex", "claude"]

    def bars(values, labels):
        return [Bar(tool, value, label) for tool, value, label in zip(tools, values, labels)]

    return Figure(
        name="resources",
        title="Idle terminal UI memory and CPU for Kraai, Codex and Claude Code",
        panels=[
            Panel("8.9×", "less memory", bars([26.6, 236.5, 269.1], ["26.6 MB", "236.5 MB", "269.1 MB"])),
            Panel("29×", "less CPU at startup", bars([0.05, 1.44, 2.70], ["0.05 s", "1.44 s", "2.70 s"])),
            Panel("4.6×", "less CPU at idle", bars([0.083, 2.08, 0.38], ["0.083%", "2.08%", "0.38%"])),
        ],
        tool_names={"kraai": "Kraai", "codex": "Codex 0.171.0", "claude": "Claude Code 2.1.331"},
    )


def main() -> None:
    for figure in (resources(), in_house_benchmark(), terminal_bench()):
        for mode, theme in THEMES.items():
            path = OUTPUT / f"{figure.name}-{mode}.svg"
            path.write_text(render(figure, theme), encoding="utf-8")
            print(path.relative_to(ROOT))


if __name__ == "__main__":
    main()
