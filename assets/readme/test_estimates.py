import math
import unittest

from estimates import equal_task_rate, equal_tasks, pooled, ratio, repeated


class EstimateTest(unittest.TestCase):
    def test_repeated_matches_a_textbook_interval_on_logs(self):
        runs = repeated([math.exp(1), math.exp(2), math.exp(3)])

        self.assertAlmostEqual(math.log(runs.value), 2)
        self.assertAlmostEqual(math.log(runs.high) - 2, 4.303 / math.sqrt(3))
        self.assertAlmostEqual(2 - math.log(runs.low), 4.303 / math.sqrt(3))

    def test_scaling_one_task_moves_the_average_but_not_its_relative_margin(self):
        short, long = [1, 2, 3], [4, 5, 6]
        before = equal_tasks([short, long])
        after = equal_tasks([short, [100 * run for run in long]])

        self.assertAlmostEqual(after.value, 10 * before.value)
        self.assertAlmostEqual(after.spread, before.spread)

    def test_differences_between_tasks_do_not_widen_the_margin(self):
        for average in (equal_tasks, equal_task_rate):
            with self.subTest(average.__name__):
                self.assertEqual(average([[1, 1], [9, 9]]).margin, 0)

    def test_pooled_divides_totals(self):
        runs = pooled([[(2, 1), (4, 0)], [(6, 1), (8, 1)]])

        self.assertAlmostEqual(runs.value, 20 / 3)

    def test_pooled_has_no_margin_when_amount_follows_count(self):
        self.assertEqual(pooled([[(2, 1), (4, 2)], [(6, 3), (8, 4)]]).margin, 0)

    def test_ratio_uses_welch_degrees_of_freedom(self):
        runs = repeated([1, 2, 4])
        same = ratio(runs, runs)

        self.assertEqual(same.value, 1)
        self.assertAlmostEqual(same.freedom, 4)
        self.assertAlmostEqual(same.variance, 2 * runs.variance)


if __name__ == "__main__":
    unittest.main()
