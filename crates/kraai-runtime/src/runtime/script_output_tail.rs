use std::collections::VecDeque;

use kraai_execution_types::ScriptOutputStream;

use crate::ScriptOutputLine;

const LINES: usize = 8;
const LINE_BYTES: usize = 512;

#[derive(Default)]
pub(crate) struct OutputTail {
    lines: VecDeque<ScriptOutputLine>,
    stdout: OpenLine,
    stderr: OpenLine,
}

#[derive(Default)]
struct OpenLine {
    bytes: Vec<u8>,
    cut: bool,
    carriage_return: bool,
}

impl OpenLine {
    fn clear(&mut self) {
        self.bytes.clear();
        self.cut = false;
        self.carriage_return = false;
    }

    fn push(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if self.carriage_return {
            self.clear();
        }
        let room = LINE_BYTES - self.bytes.len();
        self.bytes
            .extend_from_slice(bytes.get(..room).unwrap_or(bytes));
        self.cut |= bytes.len() > room;
    }

    fn trim<'a>(&self, text: &'a str) -> &'a str {
        let text = if self.cut {
            text.trim_end_matches('\u{FFFD}')
        } else {
            text
        };
        text.trim_end()
    }

    fn text(&self) -> String {
        let end = kraai_sandbox::complete_utf8_prefix(&self.bytes);
        let bytes = self.bytes.get(..end).unwrap_or_default();
        self.trim(&String::from_utf8_lossy(bytes)).to_owned()
    }

    fn finish(&mut self, stream: ScriptOutputStream, lines: &mut VecDeque<ScriptOutputLine>) {
        let decoded = String::from_utf8_lossy(&self.bytes);
        let trimmed = self.trim(&decoded);
        if !trimmed.is_empty() {
            let mut text = if lines.len() == LINES {
                lines.pop_front().map(|line| line.text).unwrap_or_default()
            } else {
                String::new()
            };
            text.clear();
            text.push_str(trimmed);
            lines.push_back(ScriptOutputLine { stream, text });
        }
        self.clear();
    }
}

impl OutputTail {
    pub(crate) fn push(&mut self, stream: ScriptOutputStream, bytes: &[u8]) {
        let open = match stream {
            ScriptOutputStream::Stdout => &mut self.stdout,
            ScriptOutputStream::Stderr => &mut self.stderr,
        };
        for chunk in bytes.split_inclusive(|byte| matches!(byte, b'\r' | b'\n')) {
            match chunk.split_last() {
                Some((b'\n', text)) => {
                    open.push(text);
                    open.finish(stream, &mut self.lines);
                }
                Some((b'\r', text)) => {
                    open.push(text);
                    open.carriage_return = true;
                }
                _ => open.push(chunk),
            }
        }
    }

    pub(crate) fn lines(&self) -> Vec<ScriptOutputLine> {
        let open = [
            (ScriptOutputStream::Stdout, &self.stdout),
            (ScriptOutputStream::Stderr, &self.stderr),
        ]
        .into_iter()
        .filter_map(|(stream, open)| {
            let text = open.text();
            (!text.is_empty()).then_some(ScriptOutputLine { stream, text })
        });
        let mut lines: Vec<_> = self.lines.iter().cloned().chain(open).collect();
        let excess = lines.len().saturating_sub(LINES);
        lines.drain(..excess);
        lines
    }
}

#[cfg(test)]
mod tests;
