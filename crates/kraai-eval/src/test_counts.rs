use std::ops::Add;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestCounts {
    pub passed: u64,
    pub failed: u64,
}

impl TestCounts {
    pub fn from_libtest_output(output: &[u8]) -> Option<Self> {
        let mut counts = None;
        for line in String::from_utf8_lossy(output).lines() {
            let Some(summary) = line.trim().strip_prefix("test result: ") else {
                continue;
            };
            let mut found = Self::default();
            for part in summary.split(['.', ';']) {
                let mut words = part.split_whitespace();
                match (words.next().map(str::parse::<u64>), words.next()) {
                    (Some(Ok(count)), Some("passed")) => found.passed += count,
                    (Some(Ok(count)), Some("failed")) => found.failed += count,
                    _ => {}
                }
            }
            counts = Some(counts.unwrap_or_default() + found);
        }
        counts
    }

    pub fn score(self) -> f64 {
        let total = self.passed + self.failed;
        if total == 0 {
            0.0
        } else {
            self.passed as f64 / total as f64
        }
    }
}

impl Add for TestCounts {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            passed: self.passed + other.passed,
            failed: self.failed + other.failed,
        }
    }
}

#[cfg(test)]
mod tests;
