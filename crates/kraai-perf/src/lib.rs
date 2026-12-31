use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::eyre::Result;
use kraai_runtime::{ModelCatalog, RuntimeBuilder};

pub const PROFILE: &str = "coding";
pub const ACP_COMMAND: &str = "acp";
pub const TERMINAL_COMMAND: &str = "terminal";
pub const SHARED_SERVER_ENV: &str = "KRAAI_PERF_SHARED_SERVER";
pub const GLIBC_SOCKET_ENV: &str = "KRAAI_PERF_GLIBC_SOCKET";
pub const WRITES_ENV: &str = "KRAAI_PERF_WRITES";
pub const MODEL_CATALOG: &[u8] = br#"{"openai":{"models":{}}}"#;

pub fn client(directory: &Path) -> kraai_runtime::RuntimeClient {
    kraai_runtime::RuntimeClient {
        storage_root: Some(storage(directory)),
        provider_config_path: Some(provider_config(directory)),
        mcp_config_path: Some(directory.join("mcp.toml")),
        script_runtime_roots: Some(script_runtime_roots()),
        ..Default::default()
    }
}

pub async fn runtime(directory: &Path) -> Result<RuntimeBuilder> {
    let catalog = ModelCatalog::from_snapshot(MODEL_CATALOG.to_vec()).await?;
    Ok(RuntimeBuilder::new(kraai_providers::DefaultProviders)
        .model_catalog(Arc::new(catalog))
        .storage_root(storage(directory))
        .provider_config_path(provider_config(directory))
        .mcp_config_path(directory.join("mcp.toml"))
        .script_runtime_roots(script_runtime_roots()))
}

pub fn script_runtime_roots() -> Vec<PathBuf> {
    let nix_store = PathBuf::from("/nix/store");
    nix_store
        .is_dir()
        .then_some(nix_store)
        .into_iter()
        .collect()
}

pub fn home(directory: &Path) -> PathBuf {
    directory.join("home")
}

pub fn storage(directory: &Path) -> PathBuf {
    home(directory).join(".kraai")
}

pub fn provider_config(directory: &Path) -> PathBuf {
    directory.join("providers.toml")
}
