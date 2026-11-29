//! A small multi-line text editor: word wrapping at a given width, cursor movement across wrapped
//! rows, and the editing keys a prompt needs.

use std::ops::Range;

#[derive(Debug, Clone, Default)]
pub struct TextArea {
    chars: Vec<char>,
    /// Cursor position as an index into `chars`, between 0 and `chars.len()`.
    cursor: usize,
    /// Column the cursor tries to return to when moving up and down.
    want_col: Option<usize>,
    /// Width used for wrapping, set by the last draw; vertical movement follows it.
    width: usize,
    /// First visible row.
    pub scroll: usize,
}

impl TextArea {
    pub fn with_text(text: &str) -> Self {
        let chars: Vec<char> = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .chars()
            .collect();
        Self {
            cursor: chars.len(),
            chars,
            want_col: None,
            width: 80,
            scroll: 0,
        }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn is_blank(&self) -> bool {
        self.chars.iter().all(|c| c.is_whitespace())
    }

    /// The character just before the cursor.
    pub fn before_cursor(&self) -> Option<char> {
        self.cursor.checked_sub(1).map(|i| self.chars[i])
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor, c);
        self.cursor += 1;
        self.want_col = None;
    }

    /// Inserts pasted text; line endings are normalized to `\n`.
    pub fn insert_str(&mut self, s: &str) {
        for c in s.replace("\r\n", "\n").replace('\r', "\n").chars() {
            self.insert(c);
        }
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
        self.want_col = None;
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
        self.want_col = None;
    }

    /// Deletes the word before the cursor (and any spaces between).
    pub fn delete_word(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.backspace();
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.backspace();
        }
    }

    /// Deletes from the start of the current line to the cursor.
    pub fn delete_to_line_start(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1] != '\n' {
            self.backspace();
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
        self.want_col = None;
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.chars.len());
        self.want_col = None;
    }

    pub fn word_left(&mut self) {
        while self.cursor > 0 && self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        while self.cursor > 0 && !self.chars[self.cursor - 1].is_whitespace() {
            self.cursor -= 1;
        }
        self.want_col = None;
    }

    pub fn word_right(&mut self) {
        let n = self.chars.len();
        while self.cursor < n && self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        while self.cursor < n && !self.chars[self.cursor].is_whitespace() {
            self.cursor += 1;
        }
        self.want_col = None;
    }

    pub fn rows(&self, width: usize) -> Vec<Range<usize>> {
        wrap(&self.chars, width)
    }

    /// The cursor's (row, column) for the given wrapping width.
    pub fn cursor_pos(&self, width: usize) -> (usize, usize) {
        let rows = self.rows(width);
        locate(&rows, self.cursor)
    }

    pub fn home(&mut self) {
        let rows = self.rows(self.width);
        let (r, _) = locate(&rows, self.cursor);
        self.cursor = rows[r].start;
        self.want_col = None;
    }

    pub fn end(&mut self) {
        let rows = self.rows(self.width);
        let (r, _) = locate(&rows, self.cursor);
        self.cursor = row_end(&rows, r);
        self.want_col = None;
    }

    pub fn up(&mut self) {
        self.vertical(-1);
    }

    pub fn down(&mut self) {
        self.vertical(1);
    }

    fn vertical(&mut self, delta: isize) {
        let rows = self.rows(self.width);
        let (r, c) = locate(&rows, self.cursor);
        let want = *self.want_col.get_or_insert(c);
        let target = r as isize + delta;
        if target < 0 || target as usize >= rows.len() {
            return;
        }
        let t = target as usize;
        let len = row_end(&rows, t) - rows[t].start;
        self.cursor = rows[t].start + want.min(len);
    }

    /// Records the wrapping width and keeps the cursor's row inside a `height`-row window.
    pub fn fit(&mut self, width: usize, height: usize) {
        self.width = width.max(2);
        let (r, _) = self.cursor_pos(self.width);
        if r < self.scroll {
            self.scroll = r;
        } else if height > 0 && r >= self.scroll + height {
            self.scroll = r + 1 - height;
        }
    }
}

/// Splits text into visual rows no wider than `width - 1` (one column is left for the cursor),
/// breaking at spaces when it can. Each range excludes the newline that ends a hard line.
pub fn wrap(chars: &[char], width: usize) -> Vec<Range<usize>> {
    let width = width.saturating_sub(1).max(1);
    let mut rows = vec![];
    let mut start = 0;
    loop {
        let end = chars[start..]
            .iter()
            .position(|c| *c == '\n')
            .map_or(chars.len(), |p| start + p);
        let mut s = start;
        loop {
            if end - s <= width {
                rows.push(s..end);
                break;
            }
            let limit = s + width;
            let e = (s..limit)
                .rev()
                .find(|&i| chars[i] == ' ')
                .map(|i| i + 1)
                .filter(|&b| b > s)
                .unwrap_or(limit);
            rows.push(s..e);
            s = e;
        }
        if end >= chars.len() {
            break;
        }
        start = end + 1;
    }
    rows
}

/// Whether row `r` is cut by wrapping, not by a newline.
fn soft(rows: &[Range<usize>], r: usize) -> bool {
    rows.get(r + 1).is_some_and(|n| n.start == rows[r].end)
}

