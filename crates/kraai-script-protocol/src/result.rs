use std::path::Path;

use kraai_execution_types::{
    OutputByteCounts, SandboxCapabilities, SandboxCapability, SandboxHint, ScriptExecutionStatus,
    ScriptRewrites,
};

const BINARY_OUTPUT_MESSAGE: &str = "Binary output was preserved by Kraai. Decode an existing output file if available. Rerun only if repeating the command's effects is safe, decoding its output with the appropriate encoding before returning text.";

pub const CHANNEL_DISPLAY_LIMIT: usize = 16 * 1024;
const BINARY_DISPLAY_LIMIT: u64 = 1024;

#[must_use]
pub fn channel_needs_output_file(bytes: &[u8], total: u64) -> bool {
    truncated(bytes, total) || std::str::from_utf8(bytes).is_err()
}

fn truncated(bytes: &[u8], total: u64) -> bool {
    stream_len(bytes, total) > u64::try_from(CHANNEL_DISPLAY_LIMIT).unwrap_or(u64::MAX)
}

fn stream_len(bytes: &[u8], total: u64) -> u64 {
    if total > 0 {
        total
    } else {
        u64::try_from(bytes.len()).unwrap_or(u64::MAX)
    }
}

fn shows_channel(bytes: &[u8], total: u64) -> bool {
    !bytes.is_empty() || truncated(bytes, total)
}

#[derive(Debug, Clone, Copy)]
pub struct ToolCallResultView<'a> {
    pub status: ScriptExecutionStatus,
    pub exit_code: Option<i32>,
    pub elapsed_millis: Option<u64>,
    pub stdout: &'a [u8],
    pub stderr: &'a [u8],
    pub output_bytes: OutputByteCounts,
    pub diagnostic: Option<&'a str>,
    pub stdout_file: Option<&'a Path>,
    pub stderr_file: Option<&'a Path>,
    pub sandbox_blocked: Option<&'a SandboxCapabilities>,
    pub sandbox_hint: Option<SandboxHint>,
    pub rewrites: &'a ScriptRewrites,
    pub notices: &'a [String],
}

pub fn render_tool_call_result(result: ToolCallResultView<'_>) -> String {
    let mut rendered = format!("<tool_call_result status=\"{}\"", result.status.as_str());
    if let Some(exit_code) = result.exit_code {
        rendered.push_str(&format!(" exit_code=\"{exit_code}\""));
    }
    if let Some(elapsed) = result.elapsed_millis {
        rendered.push_str(&format!(" elapsed_ms=\"{elapsed}\""));
    }
    rendered.push('>');

    let has_body = shows_channel(result.stdout, result.output_bytes.stdout)
        || shows_channel(result.stderr, result.output_bytes.stderr)
        || result.diagnostic.is_some_and(|value| !value.is_empty())
        || result.sandbox_blocked.is_some()
        || result.sandbox_hint.is_some()
        || !result.rewrites.is_empty()
        || !result.notices.is_empty();
    if has_body {
        rendered.push('\n');
        if !result.rewrites.is_empty() || !result.notices.is_empty() {
            push_notice(&mut rendered, result.rewrites, result.notices);
        }
        render_channel(
            &mut rendered,
            "stdout",
            result.stdout,
            result.output_bytes.stdout,
            result.stdout_file,
        );
        render_channel(
            &mut rendered,
            "stderr",
            result.stderr,
            result.output_bytes.stderr,
            result.stderr_file,
        );
        if let Some(diagnostic) = result.diagnostic.filter(|value| !value.is_empty()) {
            rendered.push_str("<diagnostic>");
            rendered.push_str(diagnostic);
            rendered.push_str("</diagnostic>\n");
        }
        if let Some(hint) = result.sandbox_hint {
            push_sandbox_hint(&mut rendered, hint);
        }
        if let Some(granted) = result.sandbox_blocked
            && matches!(
                result.sandbox_hint,
                None | Some(SandboxHint::ProtectedEntryUndone)
            )
        {
            push_sandbox_notice(&mut rendered, granted);
        }
    }
    rendered.push_str("</tool_call_result>");
    rendered
}

fn push_notice(rendered: &mut String, rewrites: &ScriptRewrites, notices: &[String]) {
    let mut notes = Vec::new();
    if rewrites.merged_calls > 1 {
        notes.push(format!(
            "Kraai combined your {} script calls into the call above.",
            rewrites.merged_calls
        ));
    }
    if rewrites.dropped_calls > 0 {
        let plural = if rewrites.dropped_calls == 1 { "" } else { "s" };
        notes.push(format!(
            "Kraai dropped {} invalid script call{plural} from your response.",
            rewrites.dropped_calls
        ));
    }
    if !notes.is_empty() {
        notes.push(String::from("Send exactly one call per response."));
    }
    if !rewrites.bash.is_empty() {
        notes.push(format!(
            "Kraai rewrote Bash syntax to Nushell before running: {}. This shell is Nushell.",
            rewrites.bash.join(", ")
        ));
    }
    notes.extend(notices.iter().cloned());
    rendered.push_str("<notice>Note: ");
    rendered.push_str(&notes.join(" "));
    rendered.push_str("</notice>\n");
}

