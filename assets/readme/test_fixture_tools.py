import json
import shlex
import unittest
from contextlib import chdir
from pathlib import Path
from tempfile import TemporaryDirectory

from fixture_tools import FIXTURE_NAME, has_tool_result, read_tool


def schema(key: str, kind: str = "string") -> dict:
    field = {"type": kind}
    if kind == "array":
        field["items"] = {"type": "string"}
    return {"type": "object", "properties": {key: field}, "required": [key]}


class ReadToolTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(TemporaryDirectory(dir=Path.cwd())))
        self.path = self.root / FIXTURE_NAME
        self.path.write_text("sample marker\n")

    def test_native_read(self):
        for agent, name, key in (
            ("claude", "Read", "file_path"),
            ("pi", "read", "path"),
            ("opencode", "read", "filePath"),
        ):
            for tool in (
                {"name": name, "input_schema": schema(key)},
                {"name": name, "type": "function", "parameters": schema(key)},
            ):
                with self.subTest(agent=agent, tool=tool):
                    tools = [{"name": "Edit", "input_schema": schema(key)}, tool]
                    self.assertEqual(read_tool(agent, {"tools": tools}, self.path), (name, {key: str(self.path)}))

    def test_tools_declared_in_the_input(self):
        tool = {"name": "read", "type": "function", "parameters": schema("path")}
        request = {"input": [{"type": "additional_tools", "role": "developer", "tools": [tool]}]}
        self.assertEqual(read_tool("pi", request, self.path), ("read", {"path": str(self.path)}))

    def test_required_nullable_options(self):
        params = schema("path")
        params["required"].append("offset")
        params["properties"]["offset"] = {"anyOf": [{"type": "number"}, {"type": "null"}]}
        tool = {"name": "read", "type": "function", "parameters": params}
        self.assertEqual(read_tool("pi", {"tools": [tool]}, self.path), ("read", {"path": str(self.path), "offset": None}))

    def test_kraai_custom_and_anthropic(self):
        name = "kraai_nushell"
        path = self.root / 'space $var; "quotes" & (test)' / FIXTURE_NAME
        path.parent.mkdir()
        self.path.rename(path)
        for tool in ({"type": "custom", "name": name}, {"name": name, "input_schema": schema("input")}):
            selected, args = read_tool("kraai", {"tools": [tool]}, path)
            self.assertEqual(selected, name)
            self.assertTrue(args["input"].startswith("open --raw "))
            self.assertEqual(json.loads(args["input"].removeprefix("open --raw ")), str(path))

    def test_codex_shell_variants(self):
        path = self.root / "space ' $var; (test)" / FIXTURE_NAME
        path.parent.mkdir()
        self.path.rename(path)
        for name, key, kind in (
            ("exec_command", "cmd", "string"),
            ("shell_command", "command", "string"),
            ("shell", "command", "array"),
        ):
            tool = {"type": "function", "name": name, "parameters": schema(key, kind)}
            selected, arguments = read_tool("codex", {"tools": [tool]}, path)
            self.assertEqual(selected, name)
            self.assertEqual(list(arguments), [key])
            command = arguments[key]
            self.assertEqual(shlex.split(command) if kind == "string" else command, ["cat", str(path)])

    def test_unsupported_tools(self):
        for agent, tool in (
            ("unknown", {"name": "Read", "input_schema": schema("path")}),
            ("pi", {"name": "mcp__read", "input_schema": schema("path")}),
            ("claude", {"name": "Read", "input_schema": schema("path", "number")}),
            ("kraai", {"type": "custom", "name": "other"}),
            ("codex", {"name": "exec_command", "type": "function", "parameters": schema("script")}),
            ("opencode", {"name": "read", "input_schema": schema("path") | {"required": ["path", "other"]}}),
        ):
            with self.subTest(tool=tool), self.assertRaises(ValueError):
                read_tool(agent, {"tools": [tool]}, self.path)

    def test_only_small_fixture_inside_workspace(self):
        request = {"tools": [{"name": "Read", "input_schema": schema("file_path")}]}
        workspace = self.root / "workspace"
        workspace.mkdir()
        with chdir(workspace):
            other = workspace / "other.txt"
            other.write_text("other")
            link = workspace / FIXTURE_NAME
            link.symlink_to(other)
            for path in (Path(FIXTURE_NAME), self.path, other, link, workspace / ".." / FIXTURE_NAME):
                with self.subTest(path=path), self.assertRaises(ValueError):
                    read_tool("claude", request, path)
            link.unlink()
            link.write_text("x" * 4097)
            with self.assertRaises(ValueError):
                read_tool("claude", request, link)


class ToolResultTest(unittest.TestCase):
    def test_responses_outputs(self):
        for kind, output in (
            ("function_call_output", "Output:\nmarker\n"),
            ("function_call_output", [{"type": "input_text", "text": "marker"}]),
            ("custom_tool_call_output", "<tool_call_result>\n<stdout>marker</stdout>\n</tool_call_result>"),
        ):
            item = {"type": kind, "call_id": "call_1", "output": output}
            self.assertTrue(has_tool_result({"input": [item]}, "marker"))

    def test_anthropic_results(self):
        for content in ("1\tmarker\n", [{"type": "text", "text": "marker"}]):
            result = {"type": "tool_result", "tool_use_id": "call_1", "content": content}
            request = {"messages": [{"role": "user", "content": [result]}]}
            self.assertTrue(has_tool_result(request, "marker"))
            self.assertFalse(has_tool_result(request, ""))
            result["is_error"] = True
            self.assertFalse(has_tool_result(request, "marker"))

    def test_marker_outside_result_text_does_not_count(self):
        fake = {"type": "tool_result", "content": "marker"}
        request = {
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "marker"}]},
                {"type": "function_call", "arguments": "marker"},
                {"type": "function_call_output", "call_id": "marker", "output": "different"},
                {"type": "custom_tool_call_output", "output": [{"type": "input_image", "text": "marker"}]},
            ],
            "messages": [
                {"role": "assistant", "content": [fake]},
                {"role": "user", "content": json.dumps(fake)},
                {"role": "user", "content": [{"type": "text", "text": "marker"}, fake | {"content": "different"}]},
            ],
        }
        self.assertFalse(has_tool_result(request, "marker"))


if __name__ == "__main__":
    unittest.main()
