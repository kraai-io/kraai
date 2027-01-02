import json
import shlex
import stat
from pathlib import Path

FIXTURE_NAME = "fixture.txt"
READ_TOOLS = {
    "kraai": ("kraai_nushell",),
    "codex": ("exec_command", "shell_command", "shell"),
    "claude": ("Read", "read"),
    "pi": ("read", "Read"),
    "opencode": ("read", "Read"),
}


def _objects(value):
    if isinstance(value, list):
        for item in value:
            if isinstance(item, dict):
                yield item


def declared_tools(request: dict) -> list[dict]:
    items = [item for item in _objects(request.get("input")) if item.get("type") == "additional_tools"]
    return [tool for source in (request, *items) for tool in _objects(source.get("tools"))]


def _check_path(path: Path) -> None:
    if path.name != FIXTURE_NAME or not path.is_relative_to(Path.cwd()) or path.resolve() != path:
        raise ValueError(f"Expected an absolute {FIXTURE_NAME} path inside the working directory")
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= 4096:
        raise ValueError(f"Expected a small, nonempty regular file named {FIXTURE_NAME}")


def _arguments(agent: str, tool: dict, path: Path) -> dict | None:
    kind = tool.get("type")
    if agent == "kraai":
        script = f"open --raw {json.dumps(str(path), ensure_ascii=False)}"
        if kind == "custom" and "input_schema" not in tool:
            return {"input": script}
        values = {"input": script}
    elif agent == "codex":
        command = shlex.join(["cat", str(path)])
        values = {"cmd": command, "command": command}
    else:
        values = {"file_path": str(path), "path": str(path), "filePath": str(path)}

    if kind not in (None, "function", "custom"):
        return None
    schema = tool.get("parameters" if kind == "function" else "input_schema")
    if not isinstance(schema, dict) or schema.get("type") != "object":
        return None
    properties = schema.get("properties")
    required = schema.get("required", [])
    if not isinstance(properties, dict) or not isinstance(required, list):
        return None
    defaults = {}
    for key in required:
        if key not in values and {"type": "null"} in properties.get(key, {}).get("anyOf", []):
            defaults[key] = None
    for key, value in values.items():
        if any(field != key and field not in defaults for field in required):
            continue
        match properties.get(key):
            case {"type": "string"}:
                return {key: value, **defaults}
            case {"type": "array", "items": {"type": "string"}} if key == "command":
                return {key: ["cat", str(path)]}
    return None


def read_tool(agent: str, request: dict, path: Path) -> tuple[str, dict]:
    _check_path(path)
    for name in READ_TOOLS.get(agent, ()):
        for tool in declared_tools(request):
            if tool.get("name") == name:
                arguments = _arguments(agent, tool, path)
                if arguments:
                    return name, arguments
    raise ValueError(f"No supported read tool for {agent}")


def _contains(content, marker: str, kind: str) -> bool:
    if isinstance(content, str):
        return marker in content
    return any(
        part.get("type") == kind and isinstance(part.get("text"), str) and marker in part["text"]
        for part in _objects(content)
    )


def has_tool_result(request: dict, marker: str) -> bool:
    if not marker:
        return False
    for item in _objects(request.get("input")):
        if item.get("type") in ("function_call_output", "custom_tool_call_output"):
            if _contains(item.get("output"), marker, "input_text"):
                return True
    for message in _objects(request.get("messages")):
        if message.get("role") != "user":
            continue
        for block in _objects(message.get("content")):
            if block.get("type") == "tool_result" and not block.get("is_error"):
                if _contains(block.get("content"), marker, "text"):
                    return True
    return False
