pub(crate) const SOURCE: &[u8] = include_bytes!("text.rs");
pub(crate) const WORD: &str = "word";

pub(crate) fn markdown(bytes: usize) -> String {
    let mut text = String::new();
    for section in 0_usize.. {
        if text.len() >= bytes {
            break;
        }
        text.push_str(&format!(
            "## Section {section}\n\n\
             The **parser** reads `input_{section}` and *keeps* the [offset](https://example.com/{section}) of every token so later passes can report errors.\n\n\
             - first item with `code`\n- second item with **bold** text\n- third item\n\n\
             ```rust\nfn section_{section}(input: &str) -> usize {{\n    input.len() + {section}\n}}\n```\n\n\
             | name | value |\n| --- | --- |\n| section | {section} |\n\n"
        ));
    }
    text
}

pub(crate) fn markdown_word(index: usize) -> String {
    let end = if index % 16 == 15 {
        "

"
    } else {
        " "
    };
    format!("{WORD}{end}")
}

pub(crate) fn code(bytes: usize) -> String {
    let mut text = String::from("```rust\n");
    for line in 0_usize.. {
        if text.len() >= bytes {
            break;
        }
        text.push_str(&code_line(line));
    }
    text
}

fn code_line(line: usize) -> String {
    format!("    let value_{line} = compute(input, {line}).unwrap_or_default();\n")
}

pub(crate) fn code_word(index: usize) -> String {
    let end = if index % 8 == 7 { "\n" } else { " " };
    format!("{WORD}{end}")
}
