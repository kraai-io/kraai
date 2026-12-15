use std::rc::Rc;

use crate::ast::{BinaryOp, Expr, ExprKind, FnDecl, LogicalOp, Stmt, UnaryOp};
use crate::error::{Error, Pos};
use crate::token::{Token, TokenKind};

const MAX_NESTING: usize = 200;

pub fn parse(tokens: Vec<Token>) -> Result<Vec<Stmt>, Error> {
    let mut parser = Parser {
        tokens,
        index: 0,
        function_depth: 0,
        nesting: 0,
    };
    let mut program = Vec::new();
    while !parser.check(&TokenKind::Eof) {
        program.push(parser.statement()?);
    }
    Ok(program)
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
    function_depth: usize,
    nesting: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.index]
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn advance(&mut self) -> Token {
        let token = self.tokens[self.index].clone();
        if token.kind != TokenKind::Eof {
            self.index += 1;
        }
        token
    }

    fn check(&self, kind: &TokenKind) -> bool {
        self.peek_kind() == kind
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: TokenKind) -> Result<Token, Error> {
        if self.check(&kind) {
            Ok(self.advance())
        } else {
            Err(self.unexpected(&kind.to_string()))
        }
    }

    fn unexpected(&self, expected: &str) -> Error {
        let token = self.peek();
        Error::syntax(
            token.pos,
            format!("expected {expected}, found {}", token.kind),
        )
    }

    fn identifier(&mut self, what: &str) -> Result<(String, Pos), Error> {
        let token = self.peek().clone();
        match token.kind {
            TokenKind::Ident(name) => {
                self.advance();
                Ok((name, token.pos))
            }
            _ => Err(self.unexpected(what)),
        }
    }

    fn enter(&mut self, pos: Pos) -> Result<(), Error> {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            Err(Error::syntax(pos, "nesting too deep"))
        } else {
            Ok(())
        }
    }

    fn leave(&mut self) {
        self.nesting -= 1;
    }

    fn statement(&mut self) -> Result<Stmt, Error> {
        match self.peek_kind() {
            TokenKind::Let => self.let_statement(),
            TokenKind::Fn => self.function_declaration(),
            TokenKind::If => self.if_statement(),
            TokenKind::While => self.while_statement(),
            TokenKind::Return => self.return_statement(),
            _ => self.expression_statement(),
        }
    }

    fn let_statement(&mut self) -> Result<Stmt, Error> {
        self.advance();
        let (name, _) = self.identifier("variable name")?;
        self.expect(TokenKind::Assign)?;
        let value = self.expression()?;
        self.expect(TokenKind::Semicolon)?;
        Ok(Stmt::Let { name, value })
    }

    fn function_declaration(&mut self) -> Result<Stmt, Error> {
        self.advance();
        let (name, _) = self.identifier("function name")?;
        let params = self.parameters()?;
        let body = self.function_body()?;
        Ok(Stmt::Fn(Rc::new(FnDecl { name, params, body })))
    }

    fn parameters(&mut self) -> Result<Vec<String>, Error> {
        self.expect(TokenKind::LeftParen)?;
        let mut params: Vec<String> = Vec::new();
        while !self.check(&TokenKind::RightParen) {
            let (name, pos) = self.identifier("parameter name")?;
            if params.contains(&name) {
                return Err(Error::syntax(pos, format!("duplicate parameter `{name}`")));
            }
            params.push(name);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(TokenKind::RightParen)?;
        Ok(params)
    }

    fn function_body(&mut self) -> Result<Vec<Stmt>, Error> {
        self.function_depth += 1;
        let body = self.block();
        self.function_depth -= 1;
        body
    }

    fn block(&mut self) -> Result<Vec<Stmt>, Error> {
        let open = self.expect(TokenKind::LeftBrace)?;
        self.enter(open.pos)?;
        let mut statements = Vec::new();
        while !self.eat(&TokenKind::RightBrace) {
            if self.check(&TokenKind::Eof) {
                return Err(self.unexpected("`}`"));
            }
            statements.push(self.statement()?);
        }
        self.leave();
        Ok(statements)
    }

    fn if_statement(&mut self) -> Result<Stmt, Error> {
        let pos = self.advance().pos;
        let condition = self.expression()?;
        let then_branch = self.block()?;
        let else_branch = if !self.eat(&TokenKind::Else) {
            None
        } else if self.check(&TokenKind::If) {
            Some(vec![self.if_statement()?])
        } else {
            Some(self.block()?)
        };
        Ok(Stmt::If {
            condition,
            then_branch,
            else_branch,
            pos,
        })
    }

    fn while_statement(&mut self) -> Result<Stmt, Error> {
        let pos = self.advance().pos;
        let condition = self.expression()?;
        let body = self.block()?;
        Ok(Stmt::While {
            condition,
            body,
            pos,
        })
    }

    fn return_statement(&mut self) -> Result<Stmt, Error> {
        let pos = self.advance().pos;
        if self.function_depth == 0 {
            return Err(Error::syntax(pos, "return outside function"));
        }
        let value = if self.check(&TokenKind::Semicolon) {
            None
        } else {
            Some(self.expression()?)
        };
        self.expect(TokenKind::Semicolon)?;
        Ok(Stmt::Return { value })
    }

    fn expression_statement(&mut self) -> Result<Stmt, Error> {
        let expr = self.expression()?;
        if self.check(&TokenKind::Assign) {
            let pos = self.advance().pos;
            if !matches!(expr.kind, ExprKind::Var(_) | ExprKind::Index { .. }) {
                return Err(Error::syntax(pos, "invalid assignment target"));
            }
            let value = self.expression()?;
            self.expect(TokenKind::Semicolon)?;
            return Ok(Stmt::Assign {
                target: expr,
                value,
            });
        }
        self.expect(TokenKind::Semicolon)?;
        Ok(Stmt::Expr(expr))
    }

    fn expression(&mut self) -> Result<Expr, Error> {
        self.enter(self.peek().pos)?;
        let expr = self.or();
        self.leave();
        expr
    }

    fn or(&mut self) -> Result<Expr, Error> {
        self.logical(Self::and, TokenKind::Or, LogicalOp::Or)
    }

    fn and(&mut self) -> Result<Expr, Error> {
        self.logical(Self::equality, TokenKind::And, LogicalOp::And)
    }

    fn logical(
        &mut self,
        operand: fn(&mut Self) -> Result<Expr, Error>,
        token: TokenKind,
        op: LogicalOp,
    ) -> Result<Expr, Error> {
        let mut left = operand(self)?;
        while self.check(&token) {
            let pos = self.advance().pos;
            let right = operand(self)?;
            left = Expr {
                kind: ExprKind::Logical {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                pos,
            };
        }
        Ok(left)
    }

    fn equality(&mut self) -> Result<Expr, Error> {
        self.binary(
            Self::comparison,
            &[
                (TokenKind::Equal, BinaryOp::Equal),
                (TokenKind::NotEqual, BinaryOp::NotEqual),
            ],
        )
    }

    fn comparison(&mut self) -> Result<Expr, Error> {
        self.binary(
            Self::term,
            &[
                (TokenKind::Less, BinaryOp::Less),
                (TokenKind::LessEqual, BinaryOp::LessEqual),
                (TokenKind::Greater, BinaryOp::Greater),
                (TokenKind::GreaterEqual, BinaryOp::GreaterEqual),
            ],
        )
    }

    fn term(&mut self) -> Result<Expr, Error> {
        self.binary(
            Self::factor,
            &[
                (TokenKind::Plus, BinaryOp::Add),
                (TokenKind::Minus, BinaryOp::Subtract),
            ],
        )
    }

    fn factor(&mut self) -> Result<Expr, Error> {
        self.binary(
            Self::unary,
            &[
                (TokenKind::Star, BinaryOp::Multiply),
                (TokenKind::Slash, BinaryOp::Divide),
                (TokenKind::Percent, BinaryOp::Remainder),
            ],
        )
    }

    fn binary(
        &mut self,
        operand: fn(&mut Self) -> Result<Expr, Error>,
        operators: &[(TokenKind, BinaryOp)],
    ) -> Result<Expr, Error> {
        let mut left = operand(self)?;
        loop {
            let Some(op) = operators
                .iter()
                .find(|(token, _)| self.check(token))
                .map(|(_, op)| *op)
            else {
                return Ok(left);
            };
            let pos = self.advance().pos;
            let right = operand(self)?;
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                pos,
            };
        }
    }

    fn unary(&mut self) -> Result<Expr, Error> {
        let op = match self.peek_kind() {
            TokenKind::Minus => UnaryOp::Negate,
            TokenKind::Bang => UnaryOp::Not,
            _ => return self.postfix(),
        };
        let pos = self.advance().pos;
        self.enter(pos)?;
        let operand = self.unary();
        self.leave();
        Ok(Expr {
            kind: ExprKind::Unary {
                op,
                operand: Box::new(operand?),
            },
            pos,
        })
    }

    fn postfix(&mut self) -> Result<Expr, Error> {
        let mut expr = self.primary()?;
        loop {
            let pos = self.peek().pos;
            if self.eat(&TokenKind::LeftParen) {
                let args = self.items(TokenKind::RightParen)?;
                expr = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        args,
                    },
                    pos,
                };
            } else if self.eat(&TokenKind::LeftBracket) {
                let index = self.expression()?;
                self.expect(TokenKind::RightBracket)?;
                expr = Expr {
                    kind: ExprKind::Index {
                        target: Box::new(expr),
                        index: Box::new(index),
                    },
                    pos,
                };
            } else {
                return Ok(expr);
            }
        }
    }

    fn items(&mut self, close: TokenKind) -> Result<Vec<Expr>, Error> {
        let mut items = Vec::new();
        while !self.check(&close) {
            items.push(self.expression()?);
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(close)?;
        Ok(items)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let token = self.advance();
        let kind = match token.kind {
            TokenKind::Int(value) => ExprKind::Int(value),
            TokenKind::Str(value) => ExprKind::Str(value),
            TokenKind::True => ExprKind::Bool(true),
            TokenKind::False => ExprKind::Bool(false),
            TokenKind::Nil => ExprKind::Nil,
            TokenKind::Ident(name) => ExprKind::Var(name),
            TokenKind::LeftParen => {
                let expr = self.expression()?;
                self.expect(TokenKind::RightParen)?;
                return Ok(expr);
            }
            TokenKind::LeftBracket => ExprKind::List(self.items(TokenKind::RightBracket)?),
            found => {
                return Err(Error::syntax(
                    token.pos,
                    format!("expected expression, found {found}"),
                ));
            }
        };
        Ok(Expr {
            kind,
            pos: token.pos,
        })
    }
}
