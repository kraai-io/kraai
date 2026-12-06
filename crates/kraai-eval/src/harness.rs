use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::cache::sha256_file;
use crate::{EvalUpstream, KraaiProviderConfig, KraaiProviderKind, ModelProxyRequest};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessProfile {
    pub schema_version: u32,
    pub name: String,
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub reasoning_args: Vec<String>,
    #[serde(default)]
    pub web_args: Vec<String>,
    #[serde(default)]
    pub no_web_args: Vec<String>,
    #[serde(default)]
    pub files: BTreeMap<String, String>,
    #[serde(default)]
    pub reasoning_files: BTreeMap<String, String>,
    #[serde(default)]
    pub proxy: ProxyKind,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default = "default_max_requests")]
    pub max_requests: u64,
    #[serde(default)]
    pub kraai_provider: Option<KraaiProviderKind>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    #[default]
    None,
    Openai,
    CodexSubscription,
    Anthropic,
}

impl ProxyKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Openai => "openai",
            Self::CodexSubscription => "codex_subscription",
            Self::Anthropic => "anthropic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedHarness {
    pub name: String,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub files: BTreeMap<String, String>,
    pub env: BTreeMap<String, String>,
    pub kraai_provider: Option<KraaiProviderConfig>,
    pub version: String,
    pub model: String,
    pub reasoning: Option<String>,
}

impl ResolvedHarness {
    pub fn model_label(&self) -> String {
        match &self.reasoning {
            Some(reasoning) => format!("{}-{reasoning}", self.model),
            None => self.model.clone(),
        }
    }
}

