use std::rc::Rc;

use crate::ast::{Expr, ExprKind, LogicalOp, Stmt};
use crate::builtins::{BUILTINS, plural};
use crate::env::{self, Env};
use crate::error::{Error, Pos};
use crate::ops;
use crate::value::{Function, Value};

const MAX_CALL_DEPTH: usize = 200;

pub struct Interpreter {
    globals: Env,
    output: String,
    depth: usize,
}

enum Flow {
    Normal,
    Return(Value),
}

impl Interpreter {
    pub fn new() -> Self {
        let globals = env::new_env(None);
        for builtin in BUILTINS {
            env::define(&globals, builtin.name, Value::Builtin(builtin));
        }
        Self {
            globals,
            output: String::new(),
            depth: 0,
        }
    }

    pub fn run(&mut self, program: &[Stmt]) -> Result<(), Error> {
        let globals = Rc::clone(&self.globals);
        self.execute_in(program, &globals)?;
        Ok(())
    }

    pub fn into_output(self) -> String {
        self.output
    }

    fn execute_block(&mut self, statements: &[Stmt], parent: &Env) -> Result<Flow, Error> {
        let scope = env::new_env(Some(Rc::clone(parent)));
        self.execute_in(statements, &scope)
    }

    fn execute_in(&mut self, statements: &[Stmt], scope: &Env) -> Result<Flow, Error> {
        for statement in statements {
            match self.execute(statement, scope)? {
                Flow::Normal => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Normal)
    }

    fn execute(&mut self, statement: &Stmt, env: &Env) -> Result<Flow, Error> {
        match statement {
            Stmt::Let { name, value } => {
                let value = self.evaluate(value, env)?;
                env::define(env, name, value);
            }
            Stmt::Assign { target, value } => self.assign(target, value, env)?,
            Stmt::Fn(decl) => {
                let function = Function {
                    decl: Rc::clone(decl),
                };
                env::define(env, &decl.name, Value::Function(Rc::new(function)));
            }
            Stmt::If {
                condition,
                then_branch,
                else_branch,
                pos,
            } => {
                if self.condition(condition, *pos, env)? {
                    return self.execute_block(then_branch, env);
                }
                if let Some(else_branch) = else_branch {
                    return self.execute_block(else_branch, env);
                }
            }
            Stmt::While {
                condition,
                body,
                pos,
            } => {
                while self.condition(condition, *pos, env)? {
                    match self.execute_block(body, env)? {
                        Flow::Normal => {}
                        flow => return Ok(flow),
                    }
                }
            }
            Stmt::Return { value } => {
                let value = match value {
                    Some(value) => self.evaluate(value, env)?,
                    None => Value::Nil,
                };
                return Ok(Flow::Return(value));
            }
            Stmt::Expr(expr) => {
                self.evaluate(expr, env)?;
            }
        }
        Ok(Flow::Normal)
    }

    fn condition(&mut self, condition: &Expr, pos: Pos, env: &Env) -> Result<bool, Error> {
        match self.evaluate(condition, env)? {
            Value::Bool(value) => Ok(value),
            other => Err(Error::runtime(
                pos,
                format!("condition must be a bool, found {}", other.type_name()),
            )),
        }
    }

    fn assign(&mut self, target: &Expr, value: &Expr, env: &Env) -> Result<(), Error> {
        match &target.kind {
            ExprKind::Var(name) => {
                let value = self.evaluate(value, env)?;
                if !env::assign(env, name, value) {
                    return Err(Error::runtime(
                        target.pos,
                        format!("undefined variable `{name}`"),
                    ));
                }
            }
            ExprKind::Index {
                target: container,
                index,
            } => {
                let container = self.evaluate(container, env)?;
                let index = self.evaluate(index, env)?;
                let value = self.evaluate(value, env)?;
                ops::set_index(&container, &index, value, target.pos)?;
            }
            _ => unreachable!("the parser only accepts variables and indexes as targets"),
        }
        Ok(())
    }

    fn evaluate(&mut self, expr: &Expr, env: &Env) -> Result<Value, Error> {
        Ok(match &expr.kind {
            ExprKind::Int(value) => Value::Int(*value),
            ExprKind::Str(value) => Value::str(value.as_str()),
            ExprKind::Bool(value) => Value::Bool(*value),
            ExprKind::Nil => Value::Nil,
            ExprKind::Var(name) => env::get(env, name)
                .ok_or_else(|| Error::runtime(expr.pos, format!("undefined variable `{name}`")))?,
            ExprKind::List(items) => Value::list(self.evaluate_all(items, env)?),
            ExprKind::Unary { op, operand } => {
                let operand = self.evaluate(operand, env)?;
                ops::unary(*op, &operand, expr.pos)?
            }
            ExprKind::Binary { op, left, right } => {
                let left = self.evaluate(left, env)?;
                let right = self.evaluate(right, env)?;
                ops::binary(*op, &left, &right, expr.pos)?
            }
            ExprKind::Logical { op, left, right } => {
                let left = self.logical_operand(*op, left, expr.pos, env)?;
                let short_circuit = match op {
                    LogicalOp::And => !left,
                    LogicalOp::Or => left,
                };
                if short_circuit {
                    Value::Bool(left)
                } else {
                    Value::Bool(self.logical_operand(*op, right, expr.pos, env)?)
                }
            }
            ExprKind::Call { callee, args } => {
                let callee = self.evaluate(callee, env)?;
                let args = self.evaluate_all(args, env)?;
                self.call(callee, args, expr.pos)?
            }
            ExprKind::Index { target, index } => {
                let target = self.evaluate(target, env)?;
                let index = self.evaluate(index, env)?;
                ops::get_index(&target, &index, expr.pos)?
            }
        })
    }

    fn evaluate_all(&mut self, exprs: &[Expr], env: &Env) -> Result<Vec<Value>, Error> {
        exprs.iter().map(|expr| self.evaluate(expr, env)).collect()
    }

    fn logical_operand(
        &mut self,
        op: LogicalOp,
        operand: &Expr,
        pos: Pos,
        env: &Env,
    ) -> Result<bool, Error> {
        match self.evaluate(operand, env)? {
            Value::Bool(value) => Ok(value),
            other => Err(Error::runtime(
                pos,
                format!(
                    "`{}` expects bool operands, found {}",
                    op.symbol(),
                    other.type_name()
                ),
            )),
        }
    }

    fn call(&mut self, callee: Value, args: Vec<Value>, pos: Pos) -> Result<Value, Error> {
        match callee {
            Value::Builtin(builtin) => {
                builtin.check_arity(args.len(), pos)?;
                (builtin.run)(&mut self.output, &args, pos)
            }
            Value::Function(function) => self.call_function(&function, args, pos),
            other => Err(Error::runtime(
                pos,
                format!("cannot call {}", other.type_name()),
            )),
        }
    }

    fn call_function(
        &mut self,
        function: &Function,
        args: Vec<Value>,
        pos: Pos,
    ) -> Result<Value, Error> {
        let decl = &function.decl;
        if args.len() != decl.params.len() {
            return Err(Error::runtime(
                pos,
                format!(
                    "`{}` expects {}, got {}",
                    decl.name,
                    plural(decl.params.len(), "argument"),
                    args.len()
                ),
            ));
        }
        if self.depth == MAX_CALL_DEPTH {
            return Err(Error::runtime(pos, "stack overflow"));
        }
        let scope = env::new_env(Some(Rc::clone(&self.globals)));
        for (param, arg) in decl.params.iter().zip(args) {
            env::define(&scope, param, arg);
        }
        self.depth += 1;
        let flow = self.execute_in(&decl.body, &scope);
        self.depth -= 1;
        match flow? {
            Flow::Return(value) => Ok(value),
            Flow::Normal => Ok(Value::Nil),
        }
    }
}
