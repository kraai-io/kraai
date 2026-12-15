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
