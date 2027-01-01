use super::terminal_reply::{FilteredEvent, TerminalReply};
use ratatui::crossterm::event::Event as CrosstermEvent;
use ratatui::style::Color;

const TEXT: &str = "10;rgb:";
const BACKGROUND: &str = "11;rgb:";
const MUTED: &str = "4;8;rgb:";
const LONGEST_COLOR: usize = 14;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Colors {
    pub(super) text: Option<Color>,
    pub(super) background: Option<Color>,
    pub(super) muted: Option<Color>,
}

#[derive(Default)]
pub(super) struct TerminalPalette {
    pub(super) colors: Colors,
    reply: TerminalReply,
}

impl TerminalPalette {
    pub(super) fn request(&mut self) {
        #[cfg(unix)]
        self.request_with(&mut std::io::stdout().lock());
    }

    #[cfg(any(unix, test))]
    fn request_with(&mut self, output: &mut impl std::io::Write) {
        self.reply
            .request(b"\x1b]4;8;?\x07\x1b]10;?\x07\x1b]11;?\x07", 3, output);
    }

    pub(super) fn filter(&mut self, event: CrosstermEvent) -> FilteredEvent {
        self.reply.filter(
            event,
            ']',
            |response| {
                [TEXT, BACKGROUND, MUTED].iter().any(|prefix| {
                    prefix.starts_with(response)
                        || response.strip_prefix(prefix).is_some_and(|value| {
                            value.len() <= LONGEST_COLOR
                                && value.chars().all(|ch| ch.is_ascii_hexdigit() || ch == '/')
                        })
                })
            },
            |response| {
                for (prefix, slot) in [
                    (TEXT, &mut self.colors.text),
                    (BACKGROUND, &mut self.colors.background),
                    (MUTED, &mut self.colors.muted),
                ] {
                    if let Some(color) = response.strip_prefix(prefix).and_then(parse_color) {
                        *slot = Some(color);
                        return true;
                    }
                }
                false
            },
        )
    }
}

fn parse_color(value: &str) -> Option<Color> {
    let mut parts = value.split('/');
    let mut channel = || {
        let value = parts.next()?;
        if value.is_empty() || value.len() > 4 {
            return None;
        }
        let number = u32::from_str_radix(value, 16).ok()?;
        let maximum = (1u32 << (value.len() * 4)) - 1;
        Some(((number * 255 + maximum / 2) / maximum) as u8)
    };
    let color = Color::Rgb(channel()?, channel()?, channel()?);
    if parts.next().is_some() {
        return None;
    }
    Some(color)
}

#[cfg(test)]
mod tests;
