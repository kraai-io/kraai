use std::ops::ControlFlow;
use std::path::Path;

use nu_parser::{TokenContents, lex};
use nu_protocol::ast::{Block, Expr, Expression, Pipeline, Traverse};
use nu_protocol::engine::StateWorkingSet;
use nu_protocol::{ParseError, Span};

const LOADERS: [&str; 5] = ["source", "source-env", "use", "overlay use", "run"];

pub(crate) enum Loading<'a> {
    Now,
    After(usize),
    Invalid(&'a ParseError),
}

/// Nushell loads files while parsing, before any statement has run, so a script that writes a
/// file and then loads it has to be parsed in two parts, split at the returned offset.
pub(crate) fn loading<'a>(
    working_set: &'a StateWorkingSet<'_>,
    block: &Block,
    source: &[u8],
    offset: usize,
) -> Loading<'a> {
    let missing: Vec<(Span, &str)> = working_set
        .parse_errors
        .iter()
        .filter_map(missing_file)
        .collect();
    let loaded = working_set
        .files()
        .rev()
        .take(working_set.delta.num_files())
        .filter(|file| file.covered_span.start != offset)
        .map(|file| file.name.as_ref());
    let names: Vec<&str> = loaded
        .chain(missing.iter().map(|(_, name)| *name))
        .filter_map(|name| Path::new(name).file_name()?.to_str())
        .collect();
    let split = block.pipelines.iter().find_map(|pipeline| {
        let span = pipeline_span(pipeline)?;
        if !is_loader(working_set, pipeline)
            && !missing.iter().any(|(file, _)| span.contains_span(*file))
        {
            return None;
        }
        let start = span.start.checked_sub(offset)?;
        mentions(source.get(..start)?, &names).then_some(start)
    });
    let Some(split) = split else {
        return Loading::Now;
    };
    let script = Span::new(offset, offset.saturating_add(source.len()));
    let invalid = working_set.parse_errors.iter().find(|error| {
        let span = error.span();
        script.contains_span(span)
            && (is_unbalanced(error) || span.start < offset.saturating_add(split))
    });
    invalid.map_or(Loading::After(split), Loading::Invalid)
}

pub(crate) fn missing_file(error: &ParseError) -> Option<(Span, &str)> {
    if let ParseError::SourcedFileNotFound(name, span) | ParseError::ModuleNotFound(span, name) =
        error
    {
        Some((*span, name))
    } else {
        None
    }
}

fn is_unbalanced(error: &ParseError) -> bool {
    matches!(
        error,
        ParseError::Unclosed(..) | ParseError::Unbalanced(..) | ParseError::UnexpectedEof(..)
    )
}

fn pipeline_span(pipeline: &Pipeline) -> Option<Span> {
    let first = pipeline.elements.first()?.expr.span;
    let last = pipeline.elements.last()?.expr.span;
    Some(Span::new(first.start, last.end.max(first.end)))
}

fn is_loader(working_set: &StateWorkingSet<'_>, pipeline: &Pipeline) -> bool {
    let loader = |expression: &Expression| {
        if let Expr::Call(call) = &expression.expr
            && LOADERS.contains(&working_set.get_decl(call.decl_id).name())
        {
            return ControlFlow::Break(Some(()));
        }
        ControlFlow::Continue(())
    };
    pipeline
        .elements
        .iter()
        .any(|element| element.expr.find_map(working_set, &loader).is_some())
}

/// Whether the code names one of the files, ignoring comments.
fn mentions(source: &[u8], names: &[&str]) -> bool {
    let (tokens, _) = lex(source, 0, &[], &[], false);
    tokens.iter().any(|token| {
        let bytes = source
            .get(token.span.start..token.span.end)
            .unwrap_or_default();
        if token.contents == TokenContents::Comment {
            return false;
        }
        if let [b'{', inner @ .., b'}'] | [b'(', inner @ .., b')'] | [b'[', inner @ .., b']'] =
            bytes
        {
            return mentions(inner, names);
        }
        let text = String::from_utf8_lossy(bytes);
        names.iter().any(|name| text.contains(name))
    })
}
