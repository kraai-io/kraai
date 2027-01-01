use super::terminal_reply::{FilteredEvent, TerminalReply};
use ratatui::crossterm::event::Event as CrosstermEvent;
use ratatui::layout::Size;

const REPLY: &str = "Gi=31;";

#[derive(Default)]
pub(super) struct ImageSupport {
    pub(super) accepted: bool,
    pub(super) cell: Option<Size>,
    reply: TerminalReply,
}

impl ImageSupport {
    pub(super) fn request(&mut self) {
        #[cfg(unix)]
        if !titles_windows(std::env::var("TERM").ok().as_deref()) {
            self.reply.request(
                b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\",
                1,
                &mut std::io::stdout().lock(),
            );
        }
    }

    pub(super) fn filter(&mut self, event: CrosstermEvent) -> FilteredEvent {
        self.reply.filter(
            event,
            '_',
            |response| REPLY.starts_with(response) || response.starts_with(REPLY),
            |response| {
                let Some(answer) = response.strip_prefix(REPLY) else {
                    return false;
                };
                self.accepted = answer == "OK";
                true
            },
        )
    }

    pub(super) fn measure(&mut self) {
        if !self.accepted {
            return;
        }
        self.cell = ratatui::crossterm::terminal::window_size()
            .ok()
            .and_then(|window| {
                Some(Size::new(
                    window.width.checked_div(window.columns)?,
                    window.height.checked_div(window.rows)?,
                ))
            })
            .filter(|cell| cell.width > 0 && cell.height > 0);
    }
}

/// tmux and screen take the query for a new window title.
#[cfg(any(unix, test))]
fn titles_windows(term: Option<&str>) -> bool {
    term.is_some_and(|term| term.starts_with("tmux") || term.starts_with("screen"))
}

#[cfg(test)]
mod tests;
