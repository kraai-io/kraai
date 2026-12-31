use super::types::UiMode;
use std::time::{Duration, Instant};

use ratatui::{Terminal, backend::Backend, layout::Position};

use super::AppState;

#[derive(Default)]
pub(super) struct CursorBlink {
    epoch: Option<Instant>,
    pub(super) hidden: bool,
    pub(super) position: Option<Position>,
}

impl CursorBlink {
    pub(super) fn show<B: Backend>(&self, terminal: &mut Terminal<B>) -> Result<(), B::Error> {
        let Some(position) = self.position else {
            return Ok(());
        };
        if self.hidden {
            terminal.hide_cursor()
        } else {
            terminal.set_cursor_position(position)?;
            terminal.show_cursor()
        }
    }

    pub(super) fn update(&mut self, now: Instant, input: bool, software: bool) -> bool {
        if !software {
            self.epoch = None;
        } else if input || self.epoch.is_none() {
            self.epoch = Some(now);
        }
        let hidden = self
            .epoch
            .is_some_and(|epoch| !(now.duration_since(epoch).as_millis() / 500).is_multiple_of(2));
        let changed = hidden != self.hidden;
        self.hidden = hidden;
        changed
    }

    pub(super) fn timeout(&self, now: Instant) -> Option<Duration> {
        let epoch = self.epoch?;
        Some(Duration::from_millis(
            500 - (now.duration_since(epoch).as_millis() % 500) as u64,
        ))
    }
}

impl AppState {
    pub(super) fn composer_cursor_enabled(&self) -> bool {
        !(self.errors.open && self.errors.last.is_some())
            && match self.mode {
                UiMode::Chat => !self.has_local_script_approval(),
                UiMode::Agent
                | UiMode::Model
                | UiMode::ModelSettings
                | UiMode::Providers
                | UiMode::Mcp
                | UiMode::Sessions => true,
            }
    }
}

#[cfg(test)]
mod tests;
