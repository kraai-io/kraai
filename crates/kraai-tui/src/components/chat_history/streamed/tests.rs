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
        for width in [0, 1, 7, 80] {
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
fn only_the_end_of_a_long_text_stays_unfinished() {
    let blocks = "paragraph\n\n".repeat(200);
    let code = format!("text\n```\n{}", "let a = 1;\n".repeat(200));
    for text in [blocks, code] {
        let mut streamed = StreamedText::default();
        streamed.render(&text, 80, style(), None);
        assert!(
            text.len() - streamed.finished_bytes < 40,
            "{} of {} bytes stayed unfinished",
            text.len() - streamed.finished_bytes,
            text.len()
        );
    }
}
