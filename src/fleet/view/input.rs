//! A text field with a cursor and readline-style editing, for the bottom input, the reply, the
//! find box and renames. Long lines wrap on screen ([`Input::rows`]); ↑/↓ move between those
//! rows ([`Input::up`], [`Input::down`]).

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Input {
    pub text: String,
    /// Cursor position in characters.
    pub cursor: usize,
    /// What the last deletion removed, for `yank`.
    killed: String,
}

impl Input {
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// What [`Self::yank`] puts back.
    pub fn killed(&self) -> &str {
        &self.killed
    }

    /// Nothing typed, with `killed` to put back.
    pub fn after(killed: String) -> Input {
        Input {
            killed,
            ..Input::default()
        }
    }

    /// Replace the text; the cursor goes to the end.
    pub fn set(&mut self, text: &str) {
        self.text = text.to_owned();
        self.cursor = self.len();
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    fn chars(&self) -> Vec<char> {
        self.text.chars().collect()
    }

    fn byte(&self, at: usize) -> usize {
        self.text
            .char_indices()
            .nth(at)
            .map_or(self.text.len(), |(b, _)| b)
    }

    /// Claude Code's `\` then Enter: when a `\` is just before the cursor, it becomes a new
    /// line. Whether it did.
    pub fn continue_line(&mut self) -> bool {
        if self.cursor == 0 || self.text.chars().nth(self.cursor - 1) != Some('\\') {
            return false;
        }
        let at = self.byte(self.cursor - 1);
        self.text.replace_range(at..at + 1, "\n");
        true
    }

    pub fn insert(&mut self, c: char) {
        let at = self.byte(self.cursor);
        self.text.insert(at, c);
        self.cursor += 1;
    }

    /// Put in pasted `text`. Pasted terminal output can carry tabs and escapes that don't draw: tabs
    /// become spaces, other control characters are dropped.
    pub fn paste(&mut self, text: &str, single_line: bool) {
        for c in text.chars() {
            match c {
                '\t' => self.insert(' '),
                '\n' if single_line => self.insert(' '),
                '\n' => self.insert('\n'),
                c if c.is_control() => {}
                c => self.insert(c),
            }
        }
    }

    /// Put `text` on lines of its own at byte `at`, which is the start or the end of what was put there
    /// before. The cursor stays where it is in what was typed.
    pub fn put_line(&mut self, at: usize, text: &str) {
        let rest = &self.text[at..];
        let lead = if at > 0 { "\n" } else { "" };
        let tail = match rest.is_empty() || rest.starts_with('\n') {
            true => "",
            false => "\n",
        };
        let new = format!("{lead}{text}{tail}");
        let before = self.text[..at].chars().count();
        self.text.insert_str(at, &new);
        if self.cursor >= before {
            self.cursor += new.chars().count();
        }
    }

    /// Remove characters `from..to`, remembering them (unless there were none).
    fn kill(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let (b0, b1) = (self.byte(from), self.byte(to));
        self.killed = self.text.drain(b0..b1).collect();
        self.cursor = from;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            let c = self.cursor;
            self.kill(c - 1, c);
        }
    }

    pub fn delete(&mut self) {
        let c = self.cursor;
        if c < self.len() {
            self.kill(c, c + 1);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.len());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.len();
    }

