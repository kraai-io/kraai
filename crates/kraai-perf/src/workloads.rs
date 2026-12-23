use color_eyre::eyre::{Result, eyre};

use crate::benchmark::Workload;

crate::benchmark::register_workloads!(
    runtime,
    #[cfg(unix)]
    tui_startup,
    #[cfg(unix)]
    tui_typing_markdown,
    #[cfg(unix)]
    tui_typing_code,
    streaming,
    long_session,
    script_turn,
    persistence_append,
    persistence_read,
    nushell,
);

#[cfg(unix)]
mod typing;

pub(crate) fn find(name: &str) -> Result<Workload> {
    catalog()?
        .into_iter()
        .find(|workload| workload.name == name)
        .ok_or_else(|| eyre!("Unknown performance workload: {name}"))
}
