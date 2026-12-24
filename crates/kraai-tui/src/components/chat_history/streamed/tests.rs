use ratatui::style::Color;

use super::*;

const DOCUMENTS: &[&str] = &[
    "# Title\n\nSome **bold** text\nover two lines.\n\n- one\n- two\n\n  more of two\n\n1. first\n2. second\n\n> quote\nlazy\n\ndone\n",
    "intro\n2. a | b\n---|---\n\nend!",
    "para\n| a | b |\n|---|---|x\nmore\n\n| a | b |\n|---|:-:|\n| 1 | 2 |\n\nafter",
    "text\n```rust\nfn main() {\n\n    body();\n}\n\n```\nnext\n~~~\n```\nstill code\n~~~~\n\nend",
    "  ```\n    indented\n  x\ny\n``\n ```\nafter `code`\n\n    indented code\n\n    more\n\ntext",
    "para\n```not a `fence`\nstill para\n\nnext",
    "title\n===\n\nother\n---\n\n***\n\n***bold***\n\n---\n",
    "1. a\n\n2. b\n\n3. c\n\nx\n\n4. d",
    "- a\n\n  ```\n  code\n\n  more\n  ```\n\n- b\n\n\n\nend",
    "<div>\n\ntext\n\n<!-- open\n\n# not a title\n\n-->\n\nend",
    "see [docs] first\n\nmiddle\n\nmore\n\n[docs]: https://example.com\n\nend [docs]",
    "note[^1]\n\nmiddle\n\nmore\n\n[^1]: the note\n\nend",
    "\n\n#\n\n\n\ntext\n\nmore\n\nlast",
    "tab\there\r\n\r\n\tcode\u{7}\r\n\r\nnext\r\n\r\n```\r\na\tb\r\nc\r\nd\r\ne\r\n```\r\n",
    "\u{feff}# title\n\nmiddle\n\n\u{feff}# not a title\n\nmore\n\nend",
    "\u{feff}```\na\nb\nc\nd\n```\n\nmiddle\n\n\u{feff}```\nnot code\n\nend",
    "see [docs], [docs][] and [the docs][Docs]\n\n- in [docs]\n\n| [docs] |\n|---|\n| [docs] |\n\n[docs]: https://example.com \"title\"\n\nend [docs]",
    "[a]: /first\n\n[a] and [A]\n\n[A]: /second\n\n[a] then\n\n> [a]: /third\n\nend [a]",
    "[a] [b] [c]\n\n- [a]: /in-a-list\n- item [b]\n\n  [b]: /after-an-item\n\n> [c]: /in-a-quote\n> more\n\nend [a] [b] [c]",
    "[a]\n\n```\n[a]: /code\n[a]\n```\n\n    [a]: /indented\n\nmiddle [a]\n\n[a]: /real\n\nend",
    "[a]: /u\n\"title\n\nnot a title\"\n\n[b]: /u\ntext [a]\n\n[a]\n| x |\n|---|\n\nend [b]",
    "a[^1] b[^Note] c[^1][^note]\n\n[^1]: one [d]\n\n    still one\n\n    - list in one\n    - more\n\n[^note]: two\n[^1]: again\n\n[d]: /u\n\nend[^1]",
    "- [x] [x] done\n- [ ] open\n\nmiddle\n\n[x]: /u\n\nend",
    "![][a]\n\nfirst words\n\nmiddle\n\n[a]: /u\n\nend",
    "- a\n- b\n\n- c\n  - d\n\n    more of d\n  - e\n    1. f\n    2. g\n\n    more of e\n\n  more of c\n- h\nlazy\n\n  - i\n\nend",
    "3. a\n4. b\n   ```rust\n   code\n\n   more\n   ```\n5. c\n\n   | a | b |\n   |---|---|\n   | 1 | 2 |\n   | 3 | 4 |\n6. d\n1) other",
    "> a\n>\n> - b\n> - c\n>   > d\n>   >\n>   > e\n>\n> f\nlazy\n\n> g",
    "| name | value |\n|:--|--:|\n| `one` | 1 |\n| **two** | `22` |\n| three | a wider cell than before |\n| four |\n| five | 5 | extra |\nnot a pipe\n\nend",
    "- item\n\n  | a |\n  |---|\n  | b |\n  | `cc` |\n  | dddd |\n\n> | a |\n> |---|\n> | b |\n> | `cc` |\n- x",
    "[^\n- ```\n\n[^n]:",
    "[^1]:9.   `\n         - [x]\n\n        b\n    9. [x]:x",
    "]\n- [a]:>\n\n  [b]:b\n\n\n  |",
    "\u{feff}\u{feff}# title[^1]\n\nmiddle\n\n[^1]: note\n\nend",
    "\u{feff}title[^1]\n\nmiddle\n\n[^1]: note\n\nend",
    "\n\u{feff}title[^1]\n\nmiddle\n\n[^1]: note\n\nend",
    "7) a\n\n   b\n- [x]\n\n  [x]:\n  |-\n\nend",
    ">|\n    >\n->",
    "p\n    >\n0)\n-|\nx\n\nend",
    "| [a] |\n|---|\n| b |\n| ccccc |\n\n# d\n\n> | e |\n> |---|\n> | f |\n> | ggggg |",
];