impl HarnessProfile {
    pub fn load(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .wrap_err_with(|| format!("read harness profile {}", path.display()))?;
        let mut profile: Self = toml::from_str(&contents)
            .wrap_err_with(|| format!("parse harness profile {}", path.display()))?;
        profile.validate()?;
        if profile.program.is_relative() && !is_bare_program(&profile.program) {
            let directory = path
                .parent()
                .filter(|directory| !directory.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            profile.program = std::path::absolute(directory)?.join(&profile.program);
        }
        Ok(profile)
    }

    pub fn resolve(
        &self,
        model: &str,
        reasoning: Option<&str>,
        web: bool,
        program_override: Option<&Path>,
    ) -> Result<ResolvedHarness> {
        self.validate()?;
        let model = template_value("model", model)?;
        let reasoning = reasoning
            .map(|reasoning| template_value("reasoning", reasoning))
            .transpose()?;
        if reasoning.is_some() && self.reasoning_args.is_empty() && self.reasoning_files.is_empty()
        {
            bail!(
                "harness profile {} has no reasoning_args or reasoning_files, so it cannot set --reasoning",
                self.name
            );
        }
        let program = resolve_program(program_override.unwrap_or(&self.program))?;
        let reasoning_args = reasoning.map_or_else(Vec::new, |reasoning| {
            self.reasoning_args
                .iter()
                .map(|arg| arg.replace("{reasoning}", reasoning))
                .collect()
        });
        let web_args = if web {
            &self.web_args
        } else {
            &self.no_web_args
        };
        let reasoning_files = reasoning.map_or_else(BTreeMap::new, |reasoning| {
            self.reasoning_files
                .iter()
                .map(|(path, contents)| (path.clone(), contents.replace("{reasoning}", reasoning)))
                .collect()
        });
        Ok(ResolvedHarness {
            name: self.name.trim().to_owned(),
            version: sha256_file(&program)?,
            program,
            args: reasoning_args
                .iter()
                .chain(web_args)
                .chain(&self.args)
                .map(|arg| arg.replace("{model}", model))
                .collect(),
            files: self
                .files
                .clone()
                .into_iter()
                .chain(reasoning_files)
                .map(|(path, contents)| (path, contents.replace("{model}", model)))
                .collect(),
            env: self
                .env
                .iter()
                .map(|(name, value)| (name.clone(), value.replace("{model}", model)))
                .collect(),
            kraai_provider: self
                .kraai_provider
                .map(|kind| KraaiProviderConfig::new(kind, model)),
            model: model.to_owned(),
            reasoning: reasoning.map(str::to_owned),
        })
    }

    pub fn model_proxy(&self) -> Result<Option<ModelProxyRequest>> {
        Ok(match self.proxy {
            ProxyKind::None => None,
            ProxyKind::Openai => Some(ModelProxyRequest::openai(
                EvalUpstream::from_environment()?,
                self.max_requests,
            )),
            ProxyKind::Anthropic => Some(ModelProxyRequest::anthropic(
                EvalUpstream::from_environment()?,
                self.max_requests,
            )),
            ProxyKind::CodexSubscription => {
                Some(ModelProxyRequest::codex_subscription(self.max_requests))
            }
        })
    }

    pub fn has_model_proxy(&self) -> bool {
        self.proxy != ProxyKind::None
    }

    fn validate(&self) -> Result<()> {
        if self.schema_version != 1 {
            bail!(
                "unsupported harness schema version: {}",
                self.schema_version
            );
        }
        if self.name.trim().is_empty() || self.name.contains('\0') {
            bail!("harness name must not be empty or contain a null byte");
        }
        if self.program.as_os_str().is_empty() {
            bail!("harness program must not be empty");
        }
        if self
            .non_reasoning_args()
            .chain(&self.reasoning_args)
            .any(|arg| arg.contains('\0'))
        {
            bail!("harness arguments must not contain null bytes");
        }
        if self
            .non_reasoning_args()
            .chain(self.files.values())
            .any(|arg| arg.contains("{reasoning}"))
        {
            bail!(
                "put {{reasoning}} in reasoning_args or reasoning_files, which are only used with --reasoning"
            );
        }
        if !self.reasoning_args.is_empty()
            && !self
                .reasoning_args
                .iter()
                .any(|arg| arg.contains("{reasoning}"))
        {
            bail!("reasoning_args must use the {{reasoning}} placeholder");
        }
        if !self.reasoning_files.is_empty()
            && !self
                .reasoning_files
                .values()
                .any(|contents| contents.contains("{reasoning}"))
        {
            bail!("reasoning_files must use the {{reasoning}} placeholder");
        }
        if self
            .files
            .iter()
            .chain(&self.reasoning_files)
            .any(|(path, contents)| !valid_home_path(path) || contents.contains('\0'))
        {
            bail!(
                "harness file paths must be relative to the home directory without . or .. components, and files must not contain null bytes"
            );
        }
        if let Some(path) = self
            .reasoning_files
            .keys()
            .find(|path| self.files.contains_key(*path))
        {
            bail!("{path} is in both files and reasoning_files");
        }
        if self.max_requests == 0 {
            bail!("harness max_requests must be greater than zero");
        }
        if let Some(kind) = self.kraai_provider
            && self.proxy != kind.proxy()
        {
            bail!(
                "kraai_provider = \"{}\" needs proxy = \"{}\"",
                kind.type_id(),
                kind.proxy().name()
            );
        }
        if self.kraai_provider.is_none()
            && self
                .non_reasoning_args()
                .any(|arg| arg.contains("{provider_id}") || arg.contains("{provider_config}"))
        {
            bail!("provider placeholders require kraai_provider");
        }
        if let Some(name) = self.env.keys().find(|name| !valid_environment_name(name)) {
            bail!("harness env name {name:?} is not a valid environment variable name");
        }
        if self.env.values().any(|value| value.contains('\0')) {
            bail!("harness env values must not contain null bytes");
        }
        if self.env.values().any(|value| value.contains("{reasoning}")) {
            bail!("harness env values cannot use {{reasoning}}");
        }
        if !self.has_model_proxy()
            && self
                .env
                .values()
                .any(|value| value.contains("{base_url}") || value.contains("{api_key}"))
        {
            bail!("the base_url and api_key placeholders require a model proxy");
        }
        if !self.has_model_proxy()
            && self
                .non_reasoning_args()
                .chain(self.files.values())
                .chain(self.reasoning_files.values())
                .any(|arg| arg.contains("{base_url}"))
        {
            bail!("the base_url placeholder requires a model proxy");
        }
        Ok(())
    }

    fn non_reasoning_args(&self) -> impl Iterator<Item = &String> {
        self.args
            .iter()
            .chain(&self.web_args)
            .chain(&self.no_web_args)
    }
}

fn template_value<'a>(name: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        bail!("harness {name} must not be empty or contain a null byte");
    }
    if value.contains(['{', '}', '"', '\\']) {
        bail!("harness {name} must not contain braces, quotes or backslashes");
    }
    Ok(value)
}

fn default_max_requests() -> u64 {
    64
}

fn valid_environment_name(name: &str) -> bool {
    let mut characters = name.chars();
    characters
        .next()
        .is_some_and(|character| character.is_ascii_alphabetic() || character == '_')
        && characters.all(|character| character.is_ascii_alphanumeric() || character == '_')
}

pub(crate) fn valid_home_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\0', '\\'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn is_bare_program(program: &Path) -> bool {
    program.components().count() == 1 && program.file_name().is_some()
}

fn resolve_program(program: &Path) -> Result<PathBuf> {
    if is_bare_program(program) {
        let path = std::env::var_os("PATH")
            .ok_or_else(|| color_eyre::eyre::eyre!("PATH is unavailable"))?;
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(program);
            if is_executable(&candidate) {
                return candidate
                    .canonicalize()
                    .wrap_err_with(|| format!("resolve harness program {}", candidate.display()));
            }
        }
        bail!("harness program not found on PATH: {}", program.display());
    }
    if !is_executable(program) {
        bail!(
            "harness program is missing or not executable: {}",
            program.display()
        );
    }
    program
        .canonicalize()
        .wrap_err_with(|| format!("resolve harness program {}", program.display()))
}

fn is_executable(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

#[cfg(test)]
mod tests;
