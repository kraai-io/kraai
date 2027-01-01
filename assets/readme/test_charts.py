import unittest

from charts import COUNT, Metric, fixed
from estimates import repeated


def metric(higher_is_better=False, **runs):
    estimates = {tool: repeated(values) for tool, values in runs.items()}
    return Metric("tokens", "Tokens", COUNT, fixed(), estimates, higher_is_better)


class MetricTest(unittest.TestCase):
    def test_kraai_comes_first_when_tied_with_a_lower_average(self):
        tokens = metric(pi=[98, 99, 100], kraai=[90, 100, 112], codex=[200, 201, 202])

        self.assertEqual(tokens.order, ["kraai", "pi", "codex"])
        self.assertEqual((tokens.headline, tokens.headline_margin), ("Tied", ""))
        self.assertEqual(tokens.caption, "with Pi on tokens")

    def test_a_tool_that_beats_kraai_stays_above_it(self):
        tokens = metric(pi=[49, 50, 51], codex=[90, 99, 108], kraai=[99, 100, 101])

        self.assertEqual(tokens.order, ["pi", "kraai", "codex"])
        self.assertEqual((tokens.headline, tokens.caption), ("100%", "more tokens than Pi"))

    def test_higher_is_better_reverses_the_order(self):
        tokens = metric(True, pi=[49, 50, 51], codex=[199, 200, 201], kraai=[99, 100, 101])

        self.assertEqual(tokens.order, ["codex", "kraai", "pi"])
        self.assertEqual((tokens.headline, tokens.caption), ("50%", "fewer tokens than Codex"))


if __name__ == "__main__":
    unittest.main()
