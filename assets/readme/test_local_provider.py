import json
import threading
import unittest
from contextlib import closing
from http.client import HTTPConnection
from pathlib import Path
from tempfile import TemporaryDirectory

from local_provider import Provider


class ProviderTest(unittest.TestCase):
    def setUp(self):
        workspace = self.enterContext(TemporaryDirectory())
        self.provider = self.enterContext(Provider("pi", Path(workspace)))

    def route(self, messages):
        return self.provider.route({"model": "fixture", "input": messages, "tools": [{"name": "read"}]}, 1)

    def test_structured_title_stream_is_separate_from_the_measured_turn(self):
        turn = self.provider.plan()
        request = {
            "input": turn.prompt, "model": "fixture", "stream": True, "tools": [],
            "text": {"format": {"type": "json_schema", "schema": {"required": ["title"]}}},
        }
        thread = threading.Thread(target=self.provider.handle_request, daemon=True)
        thread.start()
        with closing(HTTPConnection(*self.provider.server_address, timeout=5)) as client:
            client.request("POST", "/v1/responses", json.dumps(request))
            response = client.getresponse()
            self.assertEqual(response.getheader("Content-Type"), "text/event-stream")
            events = [json.loads(line[6:]) for line in response if line.startswith(b"data: ")]
        thread.join(timeout=5)
        self.provider.check()
        self.assertEqual(events[-1]["type"], "response.completed")
        text = "".join(event["delta"] for event in events if event["type"] == "response.output_text.delta")
        self.assertEqual(json.loads(text), {"title": "Fixture"})
        self.assertEqual(turn.arrivals, [])
        self.assertFalse(turn.done.is_set())
        self.assertIs(self.route(turn.prompt)[0], turn)
        with self.assertRaisesRegex(ValueError, "Repeated title"):
            self.provider.route(request, 2)
        with self.assertRaisesRegex(ValueError, "Unexpected auxiliary"):
            self.provider.route({**request, "text": {}}, 3)

    def test_tools_declared_in_the_input_are_not_an_auxiliary_request(self):
        turn = self.provider.plan()
        tools = {"type": "additional_tools", "role": "developer", "tools": [{"name": "read"}]}
        request = {"model": "fixture", "input": [tools, {"role": "user", "content": turn.prompt}]}
        self.assertIs(self.provider.route(request, 1)[0], turn)

    def test_distinct_prompts_may_arrive_in_any_order_but_only_once(self):
        first, second = self.provider.plan(), self.provider.plan()
        self.assertIs(self.route(second.prompt)[0], second)
        self.assertIs(self.route(first.prompt)[0], first)
        with self.assertRaisesRegex(ValueError, "extra request"):
            self.route(first.prompt)

    def test_history_requires_exact_ordered_replies_and_nothing_else(self):
        one = self.provider.plan(repeats=2)
        two = self.provider.plan(history=[one])
        turn = self.provider.plan(history=[one, two])
        a = "".join(one.chunks())
        b = "".join(two.chunks())
        for replies in [(one.last, b), (a.replace("return", ""), b), (a + a, b), (b, a), (a, b)]:
            items = [
                {"role": "user", "content": [{"type": "input_text", "text": one.prompt}]},
                {"role": "assistant", "content": replies[0]},
                {"role": "user", "content": two.prompt},
                {"role": "assistant", "content": [{"type": "output_text", "text": replies[1]}]},
                {"role": "user", "content": turn.prompt},
            ]
            if replies == (a, b):
                accepted, tool = self.route(items)
                self.assertIs(accepted, turn)
                self.assertIsNone(tool)
            else:
                with self.assertRaisesRegex(ValueError, "Wrong conversation"):
                    self.route(items)

    def test_fresh_session_rejects_prior_messages(self):
        first = self.provider.plan()
        self.route(first.prompt)
        second = self.provider.plan()
        self.assertIsNotNone(second.prepared)
        with self.assertRaisesRegex(ValueError, "Wrong conversation"):
            self.route([
                {"role": "user", "content": first.prompt},
                {"role": "assistant", "content": "".join(first.chunks())},
                {"role": "user", "content": second.prompt},
            ])
