use std::ops::ControlFlow;

use nu_protocol::ast::Block;
use nu_protocol::debugger::WithoutDebug;
use nu_protocol::engine::Redirection;
use nu_protocol::engine::{EngineState, Stack, StateWorkingSet};
use nu_protocol::{OutDest, PipelineData, ShellError};

use super::report;
use super::sink::OutputSink;
use crate::std_library;
use crate::written_files::{self, Loading};

pub(super) const SCRIPT_NAME: &str = "kraai-script.nu";

pub(super) fn evaluate(
    sink: &OutputSink,
    engine: &mut EngineState,
    stack: &mut Stack,
    source: &[u8],
) -> i32 {
    match evaluate_source(sink, engine, stack, source) {
        Ok(()) => 0,
        Err(error) => {
            if let ShellError::Exit { code, .. } = *error {
                return code;
            }
            report::shell_error(sink, stack, engine, &error);
            let code = error.exit_code().unwrap_or(1);
            stack.set_last_error(&error);
            code
        }
    }
}

fn evaluate_source(
    sink: &OutputSink,
    engine: &mut EngineState,
    stack: &mut Stack,
    source: &[u8],
) -> Result<(), Box<ShellError>> {
    let stderr = stack.pipe_stderr().cloned().map(Redirection::Pipe);
    let stack = &mut stack.push_redirection(Some(Redirection::Pipe(OutDest::Pipe)), stderr);
    let mut part = source.to_vec();
    loop {
        let rest = match prepare(sink, engine, &part)? {
            Prepared::Whole(statements) => {
                return run(sink, engine, stack, statements).map(|_| ());
            }
            Prepared::Split(offset) => part.split_off(offset),
        };
        let Prepared::Whole(statements) = prepare(sink, engine, &part)? else {
            return Err(Box::new(ShellError::NushellFailed {
                msg: "script part loads a file it writes".into(),
            }));
        };
        if run(sink, engine, stack, statements)?.is_break() {
            return Ok(());
        }
        engine.merge_env(stack)?;
        // Diagnostics for the rest keep their original line and column.
        for byte in &mut part {
            if *byte != b'\n' {
                *byte = b' ';
            }
        }
        part.extend(rest);
    }
}

enum Prepared {
    Whole(Vec<Block>),
    Split(usize),
}

fn prepare(
    sink: &OutputSink,
    engine: &mut EngineState,
    source: &[u8],
) -> Result<Prepared, Box<ShellError>> {
    let (blocks, delta) = {
        let mut working_set = StateWorkingSet::new(engine);
        let mut offset = working_set.next_span_start();
        let mut block = nu_parser::parse(&mut working_set, Some(SCRIPT_NAME), source, false);
        if std_library::is_missing(&working_set) {
            drop(working_set);
            std_library::load(engine).map_err(|msg| Box::new(ShellError::NushellFailed { msg }))?;
            working_set = StateWorkingSet::new(engine);
            offset = working_set.next_span_start();
            block = nu_parser::parse(&mut working_set, Some(SCRIPT_NAME), source, false);
        }
        let error = match written_files::loading(&working_set, &block, source, offset) {
            Loading::After(offset) => return Ok(Prepared::Split(offset)),
            Loading::Invalid(error) => Some(error),
            Loading::Now => working_set.parse_errors.first(),
        };
        if let Some(warning) = working_set.parse_warnings.first() {
            report::parse_warning(sink, &working_set, warning);
        }
        if let Some(error) = error {
            report::parse_error(sink, &working_set, error);
            return Err(Box::new(ShellError::Exit {
                code: 1,
                abort: false,
            }));
        }
        if let Some(error) = working_set.compile_errors.first() {
            report::compile_error(sink, &working_set, error);
            return Err(Box::new(ShellError::Exit {
                code: 1,
                abort: false,
            }));
        }
        let emit = super::statement_output::emit_decl(&working_set).ok_or_else(|| {
            Box::new(ShellError::NushellFailed {
                msg: "statement output command is missing".into(),
            })
        })?;
        let mut bodies = Vec::new();
        for pipeline in &block.pipelines {
            if let Some(body) = super::statement_output::do_body(&working_set, pipeline)
                && !bodies.contains(&body)
            {
                bodies.push(body);
                super::statement_output::emit_body_statements(&mut working_set, body, emit);
            }
        }
        let mut template = (*block).clone();
        let pipelines = std::mem::take(&mut template.pipelines);
        template.ir_block = None;
        let mut blocks = Vec::with_capacity(pipelines.len());
        for pipeline in pipelines {
            let mut statement = template.clone();
            statement.pipelines.push(pipeline);
            match nu_engine::compile(&working_set, &statement) {
                Ok(mut ir) => {
                    super::statement_output::emit_drained_statements(
                        &working_set,
                        &statement,
                        &mut ir,
                        emit,
                    );
                    statement.ir_block = Some(ir);
                }
                Err(error) => {
                    report::compile_error(sink, &working_set, &error);
                    return Err(Box::new(ShellError::Exit {
                        code: 1,
                        abort: false,
                    }));
                }
            }
            blocks.push(statement);
        }
        (blocks, working_set.render())
    };
    engine.merge_delta(delta)?;
    Ok(Prepared::Whole(blocks))
}

fn run(
    sink: &OutputSink,
    engine: &mut EngineState,
    stack: &mut Stack,
    statements: Vec<Block>,
) -> Result<ControlFlow<()>, Box<ShellError>> {
    for block in statements {
        let pipeline =
            nu_engine::eval_block::<WithoutDebug>(engine, stack, &block, PipelineData::empty())?;
        engine.merge_deletions(stack);
        super::output::emit(sink, engine, stack, pipeline.body)?;
        if nu_experimental::PIPE_FAIL.get() {
            nu_protocol::process::check_exit_status_future(pipeline.exit)?;
        }
        if pipeline.early_return {
            return Ok(ControlFlow::Break(()));
        }
    }
    Ok(ControlFlow::Continue(()))
}
