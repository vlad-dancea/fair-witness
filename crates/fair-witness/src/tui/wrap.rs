use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// Wraps `line` to `width` columns at spaces where it can, mid-word where it must, keeping each
/// span's style. Rows after the first start `indent` columns in, or half the width if that is
/// less, so that the text under it still has room.
pub fn wrap(line: &Line<'static>, width: usize, indent: usize) -> Vec<Line<'static>> {
    let indent = indent.min(width / 2);
    let chars: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
        .collect();
    let mut rows = Vec::new();
    let mut row = Row::new(0);
    let mut rest = chars.as_slice();
    while !rest.is_empty() {
        // A word comes with the spaces before it.
        let spaces = rest.iter().take_while(|(c, _)| *c == ' ').count();
        let end = spaces + rest[spaces..].iter().take_while(|(c, _)| *c != ' ').count();
        if end == spaces {
            // Only spaces are left, and a row does not end in spaces.
            break;
        }
        let (mut word, after) = rest.split_at(end);
        rest = after;
        let word_width: usize = word.iter().map(|(c, _)| c.width().unwrap_or(0)).sum();
        if row.width + word_width > width && row.has_text {
            rows.push(row.into_line());
            row = Row::new(indent);
            word = &word[spaces..];
        }
        for &(c, style) in word {
            let c_width = c.width().unwrap_or(0);
            if row.width + c_width > width && row.width > indent {
                rows.push(row.into_line());
                row = Row::new(indent);
            }
            row.push(c, c_width, style);
        }
    }
    rows.push(row.into_line());
    rows
}

struct Row {
    spans: Vec<Span<'static>>,
    width: usize,
    has_text: bool,
}

impl Row {
    fn new(indent: usize) -> Self {
        let spans = if indent == 0 {
            Vec::new()
        } else {
            vec![Span::raw(" ".repeat(indent))]
        };
        Self {
            spans,
            width: indent,
            has_text: false,
        }
    }

    fn push(&mut self, c: char, c_width: usize, style: Style) {
        match self.spans.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push(c),
            _ => self.spans.push(Span::styled(c.to_string(), style)),
        }
        self.width += c_width;
        self.has_text |= !c.is_whitespace();
    }

    /// The row without the spaces at its end.
    fn into_line(mut self) -> Line<'static> {
        while let Some(last) = self.spans.last_mut() {
            let kept = last.content.trim_end().len();
            last.content.to_mut().truncate(kept);
            if !last.content.is_empty() {
                break;
            }
            self.spans.pop();
        }
        Line::from(self.spans)
    }
}

#[cfg(test)]
mod tests {
    use ratatui::style::Stylize;

    use super::*;

    fn rows(line: Line<'static>, width: usize, indent: usize) -> Vec<String> {
        wrap(&line, width, indent)
            .iter()
            .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
            .collect()
    }

    #[test]
    fn wraps_under_the_start_of_the_text() {
        assert_eq!(
            rows(Line::from("  one two three four"), 10, 2),
            ["  one two", "  three", "  four"]
        );
        let keyed = Line::from(vec!["path: ".bold(), Span::raw("a b c d e")]);
        assert_eq!(rows(keyed, 14, 6), ["path: a b c d", "      e"]);
    }

    #[test]
    fn breaks_words_longer_than_a_line() {
        assert_eq!(rows(Line::from("abcdefghij"), 4, 0), ["abcd", "efgh", "ij"]);
    }

    #[test]
    fn starts_a_word_longer_than_a_row_on_a_row_of_its_own_under_the_key() {
        let keyed = Line::from(vec!["path: ".bold(), Span::raw("data/participants.csv")]);
        assert_eq!(
            rows(keyed, 20, 6),
            ["path:", "      data/participa", "      nts.csv"]
        );
    }

    #[test]
    fn keeps_short_lines_and_blank_lines() {
        assert_eq!(rows(Line::from("short"), 10, 0), ["short"]);
        assert_eq!(rows(Line::from(""), 10, 0), [""]);
    }

    #[test]
    fn leaves_the_spaces_at_the_end_of_a_row_off_it() {
        assert_eq!(rows(Line::from("abcd  "), 4, 0), ["abcd"]);
        assert_eq!(rows(Line::from("ab cd"), 3, 0), ["ab", "cd"]);
    }

    #[test]
    fn keeps_the_style_of_each_span_across_rows() {
        let line = Line::from(vec!["ab ".red(), "cd ef".blue()]);
        assert_eq!(
            wrap(&line, 5, 0),
            [
                Line::from(vec!["ab ".red(), "cd".blue()]),
                Line::from("ef".blue())
            ]
        );
    }
}
