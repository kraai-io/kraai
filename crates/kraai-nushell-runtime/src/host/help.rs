use nu_engine::command_prelude::*;

use super::HostError;

const EXAMPLES: usize = 3;
const HELP_FLAG: &str = "-h, --help:";

pub(super) fn register(working_set: &mut StateWorkingSet<'_>) -> Result<(), HostError> {
    for name in ["help", "help commands"] {
        let id = working_set.find_decl(name.as_bytes()).ok_or_else(|| {
            HostError::Initialization(format!("Nushell {name} command is missing"))
        })?;
        let original = working_set.get_decl(id).clone_box();
        working_set.add_decl(Box::new(CompactHelp(original)));
    }
    Ok(())
}

#[derive(Clone)]
struct CompactHelp(Box<dyn Command>);

impl Command for CompactHelp {
    fn name(&self) -> &str {
        self.0.name()
    }

    fn signature(&self) -> Signature {
        self.0.signature()
    }

    fn description(&self) -> &str {
        self.0.description()
    }

    fn extra_description(&self) -> &str {
        self.0.extra_description()
    }

    fn run(
        &self,
        engine: &EngineState,
        stack: &mut Stack,
        call: &Call,
        input: PipelineData,
    ) -> Result<PipelineData, ShellError> {
        let output = self.0.run(engine, stack, call, input)?;
        if let PipelineData::Value(Value::String { val, .. }, metadata) = output {
            let help = Value::string(compact(&val), call.head);
            return Ok(PipelineData::value(help, metadata));
        }
        Ok(output)
    }
}

fn compact(help: &str) -> String {
    let mut kept = Vec::new();
    let mut examples = None;
    for paragraph in help.split("\n\n") {
        if paragraph.starts_with("Search terms:") || paragraph.starts_with("Command Type:") {
            continue;
        }
        if let Some(flags) = paragraph.strip_prefix("Flags:\n") {
            let flags: Vec<&str> = flags
                .lines()
                .filter(|line| !line.trim_start().starts_with(HELP_FLAG))
                .collect();
            if !flags.is_empty() {
                kept.push(format!("Flags:\n{}", flags.join("\n")));
            }
            continue;
        }
        if paragraph.starts_with("Examples:\n") {
            examples = Some(0_usize);
        }
        if let Some(count) = &mut examples
            && paragraph.contains("\n  > ")
        {
            *count = count.saturating_add(1);
            if *count > EXAMPLES {
                break;
            }
        }
        kept.push(paragraph.to_owned());
    }
    kept.join("\n\n")
}

#[cfg(test)]
mod tests;
