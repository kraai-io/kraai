use color_eyre::eyre::Result;
use serde_json::{Value, json};

#[cfg(target_os = "linux")]
pub(crate) fn resources(pid: u32, parent: u32) -> Result<Value> {
    use std::fs;

    use color_eyre::eyre::{OptionExt, ensure};

    fn field(data: &str, name: &str) -> Result<u64> {
        Ok(data
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|value| value.split_whitespace().next())
            .ok_or_eyre("Missing process measurement")?
            .parse()?)
    }

    let process = std::path::PathBuf::from(format!("/proc/{pid}"));
    let status = fs::read_to_string(process.join("status"))?;
    ensure!(
        field(&status, "PPid:")? == u64::from(parent),
        "Unexpected parent for process {pid}"
    );
    let fds = fs::read_dir(process.join("fd"))?
        .try_fold(0_usize, |count, entry| entry.map(|_| count + 1))?;
    let mut result = json!({
        "threads":field(&status, "Threads:")?, "fds":fds,
        "rss_kib":field(&status, "VmRSS:")?, "pss_kib":null, "private_kib":null,
    });
    match fs::read_to_string(process.join("smaps_rollup")) {
        Ok(data) => {
            result["rss_kib"] = field(&data, "Rss:")?.into();
            result["pss_kib"] = field(&data, "Pss:")?.into();
            result["private_kib"] =
                (field(&data, "Private_Clean:")? + field(&data, "Private_Dirty:")?).into();
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::NotFound
            ) =>
        {
            result["smaps_rollup_error"] = error.to_string().into();
        }
        Err(error) => return Err(error.into()),
    }
    Ok(result)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn resources(pid: u32, _parent: u32) -> Result<Value> {
    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()?;
    color_eyre::eyre::ensure!(output.status.success(), "Cannot measure process {pid}");
    let rss = std::str::from_utf8(&output.stdout)?.trim().parse::<u64>()?;
    Ok(json!({"rss_kib": rss}))
}
