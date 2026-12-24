use super::*;

#[test]
fn reference_links_render_like_inline_links() {
    let render = |source: &str| {
        render_message(source, 80, Style::default())
            .into_iter()
            .map(|line| {
                line.spans
                    .into_iter()
                    .map(|span| (span.text, span.style))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    for reference in ["[docs][ref]", "[ref][]", "[ref]", "[docs][ ReF ]"] {
        let label = if reference.contains("docs") {
            "docs"
        } else {
            "ref"
        };
        let source =
            format!("{reference}\n\n[ref]: https://example.com\n[REF]: https://ignored.com");
        assert_eq!(
            render(&source),
            render(&format!("[{label}](https://example.com)"))
        );
    }
    for reference in ["[docs][A  B]", "[docs][a\tb]"] {
        let source = format!("{reference}\n\n[a b]: https://example.com");
        assert_eq!(render(&source), render("[docs](https://example.com)"));
    }
}

#[test]
fn unresolved_reference_links_remain_visible() {
    let source = "[docs][missing] [other][] [shortcut]";
    let lines = render_message(source, 80, Style::default());
    let text: String = lines
        .iter()
        .flat_map(|line| &line.spans)
        .map(|span| span.text.as_str())
        .collect();
    assert_eq!(text, source);
}

#[test]
fn nested_emphasis_and_inline_code_keep_their_styles() {
    let lines = render_message(
        "**bold and *italic*** with `a_b`",
        80,
        Style::default().fg(Color::White),
    );
    let spans: Vec<_> = lines.iter().flat_map(|line| &line.spans).collect();
    assert!(spans.iter().any(|span| {
        span.text.contains("italic")
            && span
                .style
                .add_modifier
                .contains(Modifier::BOLD | Modifier::ITALIC)
    }));
    assert!(
        spans
            .iter()
            .any(|span| span.text == "a_b" && span.style.fg == Some(ACCENT))
    );
}

#[test]
fn code_preserves_blank_lines_and_unfinished_fences() {
    let lines = render_message("```rust\nfirst\n\nlast", 80, Style::default());
    let text: Vec<String> = lines
        .iter()
        .map(|line| line.spans.iter().map(|span| span.text.as_str()).collect())
        .collect();
    assert_eq!(text, ["rust", "│ first", "│ ", "│ last"]);
}

fn rendered(source: &str) -> Vec<String> {
    render_message(source, 80, Style::default())
        .iter()
        .map(|line| line.spans.iter().map(|span| span.text.as_str()).collect())
        .collect()
}

#[test]
fn unclosed_code_ends_with_its_list_item() {
    assert_eq!(
        rendered("- ```rust\n1. first"),
        ["• rust", "  │ ", "", "1. first"]
    );
}

#[test]
fn footnotes_keep_their_markers_and_unreferenced_definitions() {
    assert_eq!(
        rendered("claim[^1]\n\n[^1]: source\n\n[^unused]: aside"),
        ["claim[^1]", "", "[^1]: source", "", "[^unused]: aside"]
    );
}

#[test]
fn code_shows_only_the_language_and_keeps_its_last_blank_line() {
    assert_eq!(rendered("```rust ignore\nx\n\n```"), ["rust", "│ x", "│ "]);
}

#[test]
fn soft_and_hard_breaks_start_new_lines() {
    assert_eq!(rendered("a\nb  \nc\\\nd"), ["a", "b", "c", "d"]);
}

#[test]
fn task_items_show_their_checkbox_even_when_empty() {
    assert_eq!(
        rendered("- [x] done\n- [ ] todo\n- [ ]"),
        ["• [x] done", "• [ ] todo", "• [ ] "]
    );
}

#[test]
fn empty_task_items_fit_narrow_widths() {
    for width in 0..8 {
        for line in render_message("- [ ]", width, Style::default()) {
            let text: String = line.spans.iter().map(|span| span.text.as_str()).collect();
            assert!(crate::components::display_width(&text) <= width);
        }
    }
}

#[test]
fn footnotes_keep_their_text_when_the_marker_is_too_wide() {
    let label = "a-long-label";
    let source = format!("[^{label}]: source");
    for width in 1..=40 {
        let lines = render_message(&source, width, Style::default());
        let text: String = lines
            .iter()
            .flat_map(|line| &line.spans)
            .flat_map(|span| span.text.chars())
            .filter(|character| !character.is_whitespace())
            .collect();
        assert_eq!(text, format!("[^{label}]:source"), "width {width}");
        assert!(lines.iter().all(|line| {
            let line: String = line.spans.iter().map(|span| span.text.as_str()).collect();
            crate::components::display_width(&line) <= width
        }));
    }
}

#[test]
fn footnote_references_show_their_label_as_written() {
    assert_eq!(
        rendered("Claim[^Note].\n\n[^note]: Detail.\n[^NOTE]: See[^Note]."),
        [
            "Claim[^Note].",
            "",
            "[^note]: Detail.",
            "",
            "[^NOTE]: See[^Note]."
        ]
    );
}
