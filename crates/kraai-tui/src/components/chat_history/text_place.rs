use super::{RenderedLine, RenderedLines};

/// A row given by the text before it, which finds the row again in a layout of another width.
///
/// It leaves out spaces and the lines of gutters, tables and rules, because their number depends on
/// the width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextPlace {
    text: usize,
    blank_rows: usize,
}

impl RenderedLines {
    pub(crate) fn place_of(&self, row: usize) -> TextPlace {
        let mut place = TextPlace {
            text: 0,
            blank_rows: 0,
        };
        for line in self.iter().take(row) {
            match text_len(line) {
                0 => place.blank_rows += 1,
                len => {
                    place.text += len;
                    place.blank_rows = 0;
                }
            }
        }
        place
    }

    pub(crate) fn row_of(&self, place: TextPlace) -> usize {
        let mut text = 0;
        let mut first_blank = 0;
        for (row, line) in self.iter().enumerate() {
            let len = text_len(line);
            if len == 0 {
                continue;
            }
            if text == place.text {
                return row.min(first_blank + place.blank_rows);
            }
            if text + len > place.text {
                return row;
            }
            text += len;
            first_blank = row + 1;
        }
        self.len().min(first_blank + place.blank_rows)
    }
}

fn text_len(line: &RenderedLine) -> usize {
    line.spans
        .iter()
        .flat_map(|span| span.text.chars())
        .filter(|character| {
            !character.is_whitespace() && !matches!(character, '│' | '┆' | '─' | '┼')
        })
        .count()
}

#[cfg(test)]
mod tests;
