mod help;
mod line_input;
mod math_pi;
mod output;
mod report;
mod script;
mod sink;
mod startup;
mod statement_output;

use startup::load_startup_files;

use std::sync::Arc;

use kraai_commands::{CommandRegistry, CommandRegistryError};
use kraai_execution_types::NushellStartup;
use nu_protocol::engine::{EngineState, Stack, StateWorkingSet};

use crate::host_calls::DescriptorClient;
use crate::request::{HOST_PROTOCOL_VERSION, HostRequest};
use sink::OutputSink;

pub(crate) fn run_request(
    request: HostRequest,
    registry: &CommandRegistry,
    client: Arc<DescriptorClient>,
) -> Result<i32, HostError> {
    validate_request(&request)?;
    let sink = OutputSink::new(client, request.output_marker.clone()).map_err(|error| {
        HostError::Initialization(format!("unable to start the output flusher: {error}"))
    })?;
    std::env::set_current_dir(&request.workspace_root).map_err(|error| {
        HostError::Initialization(format!(
            "unable to enter workspace '{}': {error}",
            request.workspace_root.display()
        ))
    })?;

    let commands = registry
        .select(&request.active_commands)
        .map_err(HostError::Commands)?;
    let mut engine_state = build_engine(&request, commands, &sink)?;
    let mut stack = Stack::new();
    load_startup_files(&request, &mut engine_state, &mut stack)?;
    output::configure(&mut engine_state, &mut stack);
    engine_state.report_log = Default::default();
    let exit_code = script::evaluate(&sink, &mut engine_state, &mut stack, &request.source);
    std::mem::forget(stack);
    std::mem::forget(engine_state);
    Ok(exit_code)
}

fn validate_request(request: &HostRequest) -> Result<(), HostError> {
    if request.protocol_version != HOST_PROTOCOL_VERSION {
        return Err(HostError::ProtocolVersion {
            expected: HOST_PROTOCOL_VERSION,
            received: request.protocol_version,
        });
    }
    if !request.workspace_root.is_absolute() || !request.workspace_root.is_dir() {
        return Err(HostError::Initialization(format!(
            "workspace '{}' is not an existing absolute directory",
            request.workspace_root.display()
        )));
    }
    Ok(())
}

fn build_engine(
    request: &HostRequest,
    commands: Vec<Box<dyn nu_protocol::engine::Command>>,
    sink: &Arc<OutputSink>,
) -> Result<EngineState, HostError> {
    nu_command::tls::CRYPTO_PROVIDER.default();
    let mut engine_state = default_engine();
    configure_startup_paths(
        &mut engine_state,
        request.nushell_startup,
        &nu_config::SystemEnv,
    )?;
    engine_state.generate_nu_constant();
    nu_cli::gather_parent_env_vars(&mut engine_state, &request.workspace_root);
    for (name, value) in &request.deferred_environment {
        engine_state.add_env_var(
            name.clone(),
            nu_protocol::Value::string(value, nu_protocol::Span::unknown()),
        );
    }

    let mut working_set = StateWorkingSet::new(&engine_state);
    output::register(&mut working_set, sink)?;
    help::register(&mut working_set)?;
    line_input::register(&mut working_set)?;
    statement_output::register(&mut working_set, sink)?;
    for command in commands {
        let name = command.name().as_bytes();
        if working_set.find_decl(name).is_some() {
            return Err(HostError::CommandShadowsBuiltin(command.name().to_owned()));
        }
        working_set.add_decl(command);
    }
    let delta = working_set.render();
    engine_state
        .merge_delta(delta)
        .map_err(|error| HostError::Initialization(error.to_string()))?;
    Ok(engine_state)
}

pub(crate) fn default_engine() -> EngineState {
    let mut engine_state = nu_cli::add_cli_context(nu_cmd_extra::add_extra_command_context(
        nu_command::add_shell_command_context(nu_cmd_lang::create_default_context()),
    ));
    for (_, overlay) in &mut Arc::make_mut(&mut engine_state.scope).overlays {
        overlay.decls = std::mem::take(&mut overlay.decls)
            .into_iter()
            .filter(|(name, _)| !is_job_command(name))
            .collect();
    }
    let delta = {
        let mut working_set = StateWorkingSet::new(&engine_state);
        working_set.add_decl(Box::new(math_pi::MathPi));
        working_set.render()
    };
    if let Err(error) = engine_state.merge_delta(delta) {
        tracing::error!("unable to register Nushell commands: {error}");
    }
    engine_state
}

fn is_job_command(name: &[u8]) -> bool {
    name == b"job" || name.starts_with(b"job ")
}

fn configure_startup_paths(
    engine_state: &mut EngineState,
    startup: NushellStartup,
    environment: &impl nu_config::EnvAccess,
) -> Result<(), HostError> {
    match nu_config::resolve_paths(environment, &nu_config::CliOverrides::default()) {
        Ok((config_dirs, _warnings)) => engine_state.config_dirs = config_dirs,
        Err(error) if startup == NushellStartup::Inherit => {
            return Err(HostError::Initialization(format!(
                "unable to resolve startup paths: {error}"
            )));
        }
        Err(_) => {}
    }
    Ok(())
}

#[derive(Debug)]
pub enum HostError {
    ProtocolVersion { expected: u32, received: u32 },
    Initialization(String),
    Commands(CommandRegistryError),
    CommandShadowsBuiltin(String),
}

impl std::fmt::Display for HostError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProtocolVersion { expected, received } => write!(
                f,
                "unsupported host protocol version {received}; expected {expected}"
            ),
            Self::Initialization(message) => write!(f, "host initialization failed: {message}"),
            Self::Commands(error) => write!(f, "invalid active command set: {error}"),
            Self::CommandShadowsBuiltin(name) => {
                write!(f, "Kraai command '{name}' shadows a Nushell built-in")
            }
        }
    }
}

impl std::error::Error for HostError {}

#[cfg(test)]
mod tests;
