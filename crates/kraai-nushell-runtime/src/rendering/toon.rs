use std::fmt::Write;

use super::OutputValue;

const INLINE_ARRAY_LIMIT: usize = 100;
const INDENT: &str = "  ";

pub(crate) fn render(value: &OutputValue) -> String {
    let mut out = String::new();
    match value {
        OutputValue::Record(fields) if fields.is_empty() => out.push_str("{}"),
        OutputValue::Record(fields) => record(&mut out, fields, 0),
        OutputValue::List(items) => array(&mut out, None, items, 0),
        value @ (OutputValue::Nothing
        | OutputValue::Bool(_)
        | OutputValue::Int(_)
        | OutputValue::Float(_)
        | OutputValue::Text(_)
        | OutputValue::Literal(_)
        | OutputValue::Binary(_)) => primitive(&mut out, value),
    }
    out
}

fn record(out: &mut String, fields: &[(String, OutputValue)], depth: usize) {
    for (index, (name, value)) in fields.iter().enumerate() {
        if index != 0 {
            out.push('\n');
        }
        indent(out, depth);
        match value {
            OutputValue::Record(nested) => {
                key(out, name);
                out.push(':');
                if !nested.is_empty() {
                    out.push('\n');
                    record(out, nested, depth + 1);
                }
            }
            OutputValue::List(items) => array(out, Some(name), items, depth),
            value @ (OutputValue::Nothing
            | OutputValue::Bool(_)
            | OutputValue::Int(_)
            | OutputValue::Float(_)
            | OutputValue::Text(_)
            | OutputValue::Literal(_)
            | OutputValue::Binary(_)) => {
                key(out, name);
                out.push_str(": ");
                primitive(out, value);
            }
        }
    }
}

fn array(out: &mut String, name: Option<&str>, items: &[OutputValue], depth: usize) {
    let mut shape = Shape::default();
    for item in items {
        shape.push(item);
    }
    let form = shape.form();
    header(
        out,
        name,
        u64::try_from(items.len()).unwrap_or(u64::MAX),
        &form,
    );
    for item in items {
        row(out, item, &form, depth);
    }
}

#[derive(Default)]
pub(crate) struct Shape {
    started: bool,
    primitive: bool,
    inline: Option<String>,
    columns: Option<Vec<String>>,
}

pub(crate) enum Form {
    Empty,
    Inline(String),
    Table(Vec<String>),
    List,
}

impl Shape {
    pub(crate) fn push(&mut self, item: &OutputValue) {
        if !self.started {
            self.started = true;
            self.primitive = true;
            self.inline = Some(String::new());
            self.columns = if let OutputValue::Record(fields) = item
                && !fields.is_empty()
                && fields.iter().all(|(_, value)| is_primitive(value))
            {
                Some(fields.iter().map(|(name, _)| name.clone()).collect())
            } else {
                None
            };
        } else if let Some(columns) = &self.columns
            && !matches!(item, OutputValue::Record(fields)
            if fields.len() == columns.len()
                && fields.iter().zip(columns).all(|((name, value), column)| {
                    name == column && is_primitive(value)
                }))
        {
            self.columns = None;
        }
        self.primitive &= is_primitive(item);
        if !self.primitive {
            self.inline = None;
        }
        if let Some(inline) = &mut self.inline {
            if !inline.is_empty() {
                inline.push(',');
            }
            primitive(inline, item);
            if inline.contains('\n') || inline.len() > INLINE_ARRAY_LIMIT {
                self.inline = None;
            }
        }
    }

    pub(crate) fn form(self) -> Form {
        match (self.started, self.primitive, self.inline, self.columns) {
            (false, ..) => Form::Empty,
            (true, true, Some(inline), _) => Form::Inline(inline),
            (true, false, _, Some(columns)) => Form::Table(columns),
            _ => Form::List,
        }
    }
}

pub(crate) fn header(out: &mut String, name: Option<&str>, len: u64, form: &Form) {
    if let Some(name) = name {
        key(out, name);
    }
    let _ = write!(out, "[{len}]");
    match form {
        Form::Empty | Form::List => out.push(':'),
        Form::Inline(inline) => {
            out.push_str(": ");
            out.push_str(inline);
        }
        Form::Table(columns) => {
            out.push('{');
            for (index, column) in columns.iter().enumerate() {
                if index != 0 {
                    out.push(',');
                }
                key(out, column);
            }
            out.push_str("}:");
        }
    }
}