    /// Start of the word before the cursor.
    fn word_start(&self) -> usize {
        let chars = self.chars();
        let mut i = self.cursor.min(chars.len());
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    /// End of the word at or after the cursor.
    fn word_end(&self) -> usize {
        let chars = self.chars();
        let mut i = self.cursor.min(chars.len());
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end();
    }

    pub fn delete_word_back(&mut self) {
        let from = self.word_start();
        self.kill(from, self.cursor);
    }

    pub fn delete_to_start(&mut self) {
        self.kill(0, self.cursor);
    }

    pub fn delete_to_end(&mut self) {
        let len = self.len();
        self.kill(self.cursor, len);
    }

    /// Empty the field (Esc, or sending it), keeping the text for `yank`.
    pub fn clear(&mut self) {
        let len = self.len();
        self.kill(0, len);
    }

    /// The rows the text shows on, wrapped at `room` columns: each logical line (split at
    /// `\n`) breaks after a space where it can. Ranges in characters, the `\n` in none.
    pub fn rows(&self, room: usize) -> Vec<(usize, usize)> {
        let chars = self.chars();
        let mut rows = Vec::new();
        let mut at = 0;
        for logical in self.text.split('\n') {
            let len = logical.chars().count();
            rows.extend(
                wrap_row(&chars[at..at + len], room.max(1))
                    .into_iter()
                    .map(|(a, b)| (at + a, at + b)),
            );
            at += len + 1;
        }
        rows
    }

    /// The row the cursor is on: the last one starting at or before it.
    fn row_of(rows: &[(usize, usize)], cursor: usize) -> usize {
        rows.iter().rposition(|(a, _)| *a <= cursor).unwrap_or(0)
    }

    /// Move the cursor to the row above, at the same column (or the row's end when shorter), as
    /// Claude Code's prompt does with rows wrapped at `room`. `false`, without moving, on the
    /// first row: the key is then the list's.
    pub fn up(&mut self, room: usize) -> bool {
        self.move_row(room, false)
    }

    /// [`Self::up`], to the row below; `false` on the last row.
    pub fn down(&mut self, room: usize) -> bool {
        self.move_row(room, true)
    }

    fn move_row(&mut self, room: usize, down: bool) -> bool {
        let rows = self.rows(room);
        let cursor = self.cursor.min(self.len());
        let r = Self::row_of(&rows, cursor);
        let to = match (down, r) {
            (false, 0) => return false,
            (false, r) => r - 1,
            (true, r) if r + 1 >= rows.len() => return false,
            (true, r) => r + 1,
        };
        let chars = self.chars();
        let col = columns(&chars[rows[r].0..cursor]);
        let (a, b) = rows[to];
        // A wrapped row's end is the next row's start: stop just before it.
        let last = match rows.get(to + 1) {
            Some((next, _)) if *next == b && b > a => b - 1,
            _ => b,
        };
        // The last place at or before that column.
        let at = (a..=last).take_while(|i| columns(&chars[a..*i]) <= col);
        self.cursor = at.last().unwrap_or(a);
        true
    }

    /// The row of `rows` ([`Self::rows`]) the cursor is on, and the columns before it there.
    pub fn cursor_in(&self, rows: &[(usize, usize)]) -> (usize, usize) {
        let chars = self.chars();
        let cursor = self.cursor.min(chars.len());
        let row = Self::row_of(rows, cursor);
        (row, columns(&chars[rows[row].0..cursor]))
    }

    /// The part of the text in one line of `width` columns that has the cursor in it, led and ended
    /// by `…` where more was cut, and the cursor's column in it.
    pub fn in_line(&self, width: usize) -> (String, usize) {
        let chars = self.chars();
        let cursor = self.cursor.min(chars.len());
        let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
        if columns(&chars) <= width {
            return (self.text.clone(), columns(&chars[..cursor]));
        }
        if cursor < chars.len() && columns(&chars[..=cursor]) < width {
            let col = columns(&chars[..cursor]);
            return (super::news::cut(&self.text, width), col);
        }
        // As much before the cursor as fits with a `…` on each side, or all to the end.
        let fits = |a: &usize, b: usize, room: usize| columns(&chars[*a..b]) <= room;
        let room = width.saturating_sub(1);
        let tail = (0..=chars.len()).find(|a| fits(a, chars.len(), room));
        let tail = tail.unwrap_or(chars.len());
        if tail <= cursor {
            let col = 1 + columns(&chars[tail..cursor]);
            return (format!("…{}", text(tail, chars.len())), col);
        }
        let from = (0..=cursor).find(|a| fits(a, cursor, room.saturating_sub(3)));
        let from = from.unwrap_or(cursor);
        let col = 1 + columns(&chars[from..cursor]);
        let rest = super::news::cut(&text(from, chars.len()), room);
        (format!("…{rest}"), col)
    }

    /// Insert what was last deleted or cleared at the cursor.
    pub fn yank(&mut self) {
        for c in self.killed.clone().chars() {
            self.insert(c);
        }
    }
}

/// The columns `chars` take on a row.
fn columns(chars: &[char]) -> usize {
    match chars.iter().all(char::is_ascii) {
        true => chars.len(),
        false => chars.iter().collect::<String>().width(),
    }
}

/// The columns `c` can take at most: a variation selector can make the one before it wider.
fn at_most(c: char) -> usize {
    match c {
        '\u{fe0f}' => 1,
        c => c.width().unwrap_or(0),
    }
}

/// Row ranges of one line wrapped at `room` columns, breaking after a space where it can.
pub fn wrap_row(line: &[char], room: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut start = 0;
    loop {
        let mut used = 0;
        let over = (start..line.len()).find(|&i| {
            used += at_most(line[i]);
            used > room
        });
        let Some(over) = over else {
            break;
        };
        // One at least, however wide it is.
        let hard = over.max(start + 1);
        let cut = line[start..hard]
            .iter()
            .rposition(|c| *c == ' ')
            .map_or(hard, |i| start + i + 1);
        out.push((start, cut));
        start = cut;
    }
    out.push((start, line.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(text: &str) -> Input {
        let mut i = Input::default();
        i.set(text);
        i
    }

    #[test]
    fn typing_and_moving_edit_in_the_middle() {
        let mut i = input("héllo");
        i.left();
        i.left();
        i.insert('X');
        assert_eq!(i.text, "hélXlo");
        assert_eq!(i.cursor, 4);
        i.backspace();
        i.delete();
        assert_eq!(i.text, "hélo");
        i.home();
        i.backspace();
        assert_eq!(i.text, "hélo");
        i.end();
        i.delete();
        assert_eq!((i.text.as_str(), i.cursor), ("hélo", 4));
        i.right();
        assert_eq!(i.cursor, 4);
    }

    #[test]
    fn words_move_and_delete_back() {
        let mut i = input("fix  the login bug");
        i.word_left();
        assert_eq!(i.cursor, 15);
        i.word_left();
        assert_eq!(i.cursor, 9);
        i.word_right();
        assert_eq!(i.cursor, 14);
        i.delete_word_back();
        assert_eq!(i.text, "fix  the  bug");
        i.end();
        i.delete_word_back();
        i.delete_word_back();
        assert_eq!(i.text, "fix  ");
        i.delete_word_back();
        assert_eq!(i.text, "");
        i.delete_word_back();
        assert_eq!(i.text, "");
    }

    #[test]
    fn kill_to_edges_and_yank_restore() {
        let mut i = input("one two three");
        i.cursor = 7;
        i.delete_to_end();
        assert_eq!(i.text, "one two");
        i.delete_to_start();
        assert_eq!(i.text, "");
        i.yank();
        assert_eq!(i.text, "one two");
        i.clear();
        assert!(i.is_empty());
        i.clear();
        i.yank();
        assert_eq!(i.text, "one two");
        assert_eq!(i.cursor, 7);
    }

    #[test]
    fn up_and_down_move_between_lines_keeping_the_column() {
        let mut i = input("first line\nab\nthird line");
        // At the end of the last line.
        assert!(i.up(80));
        assert_eq!(i.cursor, 13, "clamped to the end of `ab`");
        assert!(i.up(80));
        assert_eq!(i.cursor, 2, "back at column 2 of the first line");
        assert!(!i.up(80), "the first line hands ↑ on");
        assert_eq!(i.cursor, 2);
        assert!(i.down(80));
        assert_eq!(i.cursor, 13);
        assert!(i.down(80));
        assert_eq!(i.cursor, 16);
        assert!(!i.down(80), "the last line hands ↓ on");
        // One line: nothing to move between.
        let mut one = input("just one");
        assert!(!one.up(80) && !one.down(80));
        assert!(!Input::default().up(80));
    }

    #[test]
    fn up_and_down_follow_wrapped_rows() {
        // 12 a row, as drawn: `fix the ` / `slow login ` / `test`.
        let mut i = input("fix the slow login test");
        assert_eq!(i.rows(12), [(0, 8), (8, 19), (19, 23)]);
        i.cursor = 21;
        assert!(i.up(12));
        assert_eq!(i.cursor, 10);
        assert!(i.up(12));
        assert_eq!(i.cursor, 2);
        assert!(!i.up(12));
        assert!(i.down(12) && i.down(12));
        assert_eq!(i.cursor, 21);
        assert!(!i.down(12));
        // A shorter row below: its end.
        i.cursor = 18;
        assert!(i.down(12));
        assert_eq!(i.cursor, 23);
        // A shorter wrapped row above: before its last character, which starts the next row.
        i.cursor = 18;
        assert!(i.up(12));
        assert_eq!(i.cursor, 7);
        // Hard-cut rows (no space).
        let mut i = input("abcdefgh");
        i.cursor = 7;
        assert!(i.up(4));
        assert_eq!(i.cursor, 3);
    }
}
