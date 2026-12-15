mod ast;
mod builtins;
mod env;
mod error;
mod interpreter;
mod lexer;
mod ops;
mod parser;
mod token;
mod value;

pub use error::{Error, ErrorKind, Pos};

pub fn run(source: &str) -> Result<String, Error> {
    let tokens = lexer::tokenize(source)?;
    let program = parser::parse(tokens)?;
    let mut interpreter = interpreter::Interpreter::new();
    interpreter.run(&program)?;
    Ok(interpreter.into_output())
}
