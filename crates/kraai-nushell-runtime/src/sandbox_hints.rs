#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;

use kraai_execution_types::SandboxHint;
use kraai_sandbox::{ExecutionOutput, OutputStream, Termination};

const WRITE_DENIALS: [&str; 4] = [
    "read-only file",
    "resource busy",
    "operation not permitted",
    "permission denied",
];
/// Lines a multi-line error may put between the failure and the path it names.
const NEARBY_LINES: usize = 2;
const MAX_LINE_BYTES: usize = 64 * 1024;
const LINE_CARRY_BYTES: usize = 4 * 1024;
/// Stands in for the bytes cut from the front of a long line, so a name right after the cut
/// isn't read as the start of a path.
const LINE_CUT: &str = "\u{FFFD}";
#[cfg(unix)]
const MAX_SOCKET_CANDIDATES: usize = 64;
#[cfg(unix)]
const AGENT_FAILURES: [&str; 2] = ["authentication agent", "connecting to agent"];

#[derive(Clone)]
pub(crate) struct HintContext {
    pub(crate) workspace_roots: Vec<PathBuf>,
    #[cfg(unix)]
    pub(crate) agent_socket: Option<PathBuf>,
}

pub(crate) struct HintScan {
    context: HintContext,
    stdout: Lines,
    stderr: Lines,
    lowercase: String,
    names_protected_entry: bool,
    #[cfg(unix)]
    socket_candidates: Vec<PathBuf>,
    #[cfg(unix)]
    agent_failure: bool,
}

#[derive(Default)]
struct Lines {
    partial: Vec<u8>,
    recent: [String; NEARBY_LINES],
    after_denial: usize,
}

impl HintScan {
    pub(crate) fn new(context: HintContext) -> Self {
        Self {
            context,
            stdout: Lines::default(),
            stderr: Lines::default(),
            lowercase: String::new(),
            names_protected_entry: false,
            #[cfg(unix)]
            socket_candidates: Vec::new(),
            #[cfg(unix)]
            agent_failure: false,
        }
    }

    pub(crate) fn push(&mut self, stream: OutputStream, bytes: &[u8]) {
        let mut partial = std::mem::take(&mut self.lines(stream).partial);
        let mut lines = bytes.split(|byte| *byte == b'\n');
        let tail = lines.next_back().unwrap_or_default();
        for line in lines {
            if partial.is_empty() {
                self.line(stream, line);
            } else {
                partial.extend_from_slice(line);
                self.line(stream, &partial);
                partial.clear();
            }
        }
        partial.extend_from_slice(tail);
        if partial.len() > MAX_LINE_BYTES {
            self.line(stream, &partial);
            partial.splice(..partial.len() - LINE_CARRY_BYTES, LINE_CUT.bytes());
        }
        self.lines(stream).partial = partial;
    }

    /// Hints cover rules a sandboxed script cannot lift with more capabilities, so only a
    /// failure or an undone change gets one.
    pub(crate) fn hint(mut self, output: &ExecutionOutput) -> Option<SandboxHint> {
        if output.protected_entries_undone {
            return Some(SandboxHint::ProtectedEntryUndone);
        }
        if !matches!(output.termination, Termination::Exited { code } if code != Some(0)) {
            return None;
        }
        for stream in [OutputStream::Stdout, OutputStream::Stderr] {
            let partial = std::mem::take(&mut self.lines(stream).partial);
            if !partial.is_empty() {
                self.line(stream, &partial);
            }
        }
        if self.names_protected_entry {
            return Some(SandboxHint::ProtectedEntry);
        }
        #[cfg(unix)]
        if self.names_host_socket() {
            return Some(SandboxHint::HostSocket);
        }
        None
    }

    fn lines(&mut self, stream: OutputStream) -> &mut Lines {
        match stream {
            OutputStream::Stdout => &mut self.stdout,
            OutputStream::Stderr => &mut self.stderr,
        }
    }

