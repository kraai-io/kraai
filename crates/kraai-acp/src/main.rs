use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::Result;
use kraai_runtime::RuntimeClient;

#[derive(Parser)]
#[command(version = kraai_runtime::VERSION)]
struct Cli {
    #[arg(long)]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
    #[arg(long = "option", value_name = "ID=VALUE")]
    options: Vec<String>,
    #[arg(long)]
    agent_profile: Option<String>,
    #[arg(long)]
    provider_config: Option<PathBuf>,
    #[arg(long)]
    storage_root: Option<PathBuf>,
}

fn main() -> Result<()> {
    if let Some(code) = kraai_runtime::run_internal_process() {
        std::process::exit(code);
    }
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .init();
    let client = RuntimeClient {
        provider_config_path: cli.provider_config,
        storage_root: cli.storage_root,
        ..Default::default()
    };
    let options = kraai_acp::Options {
        provider: cli.provider,
        model: cli.model,
        profile: cli.agent_profile,
        options: cli.options,
    };
    let program = std::env::current_exe()?;
    kraai_acp::run_stdio(
        |executor| client.connect_shared_on(executor, program),
        options,
    )
}
