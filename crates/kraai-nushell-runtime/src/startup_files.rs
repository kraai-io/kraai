use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;

use kraai_execution_types::NushellStartup;
use nu_config::EnvAccess;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupFile {
    pub path: PathBuf,
    pub contents: Vec<u8>,
}

/// The runtime reads startup files once, so the host loads the same bytes that the bash-habits
/// rewrite parsed.
pub fn startup_files(
    startup: NushellStartup,
    environment: &BTreeMap<String, String>,
    isolated: bool,
) -> Result<Vec<StartupFile>, String> {
    if startup != NushellStartup::Inherit {
        return Ok(Vec::new());
    }
    let config_home = if isolated {
        let Some(base) = client_config_dir(environment) else {
            return Ok(Vec::new());
        };
        base.join("nushell")
    } else {
        let (dirs, _warnings) = nu_config::resolve_paths(
            &ScriptEnvironment(environment),
            &nu_config::CliOverrides::default(),
        )
        .map_err(|error| format!("unable to resolve startup paths: {error}"))?;
        dirs.config_home
    };
    let mut files = Vec::new();
    for path in [config_home.join("env.nu"), config_home.join("config.nu")] {
        let contents = kraai_io::fs::read_optional(&path).map_err(|error| {
            format!("unable to read startup file '{}': {error}", path.display())
        })?;
        if let Some(contents) = contents {
            files.push(StartupFile { path, contents });
        }
    }
    Ok(files)
}

fn client_config_dir(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    let absolute = |name: &str| {
        environment
            .iter()
            .find(|(key, _)| *key == name || cfg!(windows) && key.eq_ignore_ascii_case(name))
            .map(|(_, value)| PathBuf::from(value))
            .filter(|path| path.is_absolute())
    };
    if let Some(config) = absolute("XDG_CONFIG_HOME") {
        return Some(config);
    }
    if cfg!(windows) {
        return absolute("APPDATA")
            .or_else(|| absolute("USERPROFILE").map(|home| home.join("AppData/Roaming")));
    }
    let home = absolute("HOME")?;
    Some(home.join(if cfg!(target_os = "macos") {
        "Library/Application Support"
    } else {
        ".config"
    }))
}

struct ScriptEnvironment<'a>(&'a BTreeMap<String, String>);

impl EnvAccess for ScriptEnvironment<'_> {
    fn var_os(&self, name: &str) -> Option<OsString> {
        self.0.get(name).map(OsString::from)
    }

    fn config_dir(&self) -> Option<PathBuf> {
        nu_config::SystemEnv.config_dir()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        nu_config::SystemEnv.data_dir()
    }

    fn cache_dir(&self) -> Option<PathBuf> {
        nu_config::SystemEnv.cache_dir()
    }

    fn home_dir(&self) -> Option<PathBuf> {
        nu_config::SystemEnv.home_dir()
    }

    #[cfg(windows)]
    fn program_data_dir(&self) -> Option<PathBuf> {
        nu_config::SystemEnv.program_data_dir()
    }
}
