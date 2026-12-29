use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use color_eyre::eyre::{Context, Result, eyre};
use kraai_execution_types::{EnvironmentPolicy, PathPolicy};

pub(crate) fn configured_runtime_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = std::env::var_os("KRAAI_SCRIPT_RUNTIME_ROOTS")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    // Debug binaries use an ELF interpreter and shared libraries from the Nix store. Packaged
    // builds opt in through KRAAI_SCRIPT_RUNTIME_ROOTS instead of exposing the whole store by
    // default.
    if cfg!(debug_assertions) {
        let nix_store = PathBuf::from("/nix/store");
        if nix_store.is_dir() && !roots.iter().any(|root| root == &nix_store) {
            roots.push(nix_store);
        }
    }
    roots
}

pub(super) fn script_environment(
    policy: EnvironmentPolicy,
    path_policy: PathPolicy,
    client: Option<&BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>> {
    const MINIMAL: &[&str] = &["LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE", "TERM", "TZ"];
    const ALLOWED: &[&str] = &[
        "COLORTERM",
        "EDITOR",
        "HOME",
        "LOGNAME",
        "PAGER",
        "SHELL",
        "USER",
        "VISUAL",
        "XDG_CACHE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
    ];
    let mut environment = match policy {
        EnvironmentPolicy::Inherit => match client {
            Some(client) => client.clone(),
            None => std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        },
        EnvironmentPolicy::Minimal | EnvironmentPolicy::AllowList => {
            let extra = if policy == EnvironmentPolicy::AllowList {
                ALLOWED
            } else {
                &[]
            };
            MINIMAL
                .iter()
                .chain(extra)
                .filter_map(|name| {
                    let value = variable(client, name)?.into_string().ok()?;
                    Some(((*name).to_string(), value))
                })
                .collect()
        }
    };
    let inherited_path = variable(client, "PATH").unwrap_or_default();
    let path = match path_policy {
        PathPolicy::Inherit => inherited_path,
        PathPolicy::Packaged => {
            let mut entries = Vec::new();
            if let Some(directory) = std::env::current_exe()
                .ok()
                .and_then(|executable| executable.parent().map(PathBuf::from))
            {
                entries.push(directory);
            }
            entries.extend(std::env::split_paths(&inherited_path));
            std::env::join_paths(entries).context("Failed to construct packaged script PATH")?
        }
    };
    let path = path
        .into_string()
        .map_err(|_error| eyre!("Script PATH contains non-UTF-8 data"))?;
    set_path(&mut environment, path);
    if client.is_some()
        && environment.iter().any(|(name, value)| {
            name.is_empty() || name.contains(['=', '\0']) || value.contains('\0')
        })
    {
        return Err(eyre!("Invalid script environment variable"));
    }
    Ok(environment)
}

fn set_path(environment: &mut BTreeMap<String, String>, path: String) {
    if cfg!(windows) {
        environment.retain(|name, _| !name.eq_ignore_ascii_case("PATH"));
    }
    environment.insert(String::from("PATH"), path);
}

fn variable(client: Option<&BTreeMap<String, String>>, name: &str) -> Option<OsString> {
    let Some(client) = client else {
        return std::env::var_os(name);
    };
    if cfg!(windows) {
        client
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| OsString::from(value))
    } else {
        client.get(name).map(OsString::from)
    }
}

#[cfg(test)]
mod tests;
