use std::path::Path;

const MOVED: [&str; 4] = ["workspaces", "mcp-auth", "provider-state", "script-output"];

/// TODO: delete once installs from before everything Kraai writes moved under `data` are gone.
pub fn move_legacy_state(storage_root: &Path) {
    let data = storage_root.join("data");
    for name in MOVED {
        let old = storage_root.join(name);
        let new = data.join(name);
        if !old.exists() || new.exists() {
            continue;
        }
        let moved = kraai_io::fs::create_dir_all_in(storage_root, &data)
            .and_then(|()| std::fs::rename(&old, &new))
            .and_then(|()| kraai_io::fs::sync_directory(&data))
            .and_then(|()| kraai_io::fs::sync_directory(storage_root));
        if let Err(error) = moved {
            tracing::warn!(
                "Failed to move {} to {}: {error}",
                old.display(),
                new.display()
            );
        }
    }
}

#[cfg(test)]
mod tests;
