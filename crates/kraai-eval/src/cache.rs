use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, bail};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::proxy::ModelProxyIdentity;
use crate::temporary_directory::TemporaryDirectory;
use crate::{NetworkPolicy, RunResult};

#[derive(Debug, Serialize)]
pub struct ExperimentIdentity {
    pub schema_version: u32,
    pub task_sha256: String,
    pub grader_sha256: String,
    pub runner_artifact_sha256: String,
    pub runner_version: String,
    pub harness_name: String,
    pub model_label: Option<String>,
    pub attempt: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runner_programs: Vec<PathBuf>,
    pub runner_args: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub runner_files: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub runner_env: BTreeMap<String, String>,
    pub sandbox_network: NetworkPolicy,
    pub model_proxy: Option<ModelProxyIdentity>,
    pub provider_config_sha256: Option<String>,
    pub rust_environment_programs: Option<Vec<String>>,
}

impl ExperimentIdentity {
    pub fn digest(&self) -> Result<String> {
        Ok(hash_chunks(&[serde_json::to_vec(self)?]))
    }
}

pub(crate) const DISCARDED_PREFIX: &str = "discarded-";

pub struct ResultStore {
    staging_root: PathBuf,
    relative_dir: PathBuf,
    final_dir: PathBuf,
}

impl ResultStore {
    pub fn new(root: &Path, staging_root: &Path, relative_dir: &Path) -> Self {
        Self {
            staging_root: staging_root.to_path_buf(),
            final_dir: root.join(relative_dir),
            relative_dir: relative_dir.to_path_buf(),
        }
    }

    pub fn relative_dir(&self) -> &Path {
        &self.relative_dir
    }

    pub fn load_result(&self) -> Result<Option<RunResult>> {
        let path = self.final_dir.join("result.json");
        if !path.exists() {
            return Ok(None);
        }
        load_run_result(&path).map(Some)
    }

    pub fn discarded(&self) -> Result<u64> {
        let Some(parent) = self.final_dir.parent().filter(|parent| parent.is_dir()) else {
            return Ok(0);
        };
        let mut discarded = 0;
        for entry in fs::read_dir(parent)? {
            if entry?
                .file_name()
                .to_string_lossy()
                .starts_with(DISCARDED_PREFIX)
            {
                discarded += 1;
            }
        }
        Ok(discarded)
    }

    pub fn discard(&self) -> Result<()> {
        let (Some(parent), Some(name)) = (self.final_dir.parent(), self.final_dir.file_name())
        else {
            bail!("result directory has no parent");
        };
        let archived = parent.join(format!(
            "{DISCARDED_PREFIX}{}-{}",
            name.to_string_lossy(),
            ulid::Ulid::generate()
        ));
        fs::rename(&self.final_dir, &archived).wrap_err_with(|| {
            format!(
                "move {} to {}",
                self.final_dir.display(),
                archived.display()
            )
        })
    }

    pub(crate) fn begin(&self) -> Result<TemporaryDirectory> {
        fs::create_dir_all(&self.staging_root)?;
        let path = self.staging_root.join(ulid::Ulid::generate().to_string());
        fs::create_dir(&path)?;
        Ok(TemporaryDirectory::new(path))
    }

    pub fn commit(
        &self,
        staging: &Path,
        manifest: &serde_json::Value,
        result: &RunResult,
    ) -> Result<()> {
        fs::write(
            staging.join("manifest.json"),
            serde_json::to_vec_pretty(manifest)?,
        )?;
        fs::write(
            staging.join("result.json"),
            serde_json::to_vec_pretty(result)?,
        )?;
        if self.final_dir.exists() {
            bail!(
                "evaluation result already exists at {}",
                self.final_dir.display()
            );
        }
        let parent = self
            .final_dir
            .parent()
            .ok_or_else(|| color_eyre::eyre::eyre!("result directory has no parent"))?;
        fs::create_dir_all(parent)?;
        fs::rename(staging, &self.final_dir).wrap_err("atomically commit evaluation result")?;
        Ok(())
    }
}

pub fn load_run_result(path: &Path) -> Result<RunResult> {
    let mut result = read_run_result(path)?;
    hydrate_accounting(path, &mut result)?;
    Ok(result)
}

fn read_run_result(path: &Path) -> Result<RunResult> {
    serde_json::from_slice(
        &fs::read(path).wrap_err_with(|| format!("read run result {}", path.display()))?,
    )
    .wrap_err_with(|| format!("parse run result {}", path.display()))
}

fn hydrate_accounting(path: &Path, result: &mut RunResult) -> Result<()> {
    if let Some(proxy) = result.metrics.proxy.as_mut()
        && let Some(accounting) =
            crate::load_accounting(&path.with_file_name("request-accounting.json"))?
    {
        proxy.accounting = Some(accounting);
        proxy.accounting_error = None;
    }
    Ok(())
}

pub fn path_segment(value: &str, fallback: &str) -> String {
    let mut segment = String::new();
    let mut previous_was_separator = false;
    for character in value.trim().chars().take(96) {
        let character = if character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-')
        {
            character
        } else {
            '-'
        };
        if character == '-' && previous_was_separator {
            continue;
        }
        previous_was_separator = character == '-';
        segment.push(character);
    }
    let segment = segment.trim_matches(['.', '-', '_']);
    if segment.is_empty() {
        fallback.to_string()
    } else {
        segment.to_string()
    }
}

pub fn hash_file(path: &Path) -> Result<String> {
    file_digest(path, true)
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    file_digest(path, false)
}

fn file_digest(path: &Path, prefix_length: bool) -> Result<String> {
    require_file(path)?;
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let mut hasher = Sha256::new();
    if prefix_length {
        hasher.update(length.to_le_bytes());
    }
    let mut buffer = [0_u8; 8192];
    let mut bytes_read = 0_u64;
    loop {
        let count = match file.read(&mut buffer) {
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error.into()),
        };
        if count == 0 {
            break;
        }
        bytes_read = bytes_read.saturating_add(count as u64);
        let chunk = buffer
            .get(..count)
            .ok_or_else(|| color_eyre::eyre::eyre!("file read exceeded hash buffer"))?;
        hasher.update(chunk);
    }
    if prefix_length && bytes_read != length {
        return Ok(hash_chunks(&[fs::read(path)?]));
    }
    Ok(finish_hash(hasher))
}

pub(crate) fn read_hashed_text_file(path: &Path) -> Result<(String, String)> {
    require_file(path)?;
    let text = fs::read_to_string(path)?;
    let digest = hash_chunks(&[text.as_bytes()]);
    Ok((text, digest))
}

fn require_file(path: &Path) -> Result<()> {
    if !path.is_file() {
        bail!("runner artifact is not a file: {}", path.display());
    }
    Ok(())
}

pub(crate) fn hash_chunks(chunks: &[impl AsRef<[u8]>]) -> String {
    let mut hasher = Sha256::new();
    for chunk in chunks {
        let chunk = chunk.as_ref();
        hasher.update((chunk.len() as u64).to_le_bytes());
        hasher.update(chunk);
    }
    finish_hash(hasher)
}

fn finish_hash(hasher: Sha256) -> String {
    encode_hex(&hasher.finalize())
}

pub(crate) fn encode_hex(bytes: &[u8]) -> String {
    let mut encoded = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(encoded, "{byte:02x}");
    }
    encoded
}

#[cfg(test)]
mod tests;
