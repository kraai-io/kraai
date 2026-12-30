mod events;
mod methods;
mod wire;

use std::path::{Path, PathBuf};

use kraai_runtime::{RuntimeClient, RuntimeHandle};
use napi::bindgen_prelude::External;
use napi_derive::napi;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

pub use events::{EventSubscription, close_subscription, next_event};

#[derive(Deserialize, Serialize, TS)]
#[ts(export_to = "types.d.ts")]
pub struct RuntimeOptions {
    pub provider_config_path: Option<String>,
    pub storage_root: Option<String>,
    pub runtime_host_path: String,
    pub nushell_host_path: Option<String>,
    pub script_runtime_roots: Option<Vec<String>>,
}

fn host_path(option: &str, path: String) -> napi::Result<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_absolute() || !path.is_file() {
        return Err(napi::Error::from_reason(format!(
            "{option} must be an existing absolute path"
        )));
    }
    Ok(path)
}

#[napi]
pub struct Runtime {
    handle: RuntimeHandle,
    closed: CancellationToken,
}

#[napi]
impl Runtime {
    #[napi(factory, async_runtime, skip_typescript)]
    pub fn create(options: Value) -> napi::Result<Self> {
        let options: RuntimeOptions =
            wire::decode(options).map_err(|error| napi::Error::from_reason(error.to_string()))?;
        let program = host_path("runtime_host_path", options.runtime_host_path)?;
        let mut client = RuntimeClient {
            nushell_host_path: options
                .nushell_host_path
                .map(|path| host_path("nushell_host_path", path))
                .transpose()?,
            script_runtime_roots: options
                .script_runtime_roots
                .map(|roots| roots.into_iter().map(Into::into).collect()),
            provider_config_path: options.provider_config_path.map(Into::into),
            ..Default::default()
        };
        if let Some(path) = options.storage_root {
            if !Path::new(&path).is_absolute() {
                return Err(napi::Error::from_reason(
                    "storage_root must be a non-empty absolute path",
                ));
            }
            client.storage_root = Some(path.into());
        }
        Ok(Self {
            handle: client.connect_shared_on(&tokio::runtime::Handle::current(), program),
            closed: CancellationToken::new(),
        })
    }

    #[napi(skip_typescript)]
    pub fn subscribe(&self) -> External<EventSubscription> {
        EventSubscription::new(self.handle.subscribe(), self.closed.child_token()).into()
    }

    #[napi(skip_typescript)]
    pub fn subscribe_session(&self, session_id: String) -> External<EventSubscription> {
        EventSubscription::new(
            self.handle
                .subscribe_session(&kraai_types::SessionId::new(session_id)),
            self.closed.child_token(),
        )
        .into()
    }

    #[napi(skip_typescript)]
    pub fn startup_status(&self) -> napi::Result<Value> {
        wire::value(self.handle.startup_status())
    }

    #[napi(skip_typescript)]
    pub async fn shutdown(&self) -> napi::Result<Value> {
        self.closed.cancel();
        wire::encode(self.handle.shutdown().await)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.closed.cancel();
    }
}

pub fn export_types(directory: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let cfg = ts_rs::Config::new()
        .with_large_int("number")
        .with_out_dir(directory);
    RuntimeOptions::export_all(&cfg)?;
    kraai_runtime::RuntimeError::export_all(&cfg)?;
    kraai_runtime::RuntimeStartupState::export_all(&cfg)?;
    events::EventRead::export_all(&cfg)?;
    let methods = methods::declarations(&cfg)?;
    let types = std::fs::read_to_string(directory.join("types.d.ts"))?;
    let declarations = format!(
        "{types}\nexport type RuntimeResult<T> = {{ Ok: T }} | {{ Err: RuntimeError }};\nexport declare class Runtime {{\n  private constructor();\n  static create(options: RuntimeOptions): Runtime;\n  subscribe(): EventSubscription;\n  subscribeSession(sessionId: SessionId): EventSubscription;\n  startupStatus(): RuntimeStartupState;\n  shutdown(): Promise<RuntimeResult<null>>;\n{methods}}}\nexport declare class EventSubscription {{\n  private constructor();\n  next(): Promise<EventRead>;\n  close(): void;\n}}\n"
    );
    std::fs::write(directory.join("index.d.ts"), declarations)?;
    Ok(())
}
