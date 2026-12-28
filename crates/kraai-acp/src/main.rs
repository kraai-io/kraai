use std::path::PathBuf;

use clap::Parser;
use color_eyre::eyre::Result;
use kraai_runtime::RuntimeBuilder;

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
    let mut builder = RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .use_current_executable_as_nushell_host();
    if let Some(path) = cli.provider_config {
        builder = builder.provider_config_path(path);
    }
    if let Some(path) = cli.storage_root {
        builder = builder.storage_root(path);
    }
    let options = kraai_acp::Options {
        provider: cli.provider,
        model: cli.model,
        profile: cli.agent_profile,
        options: cli.options,
    };
    kraai_acp::run_stdio(builder, options)
}
