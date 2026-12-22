use color_eyre::eyre::Result;
use kraai_runtime::RuntimeBuilder;

use crate::app::App;
pub use crate::app::StartupOptions;

mod app;
mod clipboard_image;
mod components;
mod duration;
mod terminal_cursor;
mod terminal_features;
mod terminal_loss;
#[cfg(test)]
#[cfg(unix)]
mod terminal_session_tests;
mod theme;

struct TerminalSessionGuard {
    active: bool,
    cursor: std::sync::Arc<terminal_cursor::CursorOverride>,
}

impl TerminalSessionGuard {
    fn new() -> Self {
        Self {
            active: true,
            cursor: Default::default(),
        }
    }

    fn install_panic_hook(&self) -> crossbeam_channel::Receiver<String> {
        let cursor = self.cursor.clone();
        let ui_thread = std::thread::current().id();
        let (background_panics, receiver) = crossbeam_channel::unbounded();
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if std::thread::current().id() == ui_thread {
                let _ = ratatui::try_restore();
                let _ = cursor.restore();
                previous(info);
                return;
            }
            let message = info.payload_as_str().unwrap_or("unknown panic");
            let _ = background_panics.send(message.to_string());
            tracing::error!(
                location = info.location().map(tracing::field::display),
                backtrace = %std::backtrace::Backtrace::capture(),
                "Background task panicked: {message}"
            );
        }));
        receiver
    }

    fn restore(&mut self) -> std::io::Result<()> {
        if !self.active {
            return self.cursor.restore();
        }
        let feature_result = terminal_features::disable();
        ratatui::restore();
        let cursor_result = self.cursor.restore();
        self.active = false;
        feature_result.and(cursor_result)
    }
}

impl Drop for TerminalSessionGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

/// Executables that call [`run`] must call this before parsing their own command-line arguments.
pub fn run_internal_process() -> Option<i32> {
    clipboard_image::run_internal().or_else(kraai_runtime::run_internal_process)
}

pub fn run(runtime: RuntimeBuilder, startup_options: StartupOptions) -> Result<()> {
    if let Ok(storage_root) = kraai_persistence::agent_state_root() {
        kraai_persistence::move_legacy_state(&storage_root)?;
    }
    let runtime = runtime.use_current_executable_as_nushell_host().build();

    let mut app = App::new(runtime, startup_options);
    app.set_sandbox_check(kraai_sandbox::availability_warning);

    crossterm::terminal::enable_raw_mode()?;
    app.request_cursor_preferences();
    let mut terminal = ratatui::init();
    let mut terminal_guard = TerminalSessionGuard::new();
    app.set_background_panics(terminal_guard.install_panic_hook());
    terminal_features::enable()?;

    let result = app.run(&mut terminal, &terminal_guard.cursor);

    if terminal_loss::detach_if_lost() {
        terminal_guard.active = false;
        return Ok(());
    }
    drop(terminal);
    let restore_result = terminal_guard.restore();

    if result.is_ok()
        && let Some(summary) = app.exit_token_usage_summary()
    {
        println!("{summary}");
    }

    result.and(restore_result.map_err(Into::into))
}