const LINES: &[&str] = &[
    "",
    "",
    "",
    "plain words",
    "**bold** and `code`",
    "- item",
    "  more of an item",
    "* other item",
    "1. first",
    "2. a | b",
    "> quote",
    "# title",
    "```",
    "```rust",
    "~~~",
    "| a | b |",
    "---|---",
    "|---|---|",
    "---",
    "===",
    "***",
    "<div>",
    "<!-- comment",
    "-->",
    "[docs] in text",
    "[docs][a] and note[^1][^2]",
    "[docs]: https://example.com",
    "[a]: /u",
    "[A]: /other",
    "- [docs]: /in-a-list",
    "  > [a] in a quote",
    "> [docs]: /in-a-quote",
    "[^1]: a note",
    "[^1]: another [docs]",
    "    more of a note",
    "- [x] done",
    "  - nested",
    "    1. deeper",
    "  | a | b |",
    "  |---|---|",
    "| `code` | a wider cell |",
    "> | a | b |",
    "> |---|---|",
    ">",
    "你好",
    "\u{feff}# not always a title",
    "\u{feff}```",
];

fn style() -> Style {
    Style::default().fg(Color::White).bg(Color::DarkGray)
}

type Line = (Option<Color>, Vec<(String, Style)>);

fn contents(lines: &RenderedLines) -> Vec<Line> {
    lines
        .iter()
        .map(|line| {
            let spans = line
                .spans
                .iter()
                .map(|span| (span.text.clone(), span.style))
                .collect();
            (line.bg, spans)
        })
        .collect()
}

fn whole(text: &str, width: usize) -> Vec<Line> {
    contents(
        &ChatHistory::add_message_gutter(
            markdown::render_message(&normalize_terminal_text(text), width, style()),
            Some('•'),
        )
        .into(),
    )
}

fn assert_streams_like_whole(text: &str, ends: impl IntoIterator<Item = usize>, width: usize) {
    let mut streamed = StreamedText::default();
    for end in ends {
        let prefix = text.get(..end).unwrap();
        let lines = streamed.render(prefix, width, style(), Some('•'));
        assert_eq!(
            contents(&lines),
            whole(prefix, width),
            "width {width}, prefix {prefix:?}"
        );
    }
}

fn boundaries(text: &str) -> impl Iterator<Item = usize> {
    (0..=text.len()).filter(|end| text.is_char_boundary(*end))
}

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % limit as u64).unwrap()
    }
}

#[test]
fn every_prefix_matches_a_whole_layout() {
    for document in DOCUMENTS {
        for width in [0, 1, 3, 7, 24, 80] {
            assert_streams_like_whole(document, boundaries(document), width);
        }
    }
}

#[test]
fn generated_documents_match_a_whole_layout() {
    for case in 1..=300 {
        let mut random = Random(case * 7919);
        let text: String = (0..16)
            .map(|_| format!("{}\n", LINES[random.below(LINES.len())]))
            .collect();
        let step = 1 + random.below(6);
        let ends = boundaries(&text).filter(|end| end % step == 0 || *end == text.len());
        assert_streams_like_whole(&text, ends, 40);
    }
}