pub(crate) fn row(out: &mut String, item: &OutputValue, form: &Form, depth: usize) {
    match form {
        Form::Empty | Form::Inline(_) => {}
        Form::Table(_) => {
            out.push('\n');
            indent(out, depth + 1);
            if let OutputValue::Record(fields) = item {
                for (index, (_, value)) in fields.iter().enumerate() {
                    if index != 0 {
                        out.push(',');
                    }
                    primitive(out, value);
                }
            }
        }
        Form::List => {
            out.push('\n');
            list_item(out, item, depth + 1);
        }
    }
}

pub(crate) fn notice(out: &mut String, text: &str, depth: usize) {
    out.push('\n');
    indent(out, depth + 1);
    out.push_str(text);
}

fn list_item(out: &mut String, item: &OutputValue, depth: usize) {
    let mut nested = String::new();
    match item {
        OutputValue::Record(fields) if fields.is_empty() => {}
        OutputValue::Record(fields) => record(&mut nested, fields, depth + 1),
        OutputValue::List(items) => {
            indent(&mut nested, depth + 1);
            array(&mut nested, None, items, depth + 1);
        }
        value @ (OutputValue::Nothing
        | OutputValue::Bool(_)
        | OutputValue::Int(_)
        | OutputValue::Float(_)
        | OutputValue::Text(_)
        | OutputValue::Literal(_)
        | OutputValue::Binary(_)) => {
            indent(&mut nested, depth + 1);
            primitive(&mut nested, value);
        }
    }
    indent(out, depth);
    out.push('-');
    if let Some(rest) = nested.get(INDENT.len() * (depth + 1)..) {
        out.push(' ');
        out.push_str(rest);
    }
}

fn is_primitive(value: &OutputValue) -> bool {
    !matches!(value, OutputValue::List(_) | OutputValue::Record(_))
}

fn primitive(out: &mut String, value: &OutputValue) {
    match value {
        OutputValue::Nothing => out.push_str("null"),
        OutputValue::Bool(value) => {
            let _ = write!(out, "{value}");
        }
        OutputValue::Int(value) => {
            let _ = write!(out, "{value}");
        }
        OutputValue::Float(value) if value.is_finite() => {
            let _ = write!(out, "{value}");
        }
        OutputValue::Float(_) => out.push_str("null"),
        OutputValue::Text(text) => string(out, text),
        OutputValue::Literal(text) if text.contains([',', '"', '\\', '\n', '\r']) => {
            quoted(out, text);
        }
        OutputValue::Literal(text) => out.push_str(text),
        OutputValue::Binary(bytes) if bytes.len() <= 32 => {
            out.push_str("0x[");
            for (index, byte) in bytes.iter().enumerate() {
                if index != 0 {
                    out.push(' ');
                }
                let _ = write!(out, "{byte:02x}");
            }
            out.push(']');
        }
        OutputValue::Binary(bytes) => {
            let _ = write!(out, "<binary {} bytes>", bytes.len());
        }
        OutputValue::List(_) | OutputValue::Record(_) => {}
    }
}

fn string(out: &mut String, text: &str) {
    if needs_quotes(text) {
        quoted(out, text);
    } else {
        out.push_str(text);
    }
}

fn needs_quotes(text: &str) -> bool {
    text.is_empty()
        || text.trim() != text
        || matches!(text, "true" | "false" | "null")
        || text.starts_with('-')
        || looks_numeric(text)
        || text.chars().any(|character| {
            matches!(character, ',' | ':' | '"' | '\\' | '[' | ']' | '{' | '}')
                || character.is_control()
        })
}

fn looks_numeric(text: &str) -> bool {
    text.parse::<f64>().is_ok()
        || (text.len() > 1
            && text.starts_with('0')
            && text.bytes().all(|byte| byte.is_ascii_digit()))
}

fn key(out: &mut String, name: &str) {
    let mut characters = name.chars();
    let bare = characters
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '.'));
    if bare {
        out.push_str(name);
    } else {
        quoted(out, name);
    }
}

fn quoted(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            character if character.is_control() => {
                let _ = write!(out, "\\u{:04x}", u32::from(character));
            }
            character => out.push(character),
        }
    }
    out.push('"');
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str(INDENT);
    }
}

#[cfg(test)]
mod tests;
