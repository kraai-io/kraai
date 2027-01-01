"""Averages with 95% margins of error for repeated runs.

Margins cover repeating the same tasks, not picking different tasks. They are
worked out on logarithms, so the ratio of two averages has a margin too.
"""

import math
import statistics
from dataclasses import dataclass

T_95 = (
    12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228,
    2.201, 2.179, 2.160, 2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086,
    2.080, 2.074, 2.069, 2.064, 2.060, 2.056, 2.052, 2.048, 2.045, 2.042,
)  # fmt: skip


def t_95(freedom: float) -> float:
    if freedom > len(T_95):
        return 1.96 + 2.5 / freedom
    return T_95[max(int(freedom), 1) - 1]


@dataclass(frozen=True)
class Estimate:
    value: float
    variance: float
    freedom: float

    @property
    def spread(self) -> float:
        return math.exp(t_95(self.freedom) * math.sqrt(self.variance))

    @property
    def low(self) -> float:
        return self.value / self.spread

    @property
    def high(self) -> float:
        return self.value * self.spread

    @property
    def margin(self) -> float:
        return (self.high - self.low) / 2


def combine(value: float, parts: list[tuple[float, float]]) -> Estimate:
    """Adds up independent (variance, degrees of freedom) pairs, by Welch-Satterthwaite."""
    variance = sum(part for part, _ in parts)
    if variance == 0:
        return Estimate(value, 0, math.inf)
    return Estimate(value, variance, variance**2 / sum(part**2 / freedom for part, freedom in parts))


def repeated(values: list[float]) -> Estimate:
    """The geometric mean of repeated runs."""
    logs = [math.log(value) for value in values]
    return combine(math.exp(statistics.fmean(logs)), [(statistics.variance(logs) / len(logs), len(logs) - 1)])


def equal_tasks(tasks: list[list[float]]) -> Estimate:
    """The geometric mean of each task's average, so every task has equal weight."""
    means = [statistics.fmean(runs) for runs in tasks]
    return combine(
        statistics.geometric_mean(means),
        [
            (statistics.variance(runs) / len(runs) / (mean * len(tasks)) ** 2, len(runs) - 1)
            for runs, mean in zip(tasks, means, strict=True)
        ],
    )


def equal_task_rate(tasks: list[list[float]]) -> Estimate:
    """The plain mean of each task's average rate."""
    rate = statistics.fmean(statistics.fmean(runs) for runs in tasks)
    return combine(
        rate,
        [(statistics.variance(runs) / len(runs) / (rate * len(tasks)) ** 2, len(runs) - 1) for runs in tasks],
    )


def pooled(tasks: list[list[tuple[float, float]]]) -> Estimate:
    """Total amount over total count, from each run's (amount, count)."""
    runs = [run for task in tasks for run in task]
    amount = statistics.fmean(run[0] for run in runs)
    count = statistics.fmean(run[1] for run in runs)
    parts = []
    for task in tasks:
        errors = [run[0] / amount - run[1] / count for run in task]
        weight = len(task) / len(runs)
        parts.append((statistics.variance(errors) / len(task) * weight**2, len(task) - 1))
    return combine(amount / count, parts)


def ratio(left: Estimate, right: Estimate) -> Estimate:
    return combine(left.value / right.value, [(left.variance, left.freedom), (right.variance, right.freedom)])