#[test]
fn replaced_text_and_a_new_width_lay_out_again() {
    let mut streamed = StreamedText::default();
    for (text, width) in [
        ("- a\n\nfoo\n\nbar", 80),
        ("- a\n\n  foo", 80),
        ("title\n# second\n# third\n", 80),
        ("title\n---", 80),
        ("title\n---\n\nwords that wrap\n\nnext\n\nlast", 80),
        ("title\n---\n\nwords that wrap\n\nnext\n\nlast", 9),
    ] {
        assert_eq!(
            contents(&streamed.render(text, width, style(), Some('•'))),
            whole(text, width),
            "{text:?}"
        );
    }
}

#[test]
fn references_past_comraks_limit_match_a_whole_layout() {
    let definition = format!("[a]: /{}\n\n", "u".repeat(30_000));
    let before = format!("{definition}{}", "see [a]\n\n".repeat(5));
    let after = format!("{}{definition}end [a]", "see [a]\n\n".repeat(5));
    for text in [before, after] {
        let ends = (0..7).rev().map(|step| text.len() - 9 * step);
        assert_streams_like_whole(&text, ends, 80);
    }
    let first = "words\n\n[a]: /short\n\nmore\n\n";
    let again = format!("{first}{definition}{}", "see [a]\n".repeat(5));
    assert_streams_like_whole(&again, [first.len(), again.len()], 80);
}

#[test]
fn links_past_comraks_limit_are_not_laid_out() {
    let mut streamed = StreamedText::default();
    let definition = format!("words\n\n[a]: /{}\n\nmore", "u".repeat(30_000));
    streamed.render(&definition, 80, style(), None);
    for ignored in ["", "[a]: /short\n\n"] {
        for (uses, is_laid_out) in [(3, true), (4, false)] {
            let layout = markdown::lay_out(
                &format!("{ignored}{}", "[a] ".repeat(uses)),
                &Place::default(),
                &[],
                Known(&[&streamed.definitions]),
                80,
                style(),
            );
            assert_eq!(
                layout.is_some(),
                is_laid_out,
                "{uses} uses after {ignored:?}"
            );
        }
    }
}

#[test]
fn a_late_definition_past_comraks_limit_stops_laying_out_finished_parts() {
    let before = format!("{}end", "see [a]\n\nplain\n\n".repeat(20));
    let text = format!("{before}\n\n[a]: /{}", "u".repeat(40_000));
    let mut streamed = StreamedText::default();
    streamed.render(&before, 80, style(), None);
    let view = streamed.view.unwrap();

    assert!(streamed.advance(&text, view).is_none());

    let copied: usize = streamed
        .finished
        .iter()
        .map(|part| part.usage.reference_bytes)
        .sum();
    assert_eq!(copied, 3 * 40_001);
}

#[test]
fn only_the_end_of_a_long_text_stays_unfinished() {
    let rows = |indent: &str| {
        format!(
            "{indent}| a | b |\n{indent}|---|---|\n{}",
            format!("{indent}| 1 | 2 |\n").repeat(200)
        )
    };
    for text in [
        "paragraph\n\n".repeat(200),
        format!("text\n```\n{}", "let a = 1;\n".repeat(200)),
        format!("[a]: /u\n\n{}", "[a] and [b]\n\n".repeat(200)),
        format!("text[^1]\n\n[^1]: note\n\n{}", "    more\n\n".repeat(200)),
        "- item\n".repeat(200),
        "- [x] item\n\n".repeat(200),
        format!("1. one\n{}", "   - nested\n".repeat(200)),
        format!("- one\n  ```\n{}", "  let a = 1;\n".repeat(200)),
        "> quote\n>\n".repeat(200),
        rows(""),
        format!("- one\n\n{}", rows("  ")),
    ] {
        let mut streamed = StreamedText::default();
        streamed.render(&text, 80, style(), None);
        assert!(
            text.len() - streamed.finished_bytes < 40,
            "{} of {} bytes stayed unfinished in {:?}",
            text.len() - streamed.finished_bytes,
            text.len(),
            text.get(..40)
        );
    }
}
