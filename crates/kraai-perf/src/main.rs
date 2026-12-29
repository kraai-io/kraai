use std::path::Path;

use color_eyre::eyre::{OptionExt, Result};
use kraai_tui::StartupOptions;

fn main() -> Result<()> {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments.next();
    let acp = command.as_deref() == Some(kraai_perf::ACP_COMMAND.as_ref());
    let shared = std::env::var_os(kraai_perf::SHARED_SERVER_ENV).is_some();
    if (!acp || !shared)
        && let Some(path) = std::env::var_os(kraai_perf::WRITES_ENV)
    {
        trace_writes(Path::new(&path))?;
    }
    if let Some(exit_code) =
        kraai_runtime::run_internal_server_with_catalog(kraai_perf::MODEL_CATALOG)
            .or_else(kraai_tui::run_internal_process)
    {
        std::process::exit(exit_code);
    }
    if acp {
        let directory = arguments.next().ok_or_eyre("Missing directory")?;
        let directory = Path::new(&directory);
        let options = kraai_acp::Options {
            provider: arguments.next().and_then(|value| value.into_string().ok()),
            model: arguments.next().and_then(|value| value.into_string().ok()),
            profile: Some(kraai_perf::PROFILE.into()),
            options: Vec::new(),
        };
        if shared {
            let client = kraai_runtime::RuntimeClient {
                storage_root: Some(kraai_perf::storage(directory)),
                provider_config_path: Some(kraai_perf::provider_config(directory)),
                script_runtime_roots: Some(kraai_perf::script_runtime_roots()),
                ..Default::default()
            };
            let program = std::env::current_exe()?;
            return kraai_acp::run_stdio(
                |executor| client.connect_shared_on(executor, program),
                options,
            );
        }
        let builder = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(kraai_perf::runtime(directory))?;
        return kraai_acp::run_stdio(|executor| builder.build_on(executor), options);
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

fn trace_writes(path: &Path) -> Result<()> {
    use tracing_subscriber::prelude::*;

    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(path)?;
    let filter = tracing_subscriber::filter::Targets::new().with_target(
        "kraai_persistence::writes",
        tracing_subscriber::filter::LevelFilter::TRACE,
    );
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::sync::Mutex::new(file))
                .with_ansi(false)
                .without_time()
                .with_target(false)
                .with_level(false)
                .with_filter(filter),
        )
        .init();
    Ok(())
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
        builder.use_current_executable_as_nushell_host().build(),
        StartupOptions {
            agent_profile_id: Some(kraai_perf::PROFILE.into()),
            message,
        },
    )
}
