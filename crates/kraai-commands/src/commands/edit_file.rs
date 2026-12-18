use crate::CommandMetadata;

pub const METADATA: CommandMetadata = command_metadata! {
    id: "kraai-edit-file";
    description: "Atomically replace complete line ranges using an array of edits. Ranges are 1-based, inclusive, nonoverlapping, and refer to the original file. old_text must match exactly, including line endings but excluding line-number prefixes. new_text is verbatim: supply every newline (\\n or \\r\\n in double-quoted strings); empty text deletes the range. --create requires a new path. --overwrite writes the whole file, creating or replacing it; prefer it to edits when most of a file changes.";
    signature_help: "kraai-edit-file <path> <edits?> [--create | --overwrite] [--contents <text>] -> record<success: bool, path: string, operation: string, warning?: string>";
    services: [StateEffects];
    examples: [
        {
            description: "Batch replacements and deletions",
            script: "kraai-edit-file settings.conf [\n    {start_line: 1, end_line: 1, old_text: \"enabled = false\\n\", new_text: r###'enabled = true\n'###}\n    {start_line: 3, end_line: 3, old_text: \"obsolete = true\\n\", new_text: ''}\n]",
            setup: "settings.conf: \"enabled = false\\nretries = 1\\nobsolete = true\\n\"",
            outcome: "settings.conf: \"enabled = true\\nretries = 1\\n\"",
        },
        {
            description: "Write a whole file",
            script: "kraai-edit-file notes.md --overwrite --contents r###'# Notes\nfresh start\n'###",
            setup: "notes.md: \"old draft\\n\"",
            outcome: "notes.md: \"# Notes\\nfresh start\\n\"",
        },
    ];
};

#[cfg(feature = "nushell")]
pub use command::EditFileCommand;

#[cfg(feature = "nushell")]
mod command {
    use std::path::Path;

    use kraai_execution_types::OpenedFilesOperation;
    use kraai_workspace_fs::{
        ExactTextEdit, Overwrite, create_text_file, edit_text_file, overwrite_text_file,
        validate_text_file,
    };
    use nu_engine::CallExt;
    use nu_protocol::{
        Category, IntoPipelineData, ShellError, Signature, Span, SyntaxShape, Type, Value, record,
    };

    use crate::{command_error, declare_kraai_command};

    declare_kraai_command! {
        pub struct EditFileCommand;
        metadata: super::METADATA;
        signature: Signature::build(Self::METADATA.name)
            .required("path", SyntaxShape::String, "Text file path to edit or create.")
            .optional(
                "edits",
                SyntaxShape::List(Box::new(SyntaxShape::Any)),
                "Exact edit records with start_line, end_line, old_text, and new_text fields.",
            )
            .switch("create", "Create a new file instead of editing an existing file.", None)
            .switch(
                "overwrite",
                "Write the whole file, creating it or replacing its contents.",
                None,
            )
            .named(
                "contents",
                SyntaxShape::String,
                "Complete contents for --create or --overwrite; invalid for normal edits.",
                None,
            )
            .input_output_types(vec![(Type::Nothing, Type::Record(Default::default()))])
            .category(Category::Experimental);
        run: |context, engine_state, stack, call, _input| {
            let path: String = call.req(engine_state, stack, 0)?;
            let edits: Option<Value> = call.opt(engine_state, stack, 1)?;
            let create = call.has_flag(engine_state, stack, "create")?;
            let overwrite = call.has_flag(engine_state, stack, "overwrite")?;
            let contents: Option<String> = call.get_flag(engine_state, stack, "contents")?;
            let cwd = engine_state.cwd(Some(stack))?;
            let path = Path::new(&path);

            let (written, operation) = match (create, overwrite) {
                (true, true) => {
                    return Err(command_error(
                        "Invalid write arguments",
                        "use either --create or --overwrite, not both",
                        call.head,
                    ));
                }
                (false, false) => {
                    if contents.is_some() {
                        return Err(command_error(
                            "Invalid edit arguments",
                            "--contents may only be used with --create or --overwrite",
                            call.head,
                        ));
                    }
                    let edits = edits.ok_or_else(|| {
                        command_error(
                            "Missing edits",
                            "normal edits require a list of exact edit records",
                            call.head,
                        )
                    })?;
                    let edits = parse_edits(&edits, call.head)?;
                    let written = edit_text_file(cwd.as_ref(), path, &edits).map_err(|error| {
                        if let Ok(path) = validate_text_file(cwd.as_ref(), path) {
                            let failed = OpenedFilesOperation::FailEdit.into_delta(path.to_string_lossy());
                            let _ = context.state_effects().apply(Self::METADATA.id, vec![failed]);
                        }
                        command_error("Unable to edit file", error.to_string(), call.head)
                    })?;
                    (written, "edited")
                }
                (create, _) => {
                    let flag = if create { "--create" } else { "--overwrite" };
                    if edits.is_some() {
                        return Err(command_error(
                            "Invalid write arguments",
                            format!("{flag} requires the edits argument to be omitted"),
                            call.head,
                        ));
                    }
                    let contents = contents.ok_or_else(|| {
                        command_error(
                            "Missing file contents",
                            format!("{flag} requires --contents"),
                            call.head,
                        )
                    })?;
                    if create {
                        let written = create_text_file(cwd.as_ref(), path, &contents)
                            .map_err(|error| command_error("Unable to create file", error.to_string(), call.head))?;
                        (written, "created")
                    } else {
                        let (written, outcome) = overwrite_text_file(cwd.as_ref(), path, &contents)
                            .map_err(|error| command_error("Unable to write file", error.to_string(), call.head))?;
                        let operation = match outcome {
                            Overwrite::Created => "created",
                            Overwrite::Replaced => "replaced",
                        };
                        (written, operation)
                    }
                }
            };

            let edited = OpenedFilesOperation::edit_delta(
                written.path.to_string_lossy(),
                written.previous.clone(),
                written.digest.clone(),
            );
            let _ = context.state_effects().apply(Self::METADATA.id, vec![edited]);
            let mut result = record! {
                "success" => Value::bool(true, call.head),
                "path" => Value::string(written.path.to_string_lossy(), call.head),
                "operation" => Value::string(operation, call.head),
            };
            if let Some(error) = written.unsynced {
                result.push(
                    "warning",
                    Value::string(
                        format!("the file was written, but syncing its directory failed, so the change may not survive a crash: {error}"),
                        call.head,
                    ),
                );
            }
            Ok(Value::record(result, call.head).into_pipeline_data())
        }
    }

