use std::path::Path;

use color_eyre::eyre::{Result, WrapErr};

const MOVED: [&str; 4] = ["workspaces", "mcp-auth", "provider-state", "script-output"];

/// TODO: delete once installs from before everything Kraai writes moved under `data` are gone.
pub fn move_legacy_state(storage_root: &Path) -> Result<()> {
    let data = storage_root.join("data");
    let mut failed = None;
    for name in MOVED {
        let old = storage_root.join(name);
        let new = data.join(name);
        if !old.exists() || new.exists() {
            continue;
        }
        let moved = kraai_io::fs::create_dir_all_in(storage_root, &data)
            .and_then(|()| rename_unless_moved(&old, &new))
            .and_then(|()| kraai_io::fs::sync_directory(&data))
            .and_then(|()| kraai_io::fs::sync_directory(storage_root))
            .wrap_err_with(|| format!("Failed to move {} to {}", old.display(), new.display()));
        if let Err(error) = moved {
            failed.get_or_insert(error);
        }
    }
    failed.map_or(Ok(()), Err)
}

fn rename_unless_moved(old: &Path, new: &Path) -> std::io::Result<()> {
    match std::fs::rename(old, new) {
        Err(_) if !old.exists() && new.exists() => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests;
