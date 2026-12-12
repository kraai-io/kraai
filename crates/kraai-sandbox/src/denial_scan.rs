const SANDBOX_DENIED_KEYWORDS: [&[u8]; 5] = [
    b"read-only file",
    b"operation not permitted",
    b"access is denied",
    b"network unreachable",
    b"network is unreachable",
];
const CARRY: usize = 22;

#[derive(Default)]
pub(crate) struct DenialScan {
    window: Vec<u8>,
    found: bool,
}

impl DenialScan {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        if self.found {
            return;
        }
        self.window.extend(bytes.iter().map(u8::to_ascii_lowercase));
        self.found = SANDBOX_DENIED_KEYWORDS.iter().any(|keyword| {
            self.window
                .windows(keyword.len())
                .any(|candidate| candidate == *keyword)
        });
        let consumed = self.window.len().saturating_sub(CARRY);
        self.window.drain(..consumed);
    }

    pub(crate) fn found(&self) -> bool {
        self.found
    }
}

pub(crate) fn is_likely_sandbox_denied(
    exit_code: Option<i32>,
    stdout: &DenialScan,
    stderr: &DenialScan,
) -> bool {
    exit_code != Some(0) && (stdout.found() || stderr.found())
}

#[cfg(test)]
mod tests;
