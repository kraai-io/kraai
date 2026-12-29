use std::path::Path;

use color_eyre::eyre::{OptionExt, Result};
use kraai_tui::StartupOptions;

fn main() -> Result<()> {
    if let Some(exit_code) = kraai_tui::run_internal_process() {
        std::process::exit(exit_code);
    }
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next();
    if command.as_deref() == Some(kraai_perf::ACP_COMMAND.as_ref()) {
        let directory = arguments.next().ok_or_eyre("Missing directory")?;
        let options = kraai_acp::Options {
            provider: arguments.next().and_then(|value| value.into_string().ok()),
            model: arguments.next().and_then(|value| value.into_string().ok()),
            profile: Some(kraai_perf::PROFILE.into()),
            options: Vec::new(),
        };
        if let Some(path) = arguments.next() {
            use tracing_subscriber::prelude::*;

            let filter = tracing_subscriber::filter::Targets::new().with_target(
                "kraai_persistence::writes",
                tracing_subscriber::filter::LevelFilter::TRACE,
            );
            tracing_subscriber::registry()
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_writer(std::sync::Mutex::new(std::fs::File::create(path)?))
                        .with_ansi(false)
                        .without_time()
                        .with_target(false)
                        .with_level(false)
                        .with_filter(filter),
                )
                .init();
        }
        let builder = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(kraai_perf::runtime(Path::new(&directory)))?;
        return kraai_acp::run_stdio(builder, options);
    }
    if command.as_deref() != Some(kraai_perf::TERMINAL_COMMAND.as_ref()) {
        std::process::exit(kraai_nushell_runtime::run_host_process());
    }
    color_eyre::install()?;
    let directory = arguments.next().ok_or_eyre("Missing directory")?;
    let message = arguments
        .next()
        .map(|message| message.to_string_lossy().into_owned());
    run_terminal(Path::new(&directory), message)
}

fn run_terminal(directory: &Path, message: Option<String>) -> Result<()> {
    #[cfg(unix)]
    {
        rustix::process::setsid()?;
        rustix::process::ioctl_tiocsctty(std::io::stdin())?;
    }
    let builder = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(kraai_perf::runtime(directory))?;
    kraai_tui::run(
        builder,
        StartupOptions {
            agent_profile_id: Some(kraai_perf::PROFILE.into()),
            message,
        },
    )
}
