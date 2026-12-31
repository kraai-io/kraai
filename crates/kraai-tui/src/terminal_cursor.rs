use std::io::{Result, Write};
use std::sync::atomic::{AtomicU8, Ordering};

use ratatui::crossterm::{cursor::SetCursorStyle, execute};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CursorStyle(u8);

impl CursorStyle {
    pub(crate) const fn from_report(value: u8) -> Option<Self> {
        match value {
            1..=6 => Some(Self(value)),
            _ => None,
        }
    }

    fn command(self) -> SetCursorStyle {
        match self.0 {
            1 => SetCursorStyle::BlinkingBlock,
            2 => SetCursorStyle::SteadyBlock,
            3 => SetCursorStyle::BlinkingUnderScore,
            4 => SetCursorStyle::SteadyUnderScore,
            5 => SetCursorStyle::BlinkingBar,
            _ => SetCursorStyle::SteadyBar,
        }
    }

    fn steady(self) -> Self {
        Self(self.0 + self.0 % 2)
    }
}

#[derive(Default)]
pub(crate) struct CursorOverride {
    original: AtomicU8,
}

const _: () = assert!(CursorStyle::from_report(CursorOverride::FALLBACK_STEADY).is_none());
const _: () = assert!(CursorStyle::from_report(CursorOverride::FALLBACK_BLINKING).is_none());

impl CursorOverride {
    const FALLBACK_STEADY: u8 = 7;
    const FALLBACK_BLINKING: u8 = 8;

    pub(crate) fn apply(
        &self,
        style: Option<CursorStyle>,
        animating: bool,
        output: &mut impl Write,
    ) -> Result<bool> {
        // Serialize state and output with restore; stdout's lock allows same-thread panic cleanup.
        let _output_lock = std::io::stdout().lock();
        let original = self.original.load(Ordering::Relaxed);
        let (next, command) = match style {
            Some(style @ CursorStyle(3 | 5)) if animating => (style.0, style.steady().command()),
            Some(style) => {
                if original != 0 {
                    self.original.store(style.0, Ordering::Relaxed);
                    self.restore_with(output)?;
                }
                return Ok(false);
            }
            None if animating => (Self::FALLBACK_STEADY, SetCursorStyle::SteadyBar),
            None => (Self::FALLBACK_BLINKING, SetCursorStyle::BlinkingBar),
        };
        if original != next {
            self.original.store(next, Ordering::Relaxed);
            execute!(output, command)?;
        }
        Ok(animating)
    }

    pub(crate) fn restore(&self) -> Result<()> {
        self.restore_with(&mut std::io::stdout())
    }

    fn restore_with(&self, output: &mut impl Write) -> Result<()> {
        let _output_lock = std::io::stdout().lock();
        let command = match self.original.load(Ordering::Relaxed) {
            Self::FALLBACK_STEADY | Self::FALLBACK_BLINKING => SetCursorStyle::DefaultUserShape,
            value => match CursorStyle::from_report(value) {
                Some(style) => style.command(),
                None => return Ok(()),
            },
        };
        execute!(output, command)?;
        self.original.store(0, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
