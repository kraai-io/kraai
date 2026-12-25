mod chat_history;
mod terminal_text;
mod text_input;

pub use chat_history::ChatHistory;
pub(crate) use chat_history::wrap_words;
pub(crate) use chat_history::{RenderedLines, StreamedText, TextPlace};
pub(crate) use chat_history::{
    RunningCard, ScriptCard, ScriptMark, ScriptSection, ScriptView, running_dot,
};
pub(crate) use terminal_text::display_width;
pub(crate) use terminal_text::fitting_prefix;
pub(crate) use terminal_text::normalize_terminal_text;
use terminal_text::normalized_byte_len;
pub(crate) use text_input::{TextInput, WrappedLines};
