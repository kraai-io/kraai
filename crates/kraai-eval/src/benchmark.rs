use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use color_eyre::eyre::{Result, ensure};
use serde::Serialize;

use crate::ResolvedHarness;
use crate::cache::hash_chunks;
use crate::command::run_trusted;
use crate::sandbox::named_programs;

#[derive(Serialize)]
pub struct BenchmarkSpec {
    pub schema_version: u32,
    pub harness: String,
    pub runner_bundle: PathBuf,
    pub runner_path: PathBuf,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub programs: BTreeMap<String, PathBuf>,
    pub runner_args: Vec<String>,
    pub runner_files: BTreeMap<String, String>,
    pub runner_env: BTreeMap<String, String>,
    pub model: String,
    pub proxy_command: Vec<String>,
    pub bundle_sha256: String,
}

pub fn prepare_benchmark_spec(
    harness: &ResolvedHarness,
    proxy_command: Vec<String>,
    bundles: &Path,
    spec_dir: &Path,
) -> Result<PathBuf> {
    let programs = named_programs(&harness.programs)?;
    let roots = std::iter::once(&harness.program)
        .chain(programs.values())
        .map(|program| runner_store_root(program))
        .collect::<Result<BTreeSet<_>>>()?;
    let (runner_bundle, bundle_sha256) = runner_bundle(&roots, bundles)?;
    let spec = BenchmarkSpec {
        schema_version: 1,
        harness: harness.name.clone(),
        bundle_sha256,
        runner_bundle,
        runner_path: harness.program.clone(),
        programs,
        runner_args: harness.args.clone(),
        runner_files: harness.files.clone(),
        runner_env: harness.env.clone(),
        model: harness.model.clone(),
        proxy_command,
    };
    fs::create_dir_all(spec_dir)?;
    let path = spec_dir.join("kraai-eval-spec.json");
    fs::write(&path, serde_json::to_vec_pretty(&spec)?)?;
    Ok(path)
}

fn bundle_name(store_roots: &BTreeSet<PathBuf>) -> String {
    let names = store_roots
        .iter()
        .filter_map(|root| root.file_name())
        .map(|name| name.to_string_lossy())
        .collect::<Vec<_>>();
    match names.as_slice() {
        [name] => name.to_string(),
        names => hash_chunks(&names.iter().map(|name| name.as_bytes()).collect::<Vec<_>>()),
    }
}

fn runner_bundle(store_roots: &BTreeSet<PathBuf>, bundles: &Path) -> Result<(PathBuf, String)> {
    let directory = bundles.join(bundle_name(store_roots));
    let bundle = directory.join("runner.tar");
    let checksum = directory.join("runner.tar.sha256");
    if let Ok(saved) = fs::read_to_string(&checksum) {
        return Ok((bundle, saved.trim().to_owned()));
    }
    fs::create_dir_all(bundles)?;
    let staging = bundles.join(format!(".{}", ulid::Ulid::generate()));
    let built = build_runner_bundle(store_roots, &staging).and_then(|digest| {
        fs::write(staging.join("runner.tar.sha256"), format!("{digest}\n"))?;
        match fs::rename(&staging, &directory) {
            Ok(()) => Ok(digest),
            Err(_) if checksum.is_file() => {
                fs::remove_dir_all(&staging)?;
                Ok(fs::read_to_string(&checksum)?.trim().to_owned())
            }
            Err(error) => Err(error.into()),
        }
    });
    if built.is_err() && staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    Ok((bundle, built?))
}

fn build_runner_bundle(store_roots: &BTreeSet<PathBuf>, artifact_dir: &Path) -> Result<String> {
    fs::create_dir_all(artifact_dir)?;
    let artifact_dir = artifact_dir.canonicalize()?;
    let mut query = vec![
        String::from("nix-store"),
        String::from("--query"),
        String::from("--requisites"),
    ];
    query.extend(
        store_roots
            .iter()
            .map(|root| root.to_string_lossy().into_owned()),
    );
    let closure = run_trusted(&query, &artifact_dir, Duration::from_secs(120))?;
    ensure!(
        closure.success(),
        "failed to resolve runner's Nix closure: {}",
        String::from_utf8_lossy(&closure.stderr)
    );
    let mut roots = String::from_utf8(closure.stdout)?
        .lines()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    roots.sort();
    roots.dedup();
    ensure!(!roots.is_empty(), "runner Nix closure is empty");
    for root in &roots {
        ensure!(
            runner_store_root(Path::new(root))? == Path::new(root),
            "invalid Nix closure root"
        );
    }
    let archive_roots = roots
        .iter()
        .map(|root| root.trim_prefix('/'))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        artifact_dir.join("closure.txt"),
        format!("{archive_roots}\n"),
    )?;
    let runner_bundle = artifact_dir.join("runner.tar");
    let archive = run_trusted(
        &[
            String::from("tar"),
            String::from("--create"),
            String::from("--file"),
            runner_bundle.to_string_lossy().into_owned(),
            String::from("--directory"),
            String::from("/"),
            String::from("--sort=name"),
            String::from("--exclude=nix/store/*-glibc-*/etc/ld.so.cache"),
            String::from("--exclude=nix/store/*-glibc-*/etc/ld.so.conf"),
            String::from("--exclude=nix/store/*-systemd-*/lib/environment.d/99-environment.conf"),
            String::from("--mtime=@0"),
            String::from("--owner=0"),
            String::from("--group=0"),
            String::from("--numeric-owner"),
            String::from("--verbatim-files-from"),
            String::from("--files-from"),
            artifact_dir
                .join("closure.txt")
                .to_string_lossy()
                .into_owned(),
        ],
        &artifact_dir,
        Duration::from_secs(600),
    )?;
    ensure!(
        archive.success(),
        "failed to bundle runner's Nix closure: {}",
        String::from_utf8_lossy(&archive.stderr)
    );
    crate::cache::sha256_file(&runner_bundle)
}

pub fn runner_store_root(program: &Path) -> Result<PathBuf> {
    let suffix = program.strip_prefix("/nix/store").map_err(|error| color_eyre::eyre::eyre!(
        "public benchmarks require a Nix-packaged runner; use `nix build .#kraai-headless` and --runner ./result/bin/kraai-headless: {error}"
    ))?;
    let component = suffix
        .components()
        .next()
        .ok_or_else(|| color_eyre::eyre::eyre!("runner has no Nix store root"))?;
    ensure!(
        matches!(component, std::path::Component::Normal(_)),
        "invalid Nix store root"
    );
    ensure!(
        !suffix
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir)),
        "runner path contains parent traversal"
    );
    Ok(Path::new("/nix/store").join(component.as_os_str()))
}

#[cfg(test)]
mod tests;
