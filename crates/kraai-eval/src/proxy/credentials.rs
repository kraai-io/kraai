use std::collections::BTreeSet;

use color_eyre::eyre::{Context, Result, bail};
use kraai_provider_openai_codex::{OpenAiCodexAuthController, OpenAiCodexAuthControllerOptions};

use crate::{KraaiProviderConfigRequest, KraaiProviderKind};

const CHATGPT_UPSTREAM: &str = "https://chatgpt.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApiFormat {
    OpenAi,
    Anthropic,
}

impl ApiFormat {
    fn default_base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) enum ProxyCredentialRequest {
    ApiKey {
        format: ApiFormat,
        credential_env: String,
        base_url: Option<String>,
    },
    CodexSubscription,
    KraaiProvider {
        kind: KraaiProviderKind,
        provider: KraaiProviderConfigRequest,
    },
}

impl ProxyCredentialRequest {
    pub(super) fn resolve(&self) -> Result<UpstreamCredentials> {
        match self {
            ProxyCredentialRequest::ApiKey {
                format,
                credential_env,
                base_url,
            } => {
                let credential = std::env::var(credential_env).wrap_err_with(|| {
                    format!(
                        "model proxy credential environment variable {credential_env} is unavailable"
                    )
                })?;
                if credential.trim().is_empty() {
                    bail!("model proxy credential must not be empty");
                }
                let (upstream, base_path) = split_base_url(
                    base_url.as_deref().unwrap_or(format.default_base_url()),
                    "the harness",
                )?;
                Ok(UpstreamCredentials::ApiKey {
                    format: *format,
                    credential,
                    credential_env: credential_env.clone(),
                    upstream,
                    base_path,
                })
            }
            ProxyCredentialRequest::CodexSubscription => codex_credentials(),
            ProxyCredentialRequest::KraaiProvider { kind, provider } => {
                kraai_provider_credentials(*kind, provider)
            }
        }
    }
}

#[derive(Clone)]
pub(super) enum UpstreamCredentials {
    ApiKey {
        format: ApiFormat,
        credential: String,
        credential_env: String,
        upstream: String,
        base_path: String,
    },
    Codex {
        controller: OpenAiCodexAuthController,
        account_id: String,
    },
    KraaiProvider {
        kind: KraaiProviderKind,
        credential: String,
        provider_id: String,
        upstream: String,
        base_path: String,
    },
}

impl UpstreamCredentials {
    pub(super) fn kind(&self) -> &'static str {
        match self {
            Self::ApiKey {
                format: ApiFormat::OpenAi,
                ..
            } => "openai",
            Self::ApiKey {
                format: ApiFormat::Anthropic,
                ..
            } => "anthropic",
            Self::Codex { .. } => "openai-codex",
            Self::KraaiProvider { kind, .. } => kind.type_id(),
        }
    }

    pub(super) fn format(&self) -> ApiFormat {
        match self {
            Self::ApiKey { format, .. } => *format,
            Self::Codex { .. } | Self::KraaiProvider { .. } => ApiFormat::OpenAi,
        }
    }

    pub(super) fn upstream(&self) -> &str {
        match self {
            Self::Codex { .. } => CHATGPT_UPSTREAM,
            Self::ApiKey { upstream, .. } | Self::KraaiProvider { upstream, .. } => upstream,
        }
    }

    pub(super) fn base_path(&self) -> &str {
        match self {
            Self::Codex { .. } => "/backend-api",
            Self::ApiKey { base_path, .. } | Self::KraaiProvider { base_path, .. } => base_path,
        }
    }

    pub(super) fn allowed_paths(&self) -> BTreeSet<String> {
        match self {
            Self::ApiKey {
                format: ApiFormat::OpenAi,
                base_path,
                ..
            } => BTreeSet::from([
                format!("{base_path}/chat/completions"),
                format!("{base_path}/models"),
                format!("{base_path}/responses"),
            ]),
            Self::ApiKey {
                format: ApiFormat::Anthropic,
                base_path,
                ..
            } => BTreeSet::from([
                format!("{base_path}/v1/messages"),
                format!("{base_path}/v1/messages/count_tokens"),
                format!("{base_path}/v1/models"),
            ]),
            Self::Codex { .. } => codex_allowed_paths(),
            Self::KraaiProvider {
                kind, base_path, ..
            } => BTreeSet::from([
                match kind {
                    KraaiProviderKind::Responses => format!("{base_path}/responses"),
                    KraaiProviderKind::Codex | KraaiProviderKind::ChatCompletions => {
                        format!("{base_path}/chat/completions")
                    }
                },
                format!("{base_path}/models"),
            ]),
        }
    }

    pub(super) fn credential_source(&self) -> String {
        match self {
            Self::ApiKey { credential_env, .. } => format!("env:{credential_env}"),
            Self::Codex { account_id, .. } => format!("codex-account:{account_id}"),
            Self::KraaiProvider { provider_id, .. } => format!("kraai-provider:{provider_id}"),
        }
    }

    pub(super) fn fingerprint(&self) -> String {
        let material = match self {
            Self::ApiKey { credential, .. } | Self::KraaiProvider { credential, .. } => {
                credential.as_bytes()
            }
            Self::Codex { account_id, .. } => account_id.as_bytes(),
        };
        crate::cache::hash_chunks(&[material])
    }
}

fn kraai_provider_credentials(
    kind: KraaiProviderKind,
    provider: &KraaiProviderConfigRequest,
) -> Result<UpstreamCredentials> {
    let upstream = provider.api_key_upstream()?;
    let (origin, base_path) = split_base_url(
        &upstream.base_url,
        &format!("provider {}", upstream.provider_id),
    )?;
    Ok(UpstreamCredentials::KraaiProvider {
        kind,
        credential: upstream.api_key,
        provider_id: upstream.provider_id,
        upstream: origin,
        base_path,
    })
}

fn split_base_url(base_url: &str, owner: &str) -> Result<(String, String)> {
    let mut url =
        reqwest::Url::parse(base_url).wrap_err_with(|| format!("parse base_url of {owner}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!(
            "base_url of {owner} must be an http or https URL without a username, password, query or fragment"
        );
    }
    let base_path = url.path().trim_end_matches('/').to_owned();
    url.set_path("");
    Ok((url.as_str().trim_end_matches('/').to_owned(), base_path))
}

fn codex_credentials() -> Result<UpstreamCredentials> {
    let storage_root = kraai_persistence::agent_state_root()?;
    let auth_path = storage_root.join("provider-state/openai-codex/auth.json");
    let controller = OpenAiCodexAuthController::new_with_options(
        OpenAiCodexAuthControllerOptions::new(storage_root, auth_path),
    )?;
    let worker = controller.clone();
    let thread = std::thread::spawn(move || -> Result<String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let auth = runtime.block_on(worker.get_request_auth())?;
        Ok(auth.account_id().to_string())
    });
    let account_id = thread
        .join()
        .map_err(|_panic| color_eyre::eyre::eyre!("Codex authentication worker panicked"))??;
    Ok(UpstreamCredentials::Codex {
        controller,
        account_id,
    })
}

pub(super) fn codex_allowed_paths() -> BTreeSet<String> {
    BTreeSet::from([
        String::from("/backend-api/codex/responses"),
        String::from("/backend-api/codex/models"),
    ])
}

#[cfg(test)]
mod tests;
