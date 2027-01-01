use nu_protocol::ParseError;
use nu_protocol::engine::{EngineState, StateWorkingSet};

/// Loading the library takes several milliseconds, so only scripts that use it pay for it.
pub(crate) fn is_missing(working_set: &StateWorkingSet<'_>) -> bool {
    working_set
        .parse_errors
        .iter()
        .any(|error| matches!(error, ParseError::ModuleNotFound(_, module) if contains(module)))
        && working_set.find_virtual_path("std").is_none()
}

pub(crate) fn contains(module: &str) -> bool {
    matches!(module.split(['/', '\\']).next(), Some("std" | "std-rfc"))
}

pub(crate) fn load(engine: &mut EngineState) -> Result<(), String> {
    nu_std::load_standard_library(engine)
        .map_err(|error| format!("unable to load the Nushell standard library: {error}"))
}
