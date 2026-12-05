use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use color_eyre::eyre::{Result, bail};
use kraai_eval::{KraaiProviderConfigRequest, ModelProxyRequest, ProxyServiceRequest};

#[derive(Debug, Args)]
pub(super) struct ProxyArgs {
    #[arg(long)]
    state_dir: PathBuf,
    #[arg(long, default_value_t = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0))]
    listen: SocketAddr,
    #[arg(long, default_value = "127.0.0.1")]
    advertise_host: String,
    #[arg(
        long,
        value_parser = ["codex_subscription", "openai", "anthropic"],
        conflicts_with = "provider_config",
        help = "Proxy for a non-Kraai harness; defaults to codex_subscription. A provider config picks the proxy from the provider's type instead"
    )]
    proxy: Option<String>,
    #[arg(
        long,
        help = "Defaults to OPENAI_API_KEY, or ANTHROPIC_API_KEY for --proxy anthropic"
    )]
    credential_env: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u64).range(1..))]
    max_requests: u64,
    #[arg(long)]
    provider_config: Option<PathBuf>,
    #[arg(long, requires = "provider_config")]
    provider: Option<String>,
    #[arg(long)]
    model: Option<String>,
}

pub(super) fn execute(args: ProxyArgs) -> Result<ExitCode> {
    let provider_config = args
        .provider_config
        .map(|source| KraaiProviderConfigRequest::new(source, args.provider));
    let model_proxy = match (&provider_config, args.proxy.as_deref(), args.base_url) {
        (None, Some("openai"), base_url) => ModelProxyRequest::openai(
            args.credential_env
                .unwrap_or_else(|| String::from("OPENAI_API_KEY")),
            base_url,
            args.max_requests,
        ),
        (None, Some("anthropic"), base_url) => ModelProxyRequest::anthropic(
            args.credential_env
                .unwrap_or_else(|| String::from("ANTHROPIC_API_KEY")),
            base_url,
            args.max_requests,
        ),
        (_, _, Some(_)) => bail!("--base-url only applies to --proxy openai or anthropic"),
        (Some(provider), _, None) => {
            ModelProxyRequest::kraai_provider(provider.clone(), args.max_requests)?
        }
        (None, _, None) => ModelProxyRequest::codex_subscription(args.max_requests),
    };
    let model_proxy = match &args.model {
        Some(model) => model_proxy.with_model(model),
        None => model_proxy,
    };
    kraai_eval::serve_model_proxy(ProxyServiceRequest {
        model_proxy,
        state_dir: args.state_dir,
        listen_address: args.listen,
        advertise_host: args.advertise_host,
        provider_config,
    })?;
    Ok(ExitCode::SUCCESS)
}
