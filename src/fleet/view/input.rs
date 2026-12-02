//! A one-line text field with a cursor and readline-style editing, for the bottom input and the
//! find box.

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

    /// Insert what was last deleted or cleared at the cursor.
    pub fn yank(&mut self) {
        for c in self.killed.clone().chars() {
            self.insert(c);
        }
    }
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
}
