use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, bail};
use kraai_eval::TaskManifest;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub(super) struct Task {
    pub path: PathBuf,
    pub manifest: TaskManifest,
}

pub(super) fn default_directory(set: &str) -> PathBuf {
    let local = PathBuf::from("evals/tasks");
    let root = if local.is_dir() {
        local
    } else {
        std::env::var_os("KRAAI_EVAL_TASKS")
            .map(PathBuf::from)
            .unwrap_or(local)
    };
    root.join(set)
}

pub(super) fn discover(directory: &Path) -> Result<Vec<Task>> {
    let entries = fs::read_dir(directory).wrap_err_with(|| {
        format!(
            "read task directory {}; use --tasks-dir to select another",
            directory.display()
        )
    })?;
    let mut ids = BTreeSet::new();
    let mut tasks = Vec::new();
    for entry in entries {
        let path = entry?.path();
        let manifest = if path.is_dir() {
            path.join("task.toml")
        } else {
            path
        };
        if manifest
            .extension()
            .is_none_or(|extension| extension != "toml")
            || !manifest.is_file()
        {
            continue;
        }
        let task = load(&manifest)?;
        if !ids.insert(task.manifest.id.clone()) {
            bail!(
                "duplicate task id {} in {}",
                task.manifest.id,
                directory.display()
            );
        }
        tasks.push(task);
    }
    if tasks.is_empty() {
        bail!("no task manifests found in {}", directory.display());
    }
    tasks.sort_by(|a, b| {
        (a.manifest.order, &a.manifest.id).cmp(&(b.manifest.order, &b.manifest.id))
    });
    Ok(tasks)
}

pub(super) fn select(directory: &Path, selectors: &[String]) -> Result<Vec<Task>> {
    if selectors.is_empty() {
        return discover(directory);
    }
    let mut catalog = None;
    let mut ids = BTreeSet::new();
    let mut selected = Vec::new();
    for selector in selectors {
        let path = Path::new(selector);
        let task = if path.is_file() {
            load(path)?
        } else if path.join("task.toml").is_file() {
            load(&path.join("task.toml"))?
        } else {
            if catalog.is_none() {
                catalog = Some(discover(directory)?);
            }
            catalog
                .as_mut()
                .and_then(|tasks: &mut Vec<Task>| {
                    let index = tasks
                        .iter()
                        .position(|task| task.manifest.id == *selector)?;
                    Some(tasks.remove(index))
                })
                .ok_or_else(|| color_eyre::eyre::eyre!("unknown or repeated task {selector:?}"))?
        };
        if !ids.insert(task.manifest.id.clone()) {
            bail!("task {} was selected more than once", task.manifest.id);
        }
        selected.push(task);
    }
    Ok(selected)
}

fn load(path: &Path) -> Result<Task> {
    let path = path.canonicalize()?;
    let manifest = TaskManifest::load(&path)?;
    manifest.validate(path.parent().unwrap_or_else(|| Path::new(".")))?;
    Ok(Task { path, manifest })
}

#[cfg(test)]
mod tests;
