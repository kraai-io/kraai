use crate::ast::{BinaryOp, UnaryOp};
use crate::error::{Error, Pos};
use crate::value::Value;

pub fn unary(op: UnaryOp, value: &Value, pos: Pos) -> Result<Value, Error> {
    match (op, value) {
        (UnaryOp::Negate, Value::Int(value)) => value
            .checked_neg()
            .map(Value::Int)
            .ok_or_else(|| overflow(pos)),
        (UnaryOp::Not, Value::Bool(value)) => Ok(Value::Bool(!value)),
        (UnaryOp::Negate, other) => Err(Error::runtime(
            pos,
            format!("cannot negate {}", other.type_name()),
        )),
        (UnaryOp::Not, other) => Err(Error::runtime(
            pos,
            format!("`!` expects a bool, found {}", other.type_name()),
        )),
    }
}

pub fn binary(op: BinaryOp, left: &Value, right: &Value, pos: Pos) -> Result<Value, Error> {
    match op {
        BinaryOp::Equal => Ok(Value::Bool(left.equals(right))),
        BinaryOp::NotEqual => Ok(Value::Bool(!left.equals(right))),
        BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual => {
            compare(op, left, right, pos)
        }
        BinaryOp::Add => add(left, right, pos),
        BinaryOp::Subtract | BinaryOp::Multiply | BinaryOp::Divide | BinaryOp::Remainder => {
            arithmetic(op, left, right, pos)
        }
    }
}

fn add(left: &Value, right: &Value, pos: Pos) -> Result<Value, Error> {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => a
            .checked_add(*b)
            .map(Value::Int)
            .ok_or_else(|| overflow(pos)),
        (Value::Str(a), Value::Str(b)) => Ok(Value::str(format!("{a}{b}"))),
        (Value::List(a), Value::List(b)) => {
            let mut items = a.borrow().clone();
            items.extend(b.borrow().iter().cloned());
            Ok(Value::list(items))
        }
        _ => Err(operand_error(BinaryOp::Add, left, right, pos)),
    }
}

fn arithmetic(op: BinaryOp, left: &Value, right: &Value, pos: Pos) -> Result<Value, Error> {
    let (Value::Int(a), Value::Int(b)) = (left, right) else {
        return Err(operand_error(op, left, right, pos));
    };
    if matches!(op, BinaryOp::Divide | BinaryOp::Remainder) && *b == 0 {
        return Err(Error::runtime(pos, "division by zero"));
    }
    let result = match op {
        BinaryOp::Subtract => a.checked_sub(*b),
        BinaryOp::Multiply => a.checked_mul(*b),
        BinaryOp::Divide => a.checked_div(*b),
        BinaryOp::Remainder => a.checked_rem(*b),
        _ => unreachable!("not an arithmetic operator"),
    };
    result.map(Value::Int).ok_or_else(|| overflow(pos))
}

fn compare(op: BinaryOp, left: &Value, right: &Value, pos: Pos) -> Result<Value, Error> {
    let ordering = match (left, right) {
        (Value::Int(a), Value::Int(b)) => a.cmp(b),
        (Value::Str(a), Value::Str(b)) => a.cmp(b),
        _ => {
            return Err(Error::runtime(
                pos,
                format!(
                    "cannot compare {} and {}",
                    left.type_name(),
                    right.type_name()
                ),
            ));
        }
    };
    Ok(Value::Bool(match op {
        BinaryOp::Less => ordering.is_lt(),
        BinaryOp::LessEqual => ordering.is_le(),
        BinaryOp::Greater => ordering.is_gt(),
        BinaryOp::GreaterEqual => ordering.is_ge(),
        _ => unreachable!("not a comparison operator"),
    }))
}

pub fn get_index(target: &Value, index: &Value, pos: Pos) -> Result<Value, Error> {
    match target {
        Value::List(items) => {
            let items = items.borrow();
            let slot = list_slot(index, items.len(), pos)?;
            Ok(items[slot].clone())
        }
        Value::Str(text) => {
            let length = text.chars().count();
            let slot = list_slot(index, length, pos)?;
            let c = text.chars().nth(slot).expect("slot is in range");
            Ok(Value::str(c.to_string()))
        }
        other => Err(Error::runtime(
            pos,
            format!("cannot index {}", other.type_name()),
        )),
    }
}

pub fn set_index(target: &Value, index: &Value, value: Value, pos: Pos) -> Result<(), Error> {
    match target {
        Value::List(items) => {
            let mut items = items.borrow_mut();
            let slot = list_slot(index, items.len(), pos)?;
            items[slot] = value;
            Ok(())
        }
        other => Err(Error::runtime(
            pos,
            format!("cannot assign to an index of {}", other.type_name()),
        )),
    }
}

fn list_slot(index: &Value, length: usize, pos: Pos) -> Result<usize, Error> {
    let Value::Int(index) = index else {
        return Err(Error::runtime(
            pos,
            format!("index must be an int, found {}", index.type_name()),
        ));
    };
    usize::try_from(*index)
        .ok()
        .filter(|slot| *slot < length)
        .ok_or_else(|| {
            Error::runtime(
                pos,
                format!("index {index} out of range for length {length}"),
            )
        })
}

pub fn overflow(pos: Pos) -> Error {
    Error::runtime(pos, "integer overflow")
}

fn operand_error(op: BinaryOp, left: &Value, right: &Value, pos: Pos) -> Error {
    Error::runtime(
        pos,
        format!(
            "unsupported operand types for {}: {} and {}",
            op.symbol(),
            left.type_name(),
            right.type_name()
        ),
    )
}
