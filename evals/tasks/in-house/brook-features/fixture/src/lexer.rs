use crate::error::{Error, Pos};
use crate::token::{Token, TokenKind};

pub fn tokenize(source: &str) -> Result<Vec<Token>, Error> {
    Lexer::new(source).run()
}

struct Lexer {
    chars: Vec<char>,
    index: usize,
    line: usize,
    column: usize,
    tokens: Vec<Token>,
}

impl Lexer {
    fn new(source: &str) -> Self {
        Self {
            chars: source.chars().collect(),
            index: 0,
            line: 1,
            column: 1,
            tokens: Vec::new(),
        }
    }

    fn run(mut self) -> Result<Vec<Token>, Error> {
        loop {
            self.skip_trivia();
            let pos = self.pos();
            let Some(c) = self.advance() else {
                self.tokens.push(Token {
                    kind: TokenKind::Eof,
                    pos,
                });
                return Ok(self.tokens);
            };
            let kind = match c {
                '(' => TokenKind::LeftParen,
                ')' => TokenKind::RightParen,
                '{' => TokenKind::LeftBrace,
                '}' => TokenKind::RightBrace,
                '[' => TokenKind::LeftBracket,
                ']' => TokenKind::RightBracket,
                ',' => TokenKind::Comma,
                ';' => TokenKind::Semicolon,
                '+' => TokenKind::Plus,
                '-' => TokenKind::Minus,
                '*' => TokenKind::Star,
                '/' => TokenKind::Slash,
                '%' => TokenKind::Percent,
                '!' => self.either('=', TokenKind::NotEqual, TokenKind::Bang),
                '=' => self.either('=', TokenKind::Equal, TokenKind::Assign),
                '<' => self.either('=', TokenKind::LessEqual, TokenKind::Less),
                '>' => self.either('=', TokenKind::GreaterEqual, TokenKind::Greater),
                '&' if self.eat('&') => TokenKind::And,
                '|' if self.eat('|') => TokenKind::Or,
                '"' => self.string(pos)?,
                c if c.is_ascii_digit() => self.number(c, pos)?,
                c if c == '_' || c.is_ascii_alphabetic() => self.word(c),
                c => return Err(Error::syntax(pos, format!("unexpected character `{c}`"))),
            };
            self.tokens.push(Token { kind, pos });
        }
    }

    fn pos(&self) -> Pos {
        Pos::new(self.line, self.column)
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.index).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.index += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn eat(&mut self, expected: char) -> bool {
        if self.peek() == Some(expected) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn either(&mut self, next: char, matched: TokenKind, otherwise: TokenKind) -> TokenKind {
        if self.eat(next) { matched } else { otherwise }
    }

    fn skip_trivia(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.advance();
            } else if c == '#' {
                while self.peek().is_some_and(|c| c != '\n') {
                    self.advance();
                }
            } else {
                break;
            }
        }
    }

    fn string(&mut self, start: Pos) -> Result<TokenKind, Error> {
        let mut value = String::new();
        loop {
            let escape_pos = self.pos();
            match self.advance() {
                None | Some('\n') => return Err(Error::syntax(start, "unterminated string")),
                Some('"') => return Ok(TokenKind::Str(value)),
                Some('\\') => match self.advance() {
                    Some('n') => value.push('\n'),
                    Some('t') => value.push('\t'),
                    Some('"') => value.push('"'),
                    Some('\\') => value.push('\\'),
                    None | Some('\n') => return Err(Error::syntax(start, "unterminated string")),
                    Some(other) => {
                        return Err(Error::syntax(
                            escape_pos,
                            format!("unknown escape `\\{other}`"),
                        ));
                    }
                },
                Some(c) => value.push(c),
            }
        }
    }

    fn number(&mut self, first: char, start: Pos) -> Result<TokenKind, Error> {
        let mut digits = String::from(first);
        while let Some(c) = self.peek().filter(char::is_ascii_digit) {
            digits.push(c);
            self.advance();
        }
        if self
            .peek()
            .is_some_and(|c| c == '_' || c.is_ascii_alphabetic())
        {
            return Err(Error::syntax(self.pos(), "invalid number literal"));
        }
        digits
            .parse()
            .map(TokenKind::Int)
            .map_err(|_| Error::syntax(start, "integer literal too large"))
    }

    fn word(&mut self, first: char) -> TokenKind {
        let mut word = String::from(first);
        while let Some(c) = self
            .peek()
            .filter(|c| *c == '_' || c.is_ascii_alphanumeric())
        {
            word.push(c);
            self.advance();
        }
        TokenKind::keyword(&word).unwrap_or(TokenKind::Ident(word))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<TokenKind> {
        tokenize(source)
            .unwrap()
            .into_iter()
            .map(|token| token.kind)
            .collect()
    }

    #[test]
    fn operators_prefer_the_longest_match() {
        assert_eq!(
            kinds("a<=b == !c"),
            vec![
                TokenKind::Ident("a".into()),
                TokenKind::LessEqual,
                TokenKind::Ident("b".into()),
                TokenKind::Equal,
                TokenKind::Bang,
                TokenKind::Ident("c".into()),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn positions_count_characters_not_bytes() {
        let tokens = tokenize("\"λλ\" x\n  y").unwrap();
        assert_eq!(tokens[1].pos, Pos::new(1, 6));
        assert_eq!(tokens[2].pos, Pos::new(2, 3));
    }
}
