use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::Result;
use kraai_runtime::RuntimeBuilder;
use kraai_tui::StartupOptions;

#[derive(Debug, Parser)]
#[command(name = "kraai", version = kraai_runtime::VERSION)]
struct Cli {
    #[arg(long = "agent-profile", value_name = "ID")]
    agent_profile: Option<String>,

    #[arg(long, value_name = "TEXT")]
    message: Option<String>,

    #[arg(long = "provider-config", value_name = "PATH")]
    provider_config: Option<PathBuf>,
}

fn main() -> Result<()> {
    if let Some(exit_code) = kraai_tui::run_internal_process() {
        std::process::exit(exit_code);
    }
    color_eyre::install()?;

    let cli = Cli::parse();
    let runtime = RuntimeBuilder::new(kraai_providers::DefaultProviders);
    let runtime = match cli.provider_config {
        Some(path) => runtime.provider_config_path(path),
        None => runtime,
    };
    kraai_tui::run(
        runtime,
        StartupOptions {
            agent_profile_id: cli.agent_profile,
            message: cli.message,
        },
    )
}

#[cfg(test)]
mod tests;
