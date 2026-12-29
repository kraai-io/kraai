use std::mem::DropGuard;
use std::sync::atomic::Ordering;

use nu_protocol::debugger::WithoutDebug;
use nu_protocol::engine::{EngineState, Stack, StateWorkingSet};
use nu_protocol::report_error::{SUPPRESS_REPORTING, format_cli_error};
use nu_protocol::{PipelineData, ShellError, Span};

use super::HostError;
use crate::request::HostRequest;
use crate::std_library;

pub(super) fn load_startup_files(
    request: &HostRequest,
    engine_state: &mut EngineState,
    stack: &mut Stack,
) -> Result<(), HostError> {
    if request.startup_files.is_empty() {
        return Ok(());
    }
    let _reporting = DropGuard::new(
        SUPPRESS_REPORTING.swap(true, Ordering::Relaxed),
        |previous| SUPPRESS_REPORTING.store(previous, Ordering::Relaxed),
    );
    for file in &request.startup_files {
        let previous_file = engine_state.file.replace(file.path.clone());
        let result = evaluate_startup(
            engine_state,
            stack,
            &file.contents,
            &file.path.to_string_lossy(),
        );
        engine_state.file = previous_file;
        result.map_err(|diagnostic| {
            HostError::Initialization(format!(
                "startup file '{}' failed; script was not executed\n{diagnostic}",
                file.path.display()
            ))
        })?;
    }
    Ok(())
}

fn evaluate_startup(
    engine_state: &mut EngineState,
    stack: &mut Stack,
    contents: &[u8],
    filename: &str,
) -> Result<(), String> {
    let (block, delta) = {
        let mut working_set = StateWorkingSet::new(engine_state);
        let mut block = nu_parser::parse(&mut working_set, Some(filename), contents, false);
        if std_library::is_missing(&working_set) {
            drop(working_set);
            std_library::load(engine_state)?;
            working_set = StateWorkingSet::new(engine_state);
            block = nu_parser::parse(&mut working_set, Some(filename), contents, false);
        }
        if let Some(error) = working_set.parse_errors.first() {
            return Err(format_cli_error(Some(stack), &working_set, error, None));
        }
        if let Some(error) = working_set.compile_errors.first() {
            return Err(format_cli_error(Some(stack), &working_set, error, None));
        }
        (block, working_set.render())
    };
    let result = (|| -> Result<(), Box<ShellError>> {
        engine_state.merge_delta(delta)?;
        let pipeline = nu_engine::eval_block::<WithoutDebug>(
            engine_state,
            stack,
            &block,
            PipelineData::empty(),
        )?;
        engine_state.merge_deletions(stack);
        let no_newline = matches!(&pipeline.body, PipelineData::ByteStream(..));
        pipeline
            .body
            .print_table(engine_state, stack, no_newline, false)?;
        nu_protocol::process::check_exit_status_future(pipeline.exit)?;
        engine_state.merge_env(stack)?;
        stack.set_last_exit_code(0, Span::unknown());
        Ok(())
    })();
    result.map_err(|error| {
        format_cli_error(
            Some(stack),
            &StateWorkingSet::new(engine_state),
            error.as_ref(),
            None,
        )
    })
}