    fn line(&mut self, stream: OutputStream, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        let text = text.strip_suffix('\r').unwrap_or(&text);
        if text.is_ascii() {
            text.clone_into(&mut self.lowercase);
            self.lowercase.make_ascii_lowercase();
        } else {
            self.lowercase = text.to_lowercase();
        }
        let lower = &self.lowercase;
        if !self.names_protected_entry {
            let context = &self.context;
            let lines = match stream {
                OutputStream::Stdout => &mut self.stdout,
                OutputStream::Stderr => &mut self.stderr,
            };
            let denied = WRITE_DENIALS.iter().any(|denial| lower.contains(denial));
            let near_denial = denied || lines.after_denial > 0;
            let mut names = false;
            if denied {
                names = lines
                    .recent
                    .iter()
                    .any(|line| context.names_protected_entry(line));
                lines.after_denial = NEARBY_LINES;
            } else {
                lines.after_denial = lines.after_denial.saturating_sub(1);
            }
            self.names_protected_entry =
                names || (near_denial && context.names_protected_entry(text));
            lines.recent.rotate_right(1);
            text.clone_into(&mut lines.recent[0]);
        }
        #[cfg(unix)]
        {
            for path in absolute_paths(text) {
                if self.socket_candidates.len() == MAX_SOCKET_CANDIDATES {
                    break;
                }
                if !self.socket_candidates.iter().any(|known| known == path) {
                    self.socket_candidates.push(path.to_path_buf());
                }
            }
            self.agent_failure |= AGENT_FAILURES.iter().any(|failure| lower.contains(failure));
        }
    }

    #[cfg(unix)]
    fn names_host_socket(&self) -> bool {
        self.socket_candidates
            .iter()
            .any(|path| self.context.is_host_socket(path))
            || self.agent_failure
                && self
                    .context
                    .agent_socket
                    .as_deref()
                    .is_some_and(|socket| self.context.is_host_socket(socket))
    }
}

impl HintContext {
    fn names_protected_entry(&self, line: &str) -> bool {
        !is_script_excerpt(line)
            && kraai_sandbox::protected_entry_names().any(|name| {
                line.match_indices(name).any(|(start, _)| {
                    ends_name(&line[start + name.len()..]) && self.in_workspace(&line[..start])
                })
            })
    }

    /// Whether a path ending at the end of `before` sits directly in the workspace.
    fn in_workspace(&self, before: &str) -> bool {
        let rooted = self.workspace_roots.iter().any(|root| {
            before
                .strip_suffix(['/', '\\'])
                .is_some_and(|parent| parent.ends_with(root.to_string_lossy().as_ref()))
        });
        let token = before
            .char_indices()
            .rev()
            .find(|(_, character)| character.is_whitespace() || "'\"`([<=,;".contains(*character))
            .map_or(before, |(end, character)| {
                &before[end + character.len_utf8()..]
            });
        rooted || matches!(token, "" | "./" | ".\\")
    }

    #[cfg(unix)]
    fn is_host_socket(&self, path: &Path) -> bool {
        use std::os::unix::fs::FileTypeExt;

        !self
            .workspace_roots
            .iter()
            .any(|root| path.starts_with(root))
            && std::fs::metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
    }
}

/// Nushell diagnostics quote the failing source line, which names paths the script mentions
/// whether or not the failure involves them.
fn is_script_excerpt(line: &str) -> bool {
    line.strip_prefix("line ").is_some_and(|rest| {
        let rest = rest.trim_start_matches(|character: char| character.is_ascii_digit());
        rest.len() < line.len() - "line ".len()
            && (rest.starts_with(": ") || rest.starts_with(" of "))
    })
}

fn ends_name(after: &str) -> bool {
    let mut characters = after.chars();
    match characters.next() {
        None => true,
        Some('.') => !characters.next().is_some_and(char::is_alphanumeric),
        Some(character) => !(character.is_alphanumeric() || character == '_' || character == '-'),
    }
}

#[cfg(unix)]
fn absolute_paths(text: &str) -> impl Iterator<Item = &Path> {
    text.split(|character: char| character.is_whitespace() || "'\"`()[]<>=,;".contains(character))
        .filter_map(|token| {
            let token = token
                .strip_prefix("unix://")
                .or_else(|| token.strip_prefix("unix:"))
                .unwrap_or(token)
                .trim_end_matches([':', '.']);
            token.starts_with('/').then(|| Path::new(token))
        })
}

#[cfg(test)]
mod tests;