/// Where the cursor sits at the end of row `r`: before the wrap point for a wrapped row.
fn row_end(rows: &[Range<usize>], r: usize) -> usize {
    let end = rows[r].end;
    if soft(rows, r) && end > rows[r].start {
        end - 1
    } else {
        end
    }
}

fn locate(rows: &[Range<usize>], cursor: usize) -> (usize, usize) {
    for (r, row) in rows.iter().enumerate() {
        let last_of_line = !soft(rows, r);
        if cursor < row.end || (cursor == row.end && last_of_line) {
            return (r, cursor.saturating_sub(row.start));
        }
    }
    let r = rows.len() - 1;
    (r, cursor.saturating_sub(rows[r].start))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(text: &str, width: usize) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        wrap(&chars, width)
            .into_iter()
            .map(|r| chars[r].iter().collect())
            .collect()
    }

    #[test]
    fn short_lines_are_untouched_and_newlines_start_rows() {
        assert_eq!(rows_of("one\ntwo", 20), ["one", "two"]);
        assert_eq!(rows_of("", 20), [""]);
        assert_eq!(rows_of("a\n\nb", 20), ["a", "", "b"]);
        assert_eq!(rows_of("a\n", 20), ["a", ""]);
    }

    #[test]
    fn long_lines_wrap_at_spaces() {
        assert_eq!(
            rows_of("the quick brown fox jumps", 11),
            ["the quick ", "brown fox ", "jumps"]
        );
    }

    #[test]
    fn words_longer_than_the_width_are_split() {
        assert_eq!(rows_of("abcdefghijkl", 6), ["abcde", "fghij", "kl"]);
    }

    #[test]
    fn no_row_is_wider_than_the_width_minus_the_cursor_column() {
        let text = "word ".repeat(40) + &"x".repeat(50);
        for w in [8usize, 20, 33] {
            for r in rows_of(&text, w) {
                assert!(r.chars().count() < w, "{w}: {r:?}");
            }
        }
    }

    #[test]
    fn typing_and_deleting() {
        let mut t = TextArea::default();
        t.insert_str("hello wrld");
        t.left();
        t.left();
        t.left();
        t.insert('o');
        assert_eq!(t.text(), "hello world");
        t.backspace();
        t.delete();
        assert_eq!(t.text(), "hello wld");
    }

    #[test]
    fn pasted_text_keeps_its_lines_and_drops_carriage_returns() {
        let mut t = TextArea::default();
        t.insert_str("a\r\nb\rc\nd");
        assert_eq!(t.text(), "a\nb\nc\nd");
        assert_eq!(t.cursor_pos(40), (3, 1));
    }

    #[test]
    fn word_deletion_and_line_deletion() {
        let mut t = TextArea::with_text("one two  three");
        t.delete_word();
        assert_eq!(t.text(), "one two  ");
        t.delete_word();
        assert_eq!(t.text(), "one ");
        let mut t = TextArea::with_text("keep\nremove me");
        t.delete_to_line_start();
        assert_eq!(t.text(), "keep\n");
    }

    #[test]
    fn word_movement() {
        let mut t = TextArea::with_text("alpha beta  gamma");
        t.word_left();
        assert_eq!(t.cursor_pos(80), (0, 12));
        t.word_left();
        assert_eq!(t.cursor_pos(80), (0, 6));
        t.word_right();
        assert_eq!(t.cursor_pos(80), (0, 10));
    }

    #[test]
    fn up_and_down_follow_wrapped_rows_and_remember_the_column() {
        let mut t = TextArea::with_text("aaaa bbbb cccc\nd\neeeeeeeeee");
        t.fit(11, 10);
        let rows = t.rows(11);
        assert_eq!(rows.len(), 4, "{rows:?}");
        t.cursor = 7;
        assert_eq!(t.cursor_pos(11), (0, 7));
        t.down();
        assert_eq!(
            t.cursor_pos(11),
            (1, 4),
            "the second wrapped row is only 4 long"
        );
        t.down();
        assert_eq!(t.cursor_pos(11), (2, 1), "'d' is one char");
        t.down();
        assert_eq!(t.cursor_pos(11), (3, 7), "the column is remembered");
        t.up();
        t.up();
        t.up();
        assert_eq!(t.cursor_pos(11), (0, 7));
        t.up();
        assert_eq!(t.cursor_pos(11), (0, 7), "no row above");
    }

    #[test]
    fn home_and_end_work_on_the_visual_row() {
        let mut t = TextArea::with_text("aaaa bbbb cccc");
        t.fit(11, 10);
        t.cursor = 12;
        t.home();
        assert_eq!(t.cursor_pos(11), (1, 0));
        t.end();
        assert_eq!(t.cursor_pos(11), (1, 4));
        t.cursor = 3;
        t.end();
        assert_eq!(
            t.cursor_pos(11),
            (0, 9),
            "before the wrap point, not on the next row"
        );
    }

    #[test]
    fn fit_scrolls_to_keep_the_cursor_visible() {
        let mut t = TextArea::with_text(&"line\n".repeat(30));
        t.fit(20, 5);
        assert_eq!(t.scroll, 26);
        t.cursor = 0;
        t.fit(20, 5);
        assert_eq!(t.scroll, 0);
    }

    #[test]
    fn blank_means_only_whitespace() {
        assert!(TextArea::with_text(" \n ").is_blank());
        assert!(!TextArea::with_text(" x").is_blank());
    }
}
