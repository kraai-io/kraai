use std::collections::BTreeSet;

use color_eyre::eyre::{Context, Result, bail};
use kraai_provider_openai_codex::{OpenAiCodexAuthController, OpenAiCodexAuthControllerOptions};

const CHATGPT_UPSTREAM: &str = "https://chatgpt.com";
pub(crate) const BASE_URL_ENV: &str = "KRAAI_EVAL_BASE_URL";
pub(crate) const API_KEY_ENV: &str = "KRAAI_EVAL_API_KEY";
pub(crate) const ANTHROPIC_WORKSPACE_ENV: &str = "KRAAI_EVAL_ANTHROPIC_WORKSPACE_ID";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ApiFormat {
    OpenAi,
    Anthropic,
}

#[derive(Debug, Clone)]
pub(super) enum ProxyCredentialRequest {
    ApiKey {
        format: ApiFormat,
        upstream: EvalUpstream,
    },
    CodexSubscription,
}

impl ProxyCredentialRequest {
    pub(super) fn resolve(&self) -> Result<UpstreamCredentials> {
        match self {
            ProxyCredentialRequest::ApiKey { format, upstream } => {
                api_key_credentials(*format, upstream)
            }
            ProxyCredentialRequest::CodexSubscription => codex_credentials(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct EvalUpstream {
    base_url: String,
    api_key: String,
    anthropic_workspace_id: Option<String>,
}

impl std::fmt::Debug for EvalUpstream {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EvalUpstream")
            .field("base_url", &self.base_url)
            .field("anthropic_workspace_id", &self.anthropic_workspace_id)
            .finish_non_exhaustive()
    }
}

impl EvalUpstream {
    pub fn new(base_url: impl Into<String>, api_key: impl Into<String>) -> Result<Self> {
        let upstream = Self {
            base_url: base_url.into(),
            api_key: api_key.into(),
            anthropic_workspace_id: None,
        };
        split_base_url(&upstream.base_url)?;
        if upstream.api_key.trim().is_empty() {
            bail!("the eval upstream API key is blank");
        }
        Ok(upstream)
    }

    pub fn from_environment() -> Result<Self> {
        Self::from_variables(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_variables(variable: impl Fn(&str) -> Option<String>) -> Result<Self> {
        let value = |name: &str| variable(name).filter(|value| !value.trim().is_empty());
        match (value(BASE_URL_ENV), value(API_KEY_ENV)) {
            (Some(base_url), Some(api_key)) => Ok(Self {
                anthropic_workspace_id: value(ANTHROPIC_WORKSPACE_ENV)
                    .map(|id| id.trim().to_owned()),
                ..Self::new(base_url, api_key)?
            }),
            (base_url, api_key) => {
                let missing = [
                    base_url.is_none().then_some(BASE_URL_ENV),
                    api_key.is_none().then_some(API_KEY_ENV),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" and ");
                bail!(
                    "set {missing}; {BASE_URL_ENV} and {API_KEY_ENV} are the upstream URL and API key the eval proxy forwards to"
                )
            }
        }
    }
}

pub(super) fn api_key_credentials(
    format: ApiFormat,
    upstream: &EvalUpstream,
) -> Result<UpstreamCredentials> {
    let (origin, base_path) = split_base_url(&upstream.base_url)?;
    Ok(UpstreamCredentials::ApiKey {
        format,
        credential: upstream.api_key.clone(),
        anthropic_workspace_id: upstream.anthropic_workspace_id.clone(),
        upstream: origin,
        base_path,
    })
}

#[derive(Clone)]
pub(super) enum UpstreamCredentials {
    ApiKey {
        format: ApiFormat,
        credential: String,
        anthropic_workspace_id: Option<String>,
        upstream: String,
        base_path: String,
    },
    Codex {
        controller: OpenAiCodexAuthController,
        account_id: String,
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
        }
    }

    pub(super) fn format(&self) -> ApiFormat {
        match self {
            Self::ApiKey { format, .. } => *format,
            Self::Codex { .. } => ApiFormat::OpenAi,
        }
    }

    pub(super) fn upstream(&self) -> &str {
        match self {
            Self::Codex { .. } => CHATGPT_UPSTREAM,
            Self::ApiKey { upstream, .. } => upstream,
        }
    }

    pub(super) fn base_path(&self) -> &str {
        match self {
            Self::Codex { .. } => "/backend-api",
            Self::ApiKey { base_path, .. } => base_path,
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
        }
    }

    pub(super) fn credential_source(&self) -> String {
        match self {
            Self::ApiKey { .. } => format!("env:{API_KEY_ENV}"),
            Self::Codex { account_id, .. } => format!("codex-account:{account_id}"),
        }
    }

    pub(super) fn fingerprint(&self) -> String {
        let material = match self {
            Self::ApiKey { credential, .. } => credential.as_bytes(),
            Self::Codex { account_id, .. } => account_id.as_bytes(),
        };
        crate::cache::hash_chunks(&[material])
    }
}

fn split_base_url(base_url: &str) -> Result<(String, String)> {
    let mut url =
        reqwest::Url::parse(base_url).wrap_err_with(|| format!("parse {BASE_URL_ENV}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        bail!(
            "{BASE_URL_ENV} must be an http or https URL without a username, password, query or fragment"
        );
    }
    let base_path = url.path().trim_end_matches('/').to_owned();
    url.set_path("");
    Ok((url.as_str().trim_end_matches('/').to_owned(), base_path))
}

fn codex_credentials() -> Result<UpstreamCredentials> {
    let storage_root = kraai_persistence::agent_state_root()?;
    kraai_persistence::move_legacy_state(&storage_root)?;
    let auth_path = storage_root.join("data/provider-state/openai-codex/auth.json");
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
