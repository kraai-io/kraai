use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;

use color_eyre::eyre::{Result, ensure};
use serde::Serialize;

use super::ModelProxyRequest;
use crate::KraaiProviderConfig;

pub struct ProxyServiceRequest {
    pub model_proxy: ModelProxyRequest,
    pub max_requests: u64,
    pub state_dir: PathBuf,
    pub listen_address: SocketAddr,
    pub advertise_host: String,
    pub kraai_provider: Option<KraaiProviderConfig>,
}

#[derive(Serialize)]
struct Ready {
    schema_version: u32,
    base_url: String,
    api_key: String,
    environment: BTreeMap<String, String>,
    provider_id: Option<String>,
    provider_config: Option<PathBuf>,
    agent_profiles: Option<PathBuf>,
}

pub fn serve_model_proxy(request: ProxyServiceRequest) -> Result<()> {
    let advertise_host = advertised_host(&request.advertise_host)?;
    fs::create_dir(&request.state_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&request.state_dir, fs::Permissions::from_mode(0o700))?;
    }
    let state_dir = request.state_dir.canonicalize()?;
    let proxy = request.model_proxy.start(
        state_dir.join("proxy.events.jsonl"),
        super::ProxyListen::Tcp(request.listen_address),
        request.max_requests,
    )?;
    let mut identity = serde_json::to_value(proxy.record())?;
    if let Some(identity) = identity.as_object_mut() {
        identity.remove("credential_fingerprint");
    }
    fs::write(
        state_dir.join("identity.json"),
        serde_json::to_vec_pretty(&identity)?,
    )?;
    let base_url = reqwest::Url::parse(&format!(
        "http://{}:{}{}",
        advertise_host,
        proxy.address.port(),
        proxy.base_path
    ))?
    .to_string();
    let environment = request
        .kraai_provider
        .as_ref()
        .map(|config| config.environment(proxy.token()))
        .unwrap_or_default();
    let (provider_id, provider_config) = request
        .kraai_provider
        .as_ref()
        .map(|config| {
            Ok::<_, color_eyre::Report>((
                Some(config.provider_id().to_owned()),
                Some(config.materialize(&state_dir, &base_url, None)?),
            ))
        })
        .transpose()?
        .unwrap_or_default();
    let ready = Ready {
        schema_version: 2,
        base_url,
        api_key: proxy.token().to_owned(),
        environment,
        provider_id,
        agent_profiles: provider_config
            .as_ref()
            .and_then(|path| path.parent())
            .map(|directory| directory.join("agents.toml")),
        provider_config,
    };
    kraai_io::fs::atomic_replace_private_unsynced(
        &state_dir.join("ready.json"),
        &serde_json::to_vec(&ready)?,
    )?;
    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
    let metrics = proxy.finish()?;
    fs::write(
        state_dir.join("metrics.json"),
        serde_json::to_vec_pretty(&metrics)?,
    )?;
    fs::remove_file(state_dir.join("ready.json"))?;
    Ok(())
}

fn advertised_host(host: &str) -> Result<String> {
    let address = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(address) = address.parse::<std::net::IpAddr>() {
        return Ok(match address {
            std::net::IpAddr::V4(address) => address.to_string(),
            std::net::IpAddr::V6(address) => format!("[{address}]"),
        });
    }
    ensure!(
        !host.is_empty()
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')),
        "advertise-host must be a hostname or IP address without a port"
    );
    Ok(host.to_owned())
}

#[cfg(test)]
mod tests;
