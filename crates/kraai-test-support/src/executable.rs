use std::io::{Error, Result};
use std::path::Path;
use std::process::Command;

/// A child writes the file because a process forked by another test would inherit our writable
/// handle, and running the file would then fail with ETXTBSY.
pub fn write_executable(path: &Path, contents: &str) -> Result<()> {
    let status = Command::new("sh")
        .args(["-c", "printf '%s' \"$1\" > \"$0\" && chmod 755 \"$0\""])
        .arg(path)
        .arg(contents)
        .status()?;
    if !status.success() {
        return Err(Error::other(format!("writing {} failed", path.display())));
    }
    Ok(())
}
