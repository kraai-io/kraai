mod bash_habits;
mod effects;
mod execution;
mod host;
mod host_calls;
mod images;
mod rendering;
pub mod request;
mod sandbox_hints;
mod startup_files;
mod std_library;
mod transport;
mod wire;
mod written_files;

pub use bash_habits::{BashRewrite, rewrite_bash_habits};
pub use effects::{RejectStateEffects, StateEffectHandler};
pub use execution::{
    LiveOutput, RuntimeError, ScriptExecutionPlan, ScriptExecutionResult, execute,
};
pub use images::{ImageAttachmentHandler, RejectImageAttachments};
pub use rendering::{OutputFiles, recover_output_file};
pub use startup_files::{StartupFile, startup_files};

#[doc(hidden)]
pub const INTERNAL_HOST_ARGUMENT: &str = "--kraai-internal-nushell-host";

#[doc(hidden)]
pub fn run_host_process() -> i32 {
    #[cfg(unix)]
    if let Some(arguments) = process_guard_arguments(std::env::args_os().skip(1)) {
        return kraai_sandbox::run_process_guard(arguments);
    }
    #[cfg(unix)]
    let parent = kraai_sandbox::parent_watch::Parent::current();
    let transport_path = match host_transport_path() {
        Ok(path) => path,
        Err(message) => {
            report_host_error(message);
            return 64;
        }
    };
    let transport = match transport::connect(&transport_path) {
        Ok(transport) => transport,
        Err(error) => {
            report_host_error(error);
            return 70;
        }
    };
    let (request, transport) = match wire::read_request(transport) {
        Ok(request) => request,
        Err(error) => {
            report_host_error(error);
            return 70;
        }
    };
    #[cfg(target_os = "linux")]
    if let Err(error) = match request.startup_restriction {
        request::StartupRestriction::None => Ok(()),
        request::StartupRestriction::Network => kraai_sandbox::restrict_network_after_startup(),
        request::StartupRestriction::HostIpc => kraai_sandbox::restrict_host_ipc_after_startup(),
    } {
        report_host_error(error);
        return 70;
    }
    #[cfg(unix)]
    if let Err(error) = parent.stop_when_it_exits() {
        report_host_error(format!("unable to watch the parent process: {error}"));
        return 70;
    }
    let host_client = std::sync::Arc::new(host_calls::DescriptorClient::from_transport(
        request.execution_id.clone(),
        request.event_secret,
        transport,
    ));
    let context = kraai_commands::CommandContext::new(
        host_client.clone(),
        host_client.clone(),
        host_client.clone(),
        host_client.clone(),
    );
    let registry = match kraai_commands::command_registry(context) {
        Ok(registry) => registry,
        Err(error) => {
            report_host_error(format!("invalid built-in command registry: {error}"));
            return 70;
        }
    };
    match host::run_request(request, &registry, host_client) {
        Ok(exit_code) => exit_code,
        Err(error) => {
            report_host_error(error);
            70
        }
    }
}

#[cfg(unix)]
fn process_guard_arguments(
    arguments: impl Iterator<Item = std::ffi::OsString>,
) -> Option<impl Iterator<Item = std::ffi::OsString>> {
    let mut arguments = arguments.peekable();
    if arguments
        .peek()
        .is_some_and(|argument| argument == INTERNAL_HOST_ARGUMENT)
    {
        arguments.next();
    }
    (arguments.next()? == kraai_sandbox::PROCESS_GUARD_ARGUMENT).then_some(arguments)
}

fn report_host_error(message: impl std::fmt::Display) {
    use std::io::Write;

    drop(writeln!(
        std::io::stderr().lock(),
        "kraai-nushell-host: {message}"
    ));
}

fn host_transport_path() -> Result<std::path::PathBuf, String> {
    host_transport_path_from(std::env::args_os().skip(1))
}

fn host_transport_path_from(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<std::path::PathBuf, String> {
    let mut flag = args
        .next()
        .ok_or_else(|| String::from("missing --transport argument"))?;
    if flag == INTERNAL_HOST_ARGUMENT {
        flag = args
            .next()
            .ok_or_else(|| String::from("missing --transport argument"))?;
    }
    if flag != "--transport" {
        return Err(String::from("expected --transport argument"));
    }
    let path = args
        .next()
        .ok_or_else(|| String::from("missing transport path"))?;
    if args.next().is_some() {
        return Err(String::from("unexpected host arguments"));
    }
    Ok(path.into())
}

#[cfg(test)]
mod tests;
