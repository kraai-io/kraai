use color_eyre::eyre::Result;
use tempfile::TempDir;

pub(crate) mod conversation;
pub(crate) mod history;
pub(crate) mod model;
mod resources;
pub(crate) mod runtime;
pub(crate) mod terminal;
pub(crate) mod text;

pub(crate) use resources::resources;

pub(crate) fn directory() -> Result<TempDir> {
    Ok(tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?)
}