fn render_channel(
    rendered: &mut String,
    name: &str,
    bytes: &[u8],
    total: u64,
    file: Option<&Path>,
) {
    if !shows_channel(bytes, total) {
        return;
    }
    let total = stream_len(bytes, total);
    let text = std::str::from_utf8(bytes).ok();
    let truncated = text.is_some() && truncated(bytes, total);
    rendered.push('<');
    rendered.push_str(name);
    if text.is_none() {
        rendered.push_str(" encoding=\"binary\"");
    }
    if text.is_none() || truncated {
        push_attribute(rendered, "byte_count", &total.to_string());
        if let Some(file) = file {
            push_attribute(rendered, "full_output", &file.display().to_string());
        }
    }
    if truncated {
        rendered.push_str(" truncated=\"true\"");
    }
    rendered.push('>');
    match text {
        Some(text) if truncated => push_excerpt(rendered, text, total),
        Some(text) => rendered.push_str(text),
        None if total <= BINARY_DISPLAY_LIMIT => push_escaped(rendered, bytes),
        None => rendered.push_str(BINARY_OUTPUT_MESSAGE),
    }
    rendered.push_str("</");
    rendered.push_str(name);
    rendered.push_str(">\n");
}

fn push_escaped(rendered: &mut String, bytes: &[u8]) {
    for chunk in bytes.utf8_chunks() {
        for character in chunk.valid().chars() {
            if character.is_ascii_control() && !matches!(character, '\n' | '\r' | '\t') {
                rendered.push_str(&format!("\\x{:02x}", u32::from(character)));
            } else if character == '\\' {
                rendered.push_str("\\\\");
            } else {
                rendered.push(character);
            }
        }
        for byte in chunk.invalid() {
            rendered.push_str(&format!("\\x{byte:02x}"));
        }
    }
}

fn push_sandbox_notice(rendered: &mut String, granted: &SandboxCapabilities) {
    let names = |capabilities: &mut dyn Iterator<Item = SandboxCapability>| {
        capabilities
            .map(SandboxCapability::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let missing = [
        SandboxCapability::HostWrite,
        SandboxCapability::Network,
        SandboxCapability::HostRead,
        SandboxCapability::WorkspaceWrite,
    ]
    .into_iter()
    .filter(|capability| !granted.contains(*capability));
    let not_granted = names(&mut missing.chain([SandboxCapability::NoSandbox]));
    rendered.push_str(&format!(
        "<sandbox>The sandbox likely blocked this script. It ran with: {}. If it needs more access, rerun it with only the capabilities it needs in its header, such as `# timeout=30sec permissions=<capability>`. Not granted: {not_granted}.</sandbox>\n",
        names(&mut granted.iter()),
    ));
}

fn push_sandbox_hint(rendered: &mut String, hint: SandboxHint) {
    let text = match hint {
        SandboxHint::ProtectedEntry => {
            "Sandboxed scripts can't change the workspace's `.kraai/` or `AGENTS.md`; edit them with `permissions=no-sandbox`."
        }
        SandboxHint::ProtectedEntryUndone => {
            "Kraai undid this script's changes to the workspace's `.kraai/` or `AGENTS.md`, which sandboxed scripts can't change; edit them with `permissions=no-sandbox`."
        }
        SandboxHint::HostSocket => {
            "Sandboxed scripts can't connect to Unix sockets created outside the sandbox, even with `network`; rerun with `permissions=no-sandbox`."
        }
    };
    rendered.push_str("<sandbox>");
    rendered.push_str(text);
    rendered.push_str("</sandbox>\n");
}

fn push_attribute(rendered: &mut String, name: &str, value: &str) {
    rendered.push(' ');
    rendered.push_str(name);
    rendered.push_str("=\"");
    for character in value.chars() {
        match character {
            '&' => rendered.push_str("&amp;"),
            '"' => rendered.push_str("&quot;"),
            '<' => rendered.push_str("&lt;"),
            _ => rendered.push(character),
        }
    }
    rendered.push('"');
}

fn push_excerpt(rendered: &mut String, text: &str, total: u64) {
    let half = CHANNEL_DISPLAY_LIMIT / 2;
    let mut head_end = text.floor_char_boundary(half);
    let mut tail_start = text
        .ceil_char_boundary(text.len().saturating_sub(half))
        .max(head_end);
    let head = text.get(..head_end).unwrap_or_default();
    if let Some(line_end) = head.rfind('\n').filter(|&end| end >= half / 2) {
        head_end = line_end;
    }
    let tail = text.get(tail_start..).unwrap_or_default();
    if let Some(line_start) = tail.find('\n').filter(|&start| start < half / 2) {
        tail_start += line_start + 1;
    }
    rendered.push_str(text.get(..head_end).unwrap_or_default());
    let shown = head_end + (text.len() - tail_start);
    rendered.push_str(&format!(
        "\n[{} bytes omitted]\n",
        total.saturating_sub(u64::try_from(shown).unwrap_or(u64::MAX))
    ));
    rendered.push_str(text.get(tail_start..).unwrap_or_default());
}

#[cfg(test)]
mod tests;
