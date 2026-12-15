use std::cmp::Ordering;

use crate::error::{Error, Pos};
use crate::ops::overflow;
use crate::value::Value;

const MAX_RANGE: i64 = 10_000_000;

type BuiltinFn = fn(&mut String, &[Value], Pos) -> Result<Value, Error>;

pub struct Builtin {
    pub name: &'static str,
    pub arity: Arity,
    pub run: BuiltinFn,
}

#[derive(Clone, Copy)]
pub enum Arity {
    Exact(usize),
    Between(usize, usize),
    AtLeast(usize),
}

impl Builtin {
    pub fn check_arity(&self, count: usize, pos: Pos) -> Result<(), Error> {
        let (accepted, expected) = match self.arity {
            Arity::Exact(n) => (count == n, plural(n, "argument")),
            Arity::Between(min, max) => (
                (min..=max).contains(&count),
                format!("{min} to {max} arguments"),
            ),
            Arity::AtLeast(min) => (
                count >= min,
                format!("at least {}", plural(min, "argument")),
            ),
        };
        if accepted {
            Ok(())
        } else {
            Err(Error::runtime(
                pos,
                format!("`{}` expects {expected}, got {count}", self.name),
            ))
        }
    }
}

pub fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

pub static BUILTINS: &[Builtin] = &[
    Builtin {
        name: "print",
        arity: Arity::AtLeast(0),
        run: print,
    },
    Builtin {
        name: "len",
        arity: Arity::Exact(1),
        run: len,
    },
    Builtin {
        name: "push",
        arity: Arity::Exact(2),
        run: push,
    },
    Builtin {
        name: "pop",
        arity: Arity::Exact(1),
        run: pop,
    },
    Builtin {
        name: "str",
        arity: Arity::Exact(1),
        run: to_str,
    },
    Builtin {
        name: "int",
        arity: Arity::Exact(1),
        run: to_int,
    },
    Builtin {
        name: "type",
        arity: Arity::Exact(1),
        run: type_of,
    },
    Builtin {
        name: "range",
        arity: Arity::Between(1, 2),
        run: range,
    },
    Builtin {
        name: "join",
        arity: Arity::Exact(2),
        run: join,
    },
    Builtin {
        name: "split",
        arity: Arity::Exact(2),
        run: split,
    },
    Builtin {
        name: "contains",
        arity: Arity::Exact(2),
        run: contains,
    },
    Builtin {
        name: "sort",
        arity: Arity::Exact(1),
        run: sort,
    },
    Builtin {
        name: "abs",
        arity: Arity::Exact(1),
        run: abs,
    },
    Builtin {
        name: "min",
        arity: Arity::AtLeast(1),
        run: min,
    },
    Builtin {
        name: "max",
        arity: Arity::AtLeast(1),
        run: max,
    },
    Builtin {
        name: "assert",
        arity: Arity::Between(1, 2),
        run: assert,
    },
];

fn type_error(name: &str, expected: &str, found: &Value, pos: Pos) -> Error {
    Error::runtime(
        pos,
        format!("`{name}` expects {expected}, found {}", found.type_name()),
    )
}

fn print(output: &mut String, args: &[Value], _pos: Pos) -> Result<Value, Error> {
    let line = args
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join(" ");
    output.push_str(&line);
    output.push('\n');
    Ok(Value::Nil)
}

fn len(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let length = match &args[0] {
        Value::List(items) => items.borrow().len(),
        Value::Str(text) => text.chars().count(),
        other => return Err(type_error("len", "a list or str", other, pos)),
    };
    Ok(Value::Int(length as i64))
}

fn push(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let Value::List(items) = &args[0] else {
        return Err(type_error("push", "a list", &args[0], pos));
    };
    items.borrow_mut().push(args[1].clone());
    Ok(Value::Nil)
}

fn pop(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let Value::List(items) = &args[0] else {
        return Err(type_error("pop", "a list", &args[0], pos));
    };
    items
        .borrow_mut()
        .pop()
        .ok_or_else(|| Error::runtime(pos, "`pop` on an empty list"))
}

fn to_str(_: &mut String, args: &[Value], _pos: Pos) -> Result<Value, Error> {
    Ok(Value::str(args[0].to_string()))
}

fn to_int(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    match &args[0] {
        Value::Int(value) => Ok(Value::Int(*value)),
        Value::Str(text) => text
            .parse()
            .map(Value::Int)
            .map_err(|_| Error::runtime(pos, format!("`int` cannot parse {:?}", text.as_ref()))),
        other => Err(type_error("int", "an int or str", other, pos)),
    }
}

