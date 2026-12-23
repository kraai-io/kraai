use super::super::ChatHistory;
use super::*;

fn lines(texts: &[&str]) -> RenderedLines {
    texts
        .iter()
        .map(|text| ChatHistory::single_span_line((*text).to_owned(), Default::default()))
        .collect::<Vec<_>>()
        .into()
}

#[test]
fn a_row_is_found_again_in_the_same_layout() {
    let lines = lines(&["", "• one two", "", "───", "", "three", "four", ""]);
    for row in 0..=lines.len() {
        assert_eq!(lines.row_of(lines.place_of(row)), row);
    }
}

#[test]
fn a_row_is_found_by_its_text_after_wrapping() {
    let wide = lines(&["one two three", "", "four five six", "seven"]);
    let narrow = lines(&["one", "two", "three", "", "four", "five", "six", "seven"]);
    for (wide_row, narrow_row) in [(0, 0), (1, 3), (2, 4), (3, 7), (4, 8)] {
        assert_eq!(narrow.row_of(wide.place_of(wide_row)), narrow_row);
        assert_eq!(wide.row_of(narrow.place_of(narrow_row)), wide_row);
    }
    assert_eq!(wide.row_of(narrow.place_of(5)), 2);
}

#[test]
fn symbols_count_as_text_but_gutters_and_rules_do_not() {
    let wide = lines(&["│ ⡞ one", "══════", "────", "", "│ ⡤", "two"]);
    let narrow = lines(&["│ ⡞", "│ one", "═══", "═══", "──", "", "│ ⡤", "two"]);
    for (wide_row, narrow_row) in [(0, 0), (1, 2), (2, 4), (3, 5), (4, 6), (5, 7)] {
        assert_eq!(narrow.row_of(wide.place_of(wide_row)), narrow_row);
        assert_eq!(wide.row_of(narrow.place_of(narrow_row)), wide_row);
    }
}

#[test]
fn a_place_behind_the_text_is_the_end_of_the_lines() {
    let long = lines(&["one", "two", "", "", ""]);
    assert_eq!(lines(&["one", ""]).row_of(long.place_of(5)), 2);
    assert_eq!(lines(&[]).row_of(long.place_of(1)), 0);
}
