import json
import unittest

from fixture_wire import frames


RESPONSES = {"model": "test-model", "input": []}
MESSAGES = {"model": "test-model", "messages": []}
CHUNKS = ["one\n", "", 'two "é"']


class FixtureWireTest(unittest.TestCase):
    def decode(self, frame):
        event, data, blank, tail = frame.decode().split("\n")
        self.assertEqual(blank + tail, "")
        payload = json.loads(data.removeprefix("data: "))
        self.assertEqual(event, "event: " + payload["type"])
        return payload

    def stream(self, request, chunks, tool=None):
        groups = frames(request, "42", chunks, tool)
        self.assertEqual(groups, frames(request, "42", chunks, tool))
        return [[self.decode(frame) for frame in group] for group in groups]

    def test_responses_text(self):
        start, deltas, end = self.stream(RESPONSES, CHUNKS)
        events = start + deltas + end
        self.assertEqual([e["sequence_number"] for e in events], list(range(len(events))))
        self.assertEqual([e["type"] for e in events], [
            "response.created", "response.in_progress",
            "response.output_item.added", "response.content_part.added",
            *(["response.output_text.delta"] * len(CHUNKS)),
            "response.output_text.done", "response.content_part.done",
            "response.output_item.done", "response.completed",
        ])
        self.assertEqual([e["delta"] for e in deltas], CHUNKS)
        item = end[-2]["item"]
        self.assertEqual(item["id"], start[2]["item"]["id"])
        self.assertTrue(all(e["item_id"] == item["id"] for e in deltas))
        self.assertEqual(item["content"][0]["text"], "".join(CHUNKS))
        response = end[-1]["response"]
        self.assertEqual(response["id"], start[0]["response"]["id"])
        self.assertEqual(response["model"], RESPONSES["model"])
        self.assertEqual(response["output"], [item])
        self.assertGreater(response["usage"]["total_tokens"], 0)

    def test_responses_function_call(self):
        args = {"paths": ["a", "b"]}
        start, deltas, end = self.stream(RESPONSES, [], ("read", args))
        self.assertEqual(deltas, [])
        added = start[-1]["item"]
        self.assertEqual(added["type"], "function_call")
        self.assertEqual(added["name"], "read")
        self.assertEqual(added["arguments"], "")
        self.assertEqual(end[0]["type"], "response.function_call_arguments.delta")
        self.assertEqual(json.loads(end[0]["delta"]), args)
        item = end[-2]["item"]
        self.assertEqual(item["call_id"], added["call_id"])
        self.assertEqual(json.loads(item["arguments"]), args)
        self.assertEqual(end[-1]["response"]["output"], [item])

    def test_responses_custom_tool_uses_raw_input(self):
        name = "kraai_nushell"
        tools = [{"type": "custom", "name": name}]
        for request in (
            {**RESPONSES, "tools": tools},
            {**RESPONSES, "input": [{"type": "additional_tools", "tools": tools}]},
        ):
            with self.subTest(request=request):
                _, deltas, end = self.stream(request, [], (name, {"input": "ls"}))
                self.assertEqual(deltas, [])
                self.assertEqual(end[0]["type"], "response.custom_tool_call_input.delta")
                self.assertEqual(end[-2]["item"]["type"], "custom_tool_call")
                self.assertEqual(end[-2]["item"]["input"], "ls")

    def test_messages_text(self):
        start, deltas, end = self.stream(MESSAGES, CHUNKS)
        self.assertEqual([e["type"] for e in start], ["message_start", "content_block_start"])
        self.assertEqual(start[0]["message"]["model"], MESSAGES["model"])
        self.assertEqual(start[1]["content_block"], {"type": "text", "text": ""})
        self.assertEqual([e["delta"] for e in deltas], [
            {"type": "text_delta", "text": chunk} for chunk in CHUNKS
        ])
        self.assertEqual([e["type"] for e in end], [
            "content_block_stop", "message_delta", "message_stop",
        ])
        self.assertEqual(end[1]["delta"]["stop_reason"], "end_turn")
        self.assertGreater(end[1]["usage"]["output_tokens"], 0)
        self.assertEqual(end[2]["message"]["content"][0]["text"], "".join(CHUNKS))

    def test_messages_tool_use(self):
        args = {"path": "notes.txt"}
        start, deltas, end = self.stream(MESSAGES, [], ("Read", args))
        self.assertEqual(deltas, [])
        block = start[-1]["content_block"]
        self.assertEqual(block["type"], "tool_use")
        self.assertEqual(block["name"], "Read")
        self.assertEqual(block["input"], {})
        self.assertEqual(end[0]["delta"]["type"], "input_json_delta")
        self.assertEqual(json.loads(end[0]["delta"]["partial_json"]), args)
        self.assertEqual(end[-2]["delta"]["stop_reason"], "tool_use")
        self.assertEqual(end[-1]["message"]["content"], [{**block, "input": args}])


if __name__ == "__main__":
    unittest.main()
