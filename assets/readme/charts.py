"""The numbers come from docs/in-house-benchmark.json, docs/terminal-bench-4.json,
and docs/resources.json. `just resources` remeasures resources.json and runs this
script, which also writes the charts' alt text in README.md. After a new
benchmark run, update any README prose that quotes it,
then run `python3 assets/readme/charts.py` from the repository root.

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
    "kraai-no-open-file-tool": ROOT / "assets" / "brand" / "svg" / "kraai-symbol-currentColor.svg",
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
BARS_TOP = 158
LABEL_GAP = 10
LABEL_SIZE = 14
LABEL_SPACING = -0.2
INTER_SEMIBOLD_TNUM_EM = {".": 0.27, " ": 0.27, "k": 0.57, "M": 0.92, "$": 0.65, "%": 1.0, "s": 0.55, "<": 0.65, "B": 0.66}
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
    columns: int = 0


def text(x, y, body, size, fill, weight=400, spacing=0.0):
    letter = f' letter-spacing="{spacing}"' if spacing else ""
    return (
        f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size}" font-weight="{weight}" '
        f'fill="{fill}"{letter}>{escape(body)}</text>'
    )


def label_width(label: str) -> float:
    return sum(INTER_SEMIBOLD_TNUM_EM.get(ch, 0.65) * LABEL_SIZE + LABEL_SPACING for ch in label)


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
    columns = figure.columns or len(figure.panels)
    rows = -(-len(figure.panels) // columns)
    panel_width = (WIDTH - 2 * PAD - GAP * (columns - 1)) / columns
    bar_count = max(len(panel.bars) for panel in figure.panels)
    bars_bottom = BARS_TOP + (bar_count - 1) * BAR_STEP + 12 + BAR
    row_step = bars_bottom + GAP - PAD
    height = (rows - 1) * row_step + bars_bottom + PAD

    parts = [
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{height - 1}" rx="20" '
        f'fill="{theme["background"]}" stroke="{theme["border"]}"/>',
        f'<rect x="0.5" y="0.5" width="{WIDTH - 1}" height="{height - 1}" rx="20" fill="url(#halo)"/>',
    ]
    for index, panel in enumerate(figure.panels):
        x = PAD + index % columns * (panel_width + GAP)
        top = index // columns * row_step
        size = 54 if len(panel.headline) > 5 else 68
        parts.append(text(x, top + 92, panel.headline, size, "url(#number)", 700, -2.5))
        parts.append(text(x, top + 122, panel.caption, 15, theme["text"], 500, -0.2))
        scale = min(
            ((panel_width - LABEL_GAP - label_width(bar.label)) / bar.value for bar in panel.bars if bar.value),
            default=0,
        )
        for b, bar in enumerate(panel.bars):
            y = top + BARS_TOP + b * BAR_STEP
            kraai = is_kraai(bar.tool)
            name_color = theme["text"] if kraai else theme["muted"]
            parts.append(
                f'<use href="#logo-{bar.tool}" x="{x:.1f}" y="{y - LOGO + 5:.1f}" '
                f'width="{LOGO}" height="{LOGO}" fill="{name_color}"/>'
            )
            parts.append(
                text(x + LOGO + 7, y + 2, figure.tool_names[bar.tool], 13, name_color, 600 if kraai else 400)
            )
            length = scale * bar.value if figure.name in {"resources", "active-resources"} else max(scale * bar.value, BAR)
            shape = pill_bar(x, y + 12, length)
            if kraai:
                parts.append(
                    f'<rect {shape} fill="{theme["halo"]}" opacity="{theme["glow_opacity"]}" filter="url(#glow)"/>'
                )
                parts.append(f'<rect {shape} fill="url(#kraai)"/>')
            else:
                parts.append(f'<rect {shape} fill="{theme["other"]}"/>')
            parts.append(
                text(
                    x + length + LABEL_GAP,
                    y + 27,
                    bar.label,
                    LABEL_SIZE,
                    name_color,
                    600 if kraai else 400,
                    LABEL_SPACING,
                )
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


TOOL_NAMES = {"kraai": "Kraai", "codex": "Codex", "claude": "Claude Code", "pi": "Pi", "opencode": "OpenCode"}
KRAAI_VARIANTS = {"kraai-no-open-file-tool": "Kraai, no open-file tool"}


def is_kraai(tool: str) -> bool:
    return tool == "kraai" or tool in KRAAI_VARIANTS


def runs(data: dict, tools: list[str]) -> dict[str, list[dict]]:
    return {tool: [run for task in data["tasks"].values() for run in task[tool]] for tool in tools}


def mean(values: list[float]) -> float:
    return sum(values) / len(values)


def reduction_panel(
    values: dict[str, float], caption: str, plain_caption: str, label, lead: str = "kraai"
) -> Panel:
    closest = min(value for tool, value in values.items() if not is_kraai(tool))
    bars = [Bar(tool, value, label(value)) for tool, value in values.items()]
    if values[lead] >= closest:
        return Panel(label(values[lead]), plain_caption, bars)
    return Panel(f"{100 * (1 - values[lead] / closest):.0f}%", caption, bars)


def dollars(value: float) -> str:
    return f"${value:.2f}"


def tokens_label(value: float) -> str:
    return f"{value / 1e6:.2f}M" if value >= 1e6 else f"{value / 1e3:.0f}k"


def rate_panel(values: dict[str, float], caption: str, lead: str) -> Panel:
    closest = max(value for tool, value in values.items() if not is_kraai(tool))
    bars = [Bar(tool, value, f"{100 * value:.0f}%") for tool, value in values.items()]
    if values[lead] <= closest:
        return Panel(f"{100 * values[lead]:.0f}%", caption, bars)
    return Panel(f"+{100 * (values[lead] - closest):.0f}", f"points higher {caption}", bars)


def rank_tools(metrics: list[tuple[dict[str, float], bool]]) -> list[str]:
    def rank(values: dict[str, float], higher: bool, tool: str) -> float:
        better = sum(value > values[tool] if higher else value < values[tool] for value in values.values())
        tied = sum(value == values[tool] for value in values.values())
        return better + (tied + 1) / 2

    def distance(values: dict[str, float], higher: bool, tool: str) -> float:
        return max(values.values()) / values[tool] if higher else values[tool] / min(values.values())

    def score(tool: str) -> tuple[float, float]:
        return (
            mean([rank(values, higher, tool) for values, higher in metrics]),
            mean([distance(values, higher, tool) for values, higher in metrics]),
        )

    return sorted(metrics[0][0], key=score)


def in_house_benchmark() -> Figure:
    data = json.loads((DOCS / "in-house-benchmark.json").read_text(encoding="utf-8"))
    attempts = runs(data, list(data["versions"]))

    def total(metric: str) -> dict[str, float]:
        return {tool: sum(run[metric] for run in tool_runs) for tool, tool_runs in attempts.items()}

    def per_attempt(metric: str) -> dict[str, float]:
        return {tool: mean([run[metric] for run in tool_runs]) for tool, tool_runs in attempts.items()}

    tokens = total("total_tokens")
    cost = total("cost_usd")
    requests = per_attempt("requests")
    duration = per_attempt("duration_s")
    cached = total("cached_input_tokens")
    uncached = total("uncached_input_tokens")
    cache_rate = {tool: cached[tool] / (cached[tool] + uncached[tool]) for tool in attempts}
    peak_context = per_attempt("peak_context_tokens")
    tools = rank_tools(
        [
            (tokens, False),
            (cost, False),
            (requests, False),
            (duration, False),
            (cache_rate, True),
            (peak_context, False),
        ]
    )
    lead = next(tool for tool in tools if is_kraai(tool))

    def ranked(values: dict[str, float]) -> dict[str, float]:
        return {tool: values[tool] for tool in tools}

    listed = list(dict.fromkeys("Kraai" if is_kraai(tool) else TOOL_NAMES[tool] for tool in tools))
    names = {
        tool: KRAAI_VARIANTS[tool]
        if tool in KRAAI_VARIANTS
        else TOOL_NAMES[tool]
        if tool == "kraai"
        else f"{TOOL_NAMES[tool]} {data['versions'][tool]}"
        for tool in tools
    }
    return Figure(
        name="in-house-benchmark",
        title=f"{', '.join(listed[:-1])} and {listed[-1]} on {len(data['tasks'])} in-house benchmark tasks",
        panels=[
            reduction_panel(ranked(tokens), "fewer tokens", "tokens", tokens_label, lead),
            reduction_panel(ranked(cost), "lower estimated cost", "estimated cost", dollars, lead),
            reduction_panel(
                ranked(requests),
                "fewer requests per attempt",
                "requests per attempt",
                lambda value: f"{value:.1f}",
                lead,
            ),
            reduction_panel(
                ranked(duration),
                "less time per attempt",
                "time per attempt",
                lambda value: f"{value:.0f}s",
                lead,
            ),
            rate_panel(ranked(cache_rate), "cache hit rate", lead),
            reduction_panel(
                ranked(peak_context),
                "smaller peak context",
                "peak context",
                lambda value: f"{value / 1e3:.1f}k",
                lead,
            ),
        ],
        tool_names=names,
        columns=3,
    )


def terminal_bench() -> Figure:
    data = json.loads((DOCS / "terminal-bench-4.json").read_text(encoding="utf-8"))
    tasks = data["tasks"].values()
    kraai = runs(data, ["kraai"])["kraai"]
    trials = {"kraai": len(kraai), "codex": sum(task["codex"]["trials"] for task in tasks)}
    passed = {
        "kraai": sum(run["passed"] for run in kraai),
        "codex": sum(task["codex"]["passed"] for task in tasks),
    }

    def per_trial(metric: str) -> dict[str, float]:
        codex = sum(task["codex"][f"mean_{metric}"] * task["codex"]["trials"] for task in tasks)
        return {"kraai": mean([run[metric] for run in kraai]), "codex": codex / trials["codex"]}

    cost = per_trial("cost_usd")
    cost_per_pass = {tool: cost[tool] * trials[tool] / passed[tool] for tool in trials}
    pass_rate = {tool: passed[tool] / trials[tool] for tool in trials}
    pass_difference = pass_rate["kraai"] / pass_rate["codex"] - 1
    return Figure(
        name="terminal-bench-4",
        title=f"Kraai and Codex on {len(tasks)} Terminal-Bench 4.1 tasks",
        panels=[
            reduction_panel(cost, "lower cost per trial", "cost per trial", dollars),
            reduction_panel(cost_per_pass, "lower cost per passed trial", "cost per passed trial", dollars),
            Panel(
                f"{100 * abs(pass_difference):.0f}%",
                f"{'more' if pass_difference >= 0 else 'fewer'} trials passed",
                [Bar(tool, rate, f"{100 * rate:.0f}%") for tool, rate in pass_rate.items()],
            ),
            reduction_panel(per_trial("output_tokens"), "fewer output tokens", "output tokens", tokens_label),
            reduction_panel(
                per_trial("uncached_input_tokens"), "less uncached input", "uncached input", tokens_label
            ),
            reduction_panel(per_trial("cached_input_tokens"), "less cached input", "cached input", tokens_label),
        ],
        tool_names={"kraai": "Kraai", "codex": f"Codex {data['versions']['codex']}"},
        columns=3,
    )


def resources(active=False) -> Figure:
    name = "active-resources" if active else "resources"
    data = json.loads((DOCS / f"{name}.json").read_text(encoding="utf-8"))
    tools = list(TOOL_NAMES)

    def panel(metric: str, caption: str, label) -> Panel:
        def value(run):
            for field in metric.split("."):
                run = run[field]
            return run

        values = {tool: statistics.median(value(run) for run in data["runs"][tool]) for tool in tools}
        closest = min(value for tool, value in values.items() if tool != "kraai")
        headline = label(values["kraai"])
        if closest > 0:
            difference = values["kraai"] / closest - 1
            if abs(difference) >= 0.005:
                headline = f"{abs(difference):.0%}"
                caption = ("less " if difference < 0 else "more ") + caption
        return Panel(
            headline,
            caption,
            [Bar(tool, values[tool], label(values[tool])) for tool in tools],
        )

    def duration(value: float) -> str:
        return f"{value:.2f} ms" if value < 1000 else f"{value / 1000:.2f} s"

    def memory(value: float) -> str:
        return f"{value:.1f} MiB"

    if active:
        title = "Terminal performance with a local streaming fixture for "
        panels = [
            panel("first.first_ms", "time to first text", duration),
            panel("stream.last_ms", "time to display 32 KiB", duration),
            panel("typing.key_p95_ms", "p95 key latency mid-reply", duration),
            panel("tools.last_ms", "time for 3 file reads", duration),
            panel("after_history.first_ms", "time to text after 128 KiB", duration),
            panel("reopen_ms", "time to reopen the chat", duration),
            panel("parallel.cpu_ms", "CPU with 8 replies", duration),
            panel("parallel.peak_sampled_mib", "peak PSS with 8 replies", memory),
            panel("parallel.settled_mib", "PSS 2 s after replies", memory),
        ]
    else:
        title = "Terminal memory, CPU and typing latency for "
        panels = [
            panel("memory_mib", "memory with 1 UI", memory),
            panel("startup_cpu_s", "CPU at startup", lambda value: f"{value:.3f} s"),
            panel("idle_cpu_ms", f"CPU in {data['idle_seconds']} s idle", lambda value: f"{value:.2f} ms"),
            panel("total_memory_mib", f"memory with {data['terminals']} UIs", memory),
            panel("typing_cpu_s", f"CPU for {data['keys']} keys", lambda value: f"{value:.3f} s"),
            panel("key_p95_ms", "key latency at p95", lambda value: f"{value:.2f} ms"),
        ]
    return Figure(
        name=name,
        title=title + ", ".join(TOOL_NAMES.values()),
        columns=3,
        panels=panels,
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
