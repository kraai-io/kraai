use std::sync::mpsc;
use std::thread;
use std::time::Duration;

fn run(source: &str) -> Result<String, String> {
    let source = source.to_owned();
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let _ = sender.send(brook::run(&source).map_err(|error| error.to_string()));
        })
        .unwrap();
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("script did not finish")
}

fn output(source: &str) -> String {
    run(source).unwrap_or_else(|error| panic!("script failed: {error}"))
}

fn error(source: &str) -> String {
    run(source).expect_err("script should fail")
}

#[test]
fn arithmetic_follows_precedence() {
    assert_eq!(
        output("print(1 + 2 * 3, (1 + 2) * 3, -7 / 2, -7 % 2, 10 - 2 - 3);"),
        "7 9 -3 -1 5\n"
    );
}

#[test]
fn strings_and_lists() {
    let script = r#"
        let xs = [1, "two", [3]];
        push(xs, nil);
        print(xs, len(xs), xs[1], "a" + "b", [1] + [2]);
        print(str(xs), type(xs), "λx"[0], len("λx"));
    "#;
    assert_eq!(
        output(script),
        "[1, \"two\", [3], nil] 4 two ab [1, 2]\n[1, \"two\", [3], nil] list λ 2\n"
    );
}

#[test]
fn lists_are_shared_by_reference() {
    let script = r#"
        let a = [1, 2];
        let b = a;
        b[0] = 10;
        push(b, 3);
        print(a, a == [10, 2, 3], a == b);
    "#;
    assert_eq!(output(script), "[10, 2, 3] true true\n");
}

#[test]
fn control_flow_and_recursion() {
    let script = r#"
        fn fact(n) {
            if n <= 1 { return 1; }
            return n * fact(n - 1);
        }
        let i = 0;
        let out = [];
        while i < 5 {
            if i % 2 == 0 { push(out, fact(i)); } else if i == 3 { push(out, "three"); } else { push(out, nil); }
            i = i + 1;
        }
        print(out);
    "#;
    assert_eq!(output(script), "[1, nil, 2, \"three\", 24]\n");
}

#[test]
fn blocks_have_their_own_scope() {
    let script = r#"
        let x = "outer";
        if true {
            let x = "inner";
            print(x);
        }
        print(x);
    "#;
    assert_eq!(output(script), "inner\nouter\n");
}

#[test]
fn functions_see_globals_but_not_callers() {
    let script = r#"
        let count = 0;
        fn bump() { count = count + 1; }
        bump();
        bump();
        print(count);
    "#;
    assert_eq!(output(script), "2\n");
}

#[test]
fn short_circuit_skips_the_right_side() {
    let script = r#"
        fn loud() { print("evaluated"); return true; }
        print(false && loud(), true || loud());
    "#;
    assert_eq!(output(script), "false true\n");
}

#[test]
fn builtins() {
    let script = r#"
        let xs = [3, 1, 2];
        sort(xs);
        print(xs);
        print(pop(xs), xs, range(3), range(2, 4));
        print(join(split("a-b-c", "-"), "+"), contains("hello", "ell"), int("-12") + 1);
        print(abs(-4), min(3, 1, 2), max(3, 1, 2), type(print), print);
    "#;
    assert_eq!(
        output(script),
        "[1, 2, 3]\n3 [1, 2] [0, 1, 2] [2, 3]\na+b+c true -11\n4 1 3 fn <builtin print>\n"
    );
}

#[test]
fn syntax_errors_have_positions() {
    assert_eq!(
        error("let x = 1;\nlet y = (x + ;"),
        "syntax error at 2:14: expected expression, found `;`"
    );
    assert_eq!(
        error("return 1;"),
        "syntax error at 1:1: return outside function"
    );
    assert_eq!(
        error("print(\"open);"),
        "syntax error at 1:7: unterminated string"
    );
}

#[test]
fn runtime_errors_have_positions() {
    assert_eq!(
        error("let xs = [1];\nprint(xs[1]);"),
        "runtime error at 2:9: index 1 out of range for length 1"
    );
    assert_eq!(
        error("print(1 + \"a\");"),
        "runtime error at 1:9: unsupported operand types for +: int and str"
    );
    assert_eq!(
        error("fn f(a) {}\nf(1, 2);"),
        "runtime error at 2:2: `f` expects 1 argument, got 2"
    );
    assert_eq!(
        error("if 1 { }"),
        "runtime error at 1:1: condition must be a bool, found int"
    );
    assert_eq!(
        error("missing = 1;"),
        "runtime error at 1:1: undefined variable `missing`"
    );
}

#[test]
fn deep_recursion_is_an_error_not_a_crash() {
    assert_eq!(
        error("fn f(n) { return f(n + 1); }\nf(0);"),
        "runtime error at 1:19: stack overflow"
    );
}