fn type_of(_: &mut String, args: &[Value], _pos: Pos) -> Result<Value, Error> {
    Ok(Value::str(args[0].type_name()))
}

fn int_arg(name: &str, value: &Value, pos: Pos) -> Result<i64, Error> {
    match value {
        Value::Int(value) => Ok(*value),
        other => Err(type_error(name, "int arguments", other, pos)),
    }
}

fn range(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let (start, end) = match args {
        [end] => (0, int_arg("range", end, pos)?),
        [start, end] => (int_arg("range", start, pos)?, int_arg("range", end, pos)?),
        _ => unreachable!("arity is checked before the call"),
    };
    if end.saturating_sub(start) > MAX_RANGE {
        return Err(Error::runtime(pos, "`range` is too large"));
    }
    Ok(Value::list((start..end).map(Value::Int).collect()))
}

fn join(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let Value::List(items) = &args[0] else {
        return Err(type_error("join", "a list", &args[0], pos));
    };
    let Value::Str(separator) = &args[1] else {
        return Err(type_error("join", "a str separator", &args[1], pos));
    };
    let mut parts = Vec::new();
    for item in items.borrow().iter() {
        match item {
            Value::Str(text) => parts.push(text.to_string()),
            other => return Err(type_error("join", "a list of str", other, pos)),
        }
    }
    Ok(Value::str(parts.join(separator)))
}

fn split(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let (Value::Str(text), Value::Str(separator)) = (&args[0], &args[1]) else {
        let found = if matches!(args[0], Value::Str(_)) {
            &args[1]
        } else {
            &args[0]
        };
        return Err(type_error("split", "str arguments", found, pos));
    };
    if separator.is_empty() {
        return Err(Error::runtime(pos, "`split` separator must not be empty"));
    }
    Ok(Value::list(
        text.split(separator.as_ref()).map(Value::str).collect(),
    ))
}

fn contains(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    match (&args[0], &args[1]) {
        (Value::List(items), needle) => Ok(Value::Bool(
            items.borrow().iter().any(|item| item.equals(needle)),
        )),
        (Value::Str(text), Value::Str(needle)) => Ok(Value::Bool(text.contains(needle.as_ref()))),
        (Value::Str(_), other) => Err(type_error("contains", "a str to search for", other, pos)),
        (other, _) => Err(type_error("contains", "a list or str", other, pos)),
    }
}

fn sort(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let Value::List(items) = &args[0] else {
        return Err(type_error("sort", "a list", &args[0], pos));
    };
    let mut items = items.borrow_mut();
    if let [first, rest @ ..] = items.as_slice()
        && let Some(other) = rest.iter().find(|item| !comparable(first, item))
    {
        return Err(Error::runtime(
            pos,
            format!(
                "`sort` cannot compare {} and {}",
                first.type_name(),
                other.type_name()
            ),
        ));
    }
    items.sort_by(|a, b| match (a, b) {
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Str(a), Value::Str(b)) => a.cmp(b),
        _ => unreachable!("sort checks that every pair is comparable"),
    });
    Ok(Value::Nil)
}

fn comparable(a: &Value, b: &Value) -> bool {
    matches!(
        (a, b),
        (Value::Int(_), Value::Int(_)) | (Value::Str(_), Value::Str(_))
    )
}

fn abs(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    let value = int_arg("abs", &args[0], pos)?;
    value
        .checked_abs()
        .map(Value::Int)
        .ok_or_else(|| overflow(pos))
}

fn min(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    extreme("min", args, pos, Ordering::Less)
}

fn max(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    extreme("max", args, pos, Ordering::Greater)
}

fn extreme(name: &str, args: &[Value], pos: Pos, wanted: Ordering) -> Result<Value, Error> {
    let mut best = int_arg(name, &args[0], pos)?;
    for arg in &args[1..] {
        let value = int_arg(name, arg, pos)?;
        if value.cmp(&best) == wanted {
            best = value;
        }
    }
    Ok(Value::Int(best))
}

fn assert(_: &mut String, args: &[Value], pos: Pos) -> Result<Value, Error> {
    match args {
        [Value::Bool(true), ..] => Ok(Value::Nil),
        [Value::Bool(false)] => Err(Error::runtime(pos, "assertion failed")),
        [Value::Bool(false), message] => {
            Err(Error::runtime(pos, format!("assertion failed: {message}")))
        }
        [other, ..] => Err(type_error("assert", "a bool", other, pos)),
        [] => unreachable!("arity is checked before the call"),
    }
}