    #[expect(
        clippy::result_large_err,
        reason = "native Nushell command helpers preserve ShellError diagnostics"
    )]
    fn parse_edits(value: &Value, span: Span) -> Result<Vec<ExactTextEdit>, ShellError> {
        let values = value.as_list()?;
        if values.is_empty() {
            return Err(command_error(
                "Missing edits",
                "at least one exact edit record is required",
                span,
            ));
        }
        values
            .iter()
            .enumerate()
            .map(|(index, value)| parse_edit(value, index, span))
            .collect()
    }

    #[expect(
        clippy::result_large_err,
        reason = "native Nushell command helpers preserve ShellError diagnostics"
    )]
    fn parse_edit(value: &Value, index: usize, span: Span) -> Result<ExactTextEdit, ShellError> {
        let record = value.as_record()?;
        let edit_number = index.saturating_add(1);
        if record.len() != 4 {
            return Err(command_error(
                "Invalid edit record",
                format!(
                    "edit {edit_number} must contain exactly start_line, end_line, old_text, and new_text"
                ),
                span,
            ));
        }
        let field = |name: &str| {
            record.get(name).ok_or_else(|| {
                command_error(
                    "Missing edit field",
                    format!("edit {edit_number} is missing {name}"),
                    span,
                )
            })
        };
        let start_line = positive_line(field("start_line")?, "start_line", edit_number, span)?;
        let end_line = positive_line(field("end_line")?, "end_line", edit_number, span)?;
        let old_text = field("old_text")?.as_str()?.to_owned();
        let new_text = field("new_text")?.as_str()?.to_owned();
        Ok(ExactTextEdit {
            start_line,
            end_line,
            old_text,
            new_text,
        })
    }

    #[expect(
        clippy::result_large_err,
        reason = "native Nushell command helpers preserve ShellError diagnostics"
    )]
    fn positive_line(
        value: &Value,
        name: &str,
        edit_number: usize,
        span: Span,
    ) -> Result<u32, ShellError> {
        let value = value.as_int()?;
        u32::try_from(value)
            .ok()
            .filter(|line| *line > 0)
            .ok_or_else(|| {
                command_error(
                    "Invalid edit line",
                    format!("edit {edit_number} field {name} must be a positive 32-bit integer"),
                    span,
                )
            })
    }
}
