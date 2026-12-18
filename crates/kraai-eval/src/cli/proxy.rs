use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Args;
use color_eyre::eyre::{Result, bail, ensure};
use kraai_eval::{
    EvalUpstream, KraaiProviderConfig, KraaiProviderKind, ModelProxyRequest, ProxyKind,
    ProxyServiceRequest,
};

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
        help = "openai and anthropic forward to KRAAI_EVAL_BASE_URL with KRAAI_EVAL_API_KEY. anthropic also sends KRAAI_EVAL_ANTHROPIC_WORKSPACE_ID when set"
    )]
    proxy: String,
    #[arg(
        long,
        value_parser = ["openai-responses", "openai-codex", "anthropic-messages"],
        help = "Write a Kraai provider config of this type for the harness"
    )]
    kraai_provider: Option<String>,
    #[arg(long, default_value_t = 64, value_parser = clap::value_parser!(u64).range(1..))]
    max_requests: u64,
    #[arg(long)]
    model: String,
}

pub(super) fn execute(args: ProxyArgs) -> Result<ExitCode> {
    let (proxy, model_proxy) = match args.proxy.as_str() {
        "openai" => (
            ProxyKind::Openai,
            ModelProxyRequest::openai(EvalUpstream::from_environment()?, args.max_requests),
        ),
        "anthropic" => (
            ProxyKind::Anthropic,
            ModelProxyRequest::anthropic(EvalUpstream::from_environment()?, args.max_requests),
        ),
        "codex_subscription" => (
            ProxyKind::CodexSubscription,
            ModelProxyRequest::codex_subscription(args.max_requests),
        ),
        other => bail!("unknown proxy {other}"),
    };
    let kraai_provider = args
        .kraai_provider
        .as_deref()
        .map(|kind| match kind {
            "openai-responses" => Ok(KraaiProviderKind::OpenaiResponses),
            "openai-codex" => Ok(KraaiProviderKind::OpenaiCodex),
            "anthropic-messages" => Ok(KraaiProviderKind::AnthropicMessages),
            other => bail!("unknown Kraai provider type {other}"),
        })
        .transpose()?;
    if let Some(kind) = kraai_provider {
        ensure!(
            kind.proxy() == proxy,
            "--kraai-provider {} needs --proxy {}",
            kind.type_id(),
            kind.proxy().name()
        );
    }
    kraai_eval::serve_model_proxy(ProxyServiceRequest {
        model_proxy: model_proxy.with_model(&args.model),
        state_dir: args.state_dir,
        listen_address: args.listen,
        advertise_host: args.advertise_host,
        kraai_provider: kraai_provider.map(|kind| KraaiProviderConfig::new(kind, args.model)),
    })?;
    Ok(ExitCode::SUCCESS)
}
