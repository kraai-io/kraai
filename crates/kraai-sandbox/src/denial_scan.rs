use std::io;
use std::sync::LazyLock;

use aho_corasick::Anchored;
use aho_corasick::automaton::{Automaton, StateID};
use aho_corasick::dfa::DFA;

const SANDBOX_DENIED_KEYWORDS: [&[u8]; 5] = [
    b"read-only file",
    b"operation not permitted",
    b"access is denied",
    b"network unreachable",
    b"network is unreachable",
];

static DENIALS: LazyLock<Result<DFA, aho_corasick::BuildError>> = LazyLock::new(|| {
    DFA::builder()
        .ascii_case_insensitive(true)
        .build(SANDBOX_DENIED_KEYWORDS)
});

const DEFERRED_BYTES: usize = 1024;

#[derive(Default)]
pub(crate) struct DenialScan {
    pending: Vec<u8>,
    state: Option<StateID>,
}

impl DenialScan {
    pub(crate) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.state.is_none() && self.pending.len() + bytes.len() <= DEFERRED_BYTES {
            self.pending.extend_from_slice(bytes);
            return Ok(());
        }
        let dfa = DENIALS.as_ref().map_err(io::Error::other)?;
        let mut state = match self.state {
            Some(state) if dfa.is_match(state) => return Ok(()),
            Some(state) => state,
            None => dfa.start_state(Anchored::No).map_err(io::Error::other)?,
        };
        for byte in self.pending.drain(..).chain(bytes.iter().copied()) {
            state = dfa.next_state(Anchored::No, state, byte);
            if dfa.is_match(state) {
                break;
            }
        }
        self.state = Some(state);
        Ok(())
    }

    pub(crate) fn found(&self) -> bool {
        if let Some(state) = self.state {
            return DENIALS.as_ref().is_ok_and(|dfa| dfa.is_match(state));
        }
        SANDBOX_DENIED_KEYWORDS.iter().any(|word| {
            self.pending
                .windows(word.len())
                .any(|candidate| candidate.eq_ignore_ascii_case(word))
        })
    }
}

#[cfg(test)]
mod tests;
