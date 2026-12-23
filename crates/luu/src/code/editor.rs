//! What is being typed: the text, the cursor in it, and what was sent before.

use unicode_width::UnicodeWidthChar;

/// The prompt's box. The cursor is a byte offset that is always on a character
/// boundary.
#[derive(Debug, Default)]
pub struct Editor {
    text: String,
    at: usize,
    sent: Vec<String>,
    /// Which of `sent` is on screen, and what was being typed before it.
    looking: Option<(usize, String)>,
}

impl Editor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.to_string();
        self.at = self.text.len();
    }

    /// Takes the text out, to be sent, and remembers it for the up arrow.
    pub fn take(&mut self) -> String {
        self.at = 0;
        self.looking = None;
        let text = std::mem::take(&mut self.text);
        if self.sent.last() != Some(&text) {
            self.sent.push(text.clone());
        }
        text
    }

    /// What was sent before this terminal was opened, the oldest first.
    pub fn remember(&mut self, mut before: Vec<String>) {
        // What is on screen from the history moves with it.
        if let Some((n, _)) = &mut self.looking {
            *n += before.len();
        }
        before.append(&mut self.sent);
        self.sent = before;
    }

    pub fn sent(&self) -> &[String] {
        &self.sent
    }

    /// The `@` being typed, and what follows it up to the cursor.
    pub fn mention(&self) -> Option<(usize, &str)> {
        let word = self.text[..self.at]
            .rfind(char::is_whitespace)
            .map_or(0, |at| {
                at + self.text[at..].chars().next().map_or(1, char::len_utf8)
            });
        let typed = self.text[word..self.at].strip_prefix('@')?;
        // In the middle of a word it is being moved over, not typed.
        let ended = self.text[self.at..]
            .chars()
            .next()
            .is_none_or(char::is_whitespace);
        ended.then_some((word, typed))
    }

    /// The `@` being typed, turned into `path`.
    pub fn complete(&mut self, path: &str) {
        let Some((from, _)) = self.mention() else {
            return;
        };
        let whole = match path.contains(char::is_whitespace) {
            true => format!("@\"{path}\" "),
            false => format!("@{path} "),
        };
        self.text.replace_range(from..self.at, &whole);
        self.at = from + whole.len();
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.at = 0;
        self.looking = None;
    }

    /// Typed or pasted. A paste's line ends are whatever the terminal sent.
    pub fn insert(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text.insert_str(self.at, &text);
        self.at += text.len();
    }

    /// A `\` before the cursor at the end of the text, turned into a new line:
    /// the way to write one in a terminal that sends the same byte for Enter
    /// and Shift-Enter.
    pub fn continued(&mut self) -> bool {
        if self.at != self.text.len() || !self.text.ends_with('\\') {
            return false;
        }
        self.text.pop();
        self.text.push('\n');
        true
    }

    fn before(&self) -> usize {
        self.text[..self.at]
            .char_indices()
            .next_back()
            .map_or(0, |(at, _)| at)
    }

    fn after(&self) -> usize {
        self.text[self.at..]
            .chars()
            .next()
            .map_or(self.at, |c| self.at + c.len_utf8())
    }

    fn word_before(&self) -> usize {
        let head = self.text[..self.at].trim_end();
        head.char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(at, c)| at + c.len_utf8())
    }

    fn word_after(&self) -> usize {
        let rest = &self.text[self.at..];
        let skipped = rest.len() - rest.trim_start().len();
        rest[skipped..]
            .find(char::is_whitespace)
            .map_or(self.text.len(), |found| self.at + skipped + found)
    }

    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |at| at + 1)
    }

    fn line_end(&self) -> usize {
        self.text[self.at..]
            .find('\n')
            .map_or(self.text.len(), |found| self.at + found)
    }

    pub fn left(&mut self) {
        self.at = self.before();
    }
    pub fn right(&mut self) {
        self.at = self.after();
    }
    pub fn word_left(&mut self) {
        self.at = self.word_before();
    }
    pub fn word_right(&mut self) {
        self.at = self.word_after();
    }
    pub fn home(&mut self) {
        self.at = self.line_start();
    }
    pub fn end(&mut self) {
        self.at = self.line_end();
    }

    pub fn backspace(&mut self) {
        let from = self.before();
        self.cut(from, self.at);
    }
    pub fn delete(&mut self) {
        let to = self.after();
        self.cut(self.at, to);
    }
    pub fn delete_word(&mut self) {
        let from = self.word_before();
        self.cut(from, self.at);
    }
    pub fn delete_to_start(&mut self) {
        let from = self.line_start();
        self.cut(from, self.at);
    }
    pub fn delete_to_end(&mut self) {
        let to = self.line_end();
        self.cut(self.at, to);
    }

    fn cut(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
    }

    /// Up a line, or to the prompt sent before this one from the first line.
    pub fn up(&mut self) {
        let start = self.line_start();
        if start > 0 {
            let column = self.text[start..self.at].chars().count();
            self.at = start - 1;
            self.at = self.line_start();
            self.along(column);
            return;
        }
        let next = match &self.looking {
            Some((0, _)) => return,
            Some((n, _)) => n - 1,
            None if self.sent.is_empty() => return,
            None => self.sent.len() - 1,
        };
        let draft = match self.looking.take() {
            Some((_, draft)) => draft,
            None => self.text.clone(),
        };
        let text = self.sent[next].clone();
        self.set(&text);
        self.looking = Some((next, draft));
    }

    /// Down a line, or back towards what was being typed from the last one.
    pub fn down(&mut self) {
        let end = self.line_end();
        if end < self.text.len() {
            let column = self.text[self.line_start()..self.at].chars().count();
            self.at = end + 1;
            self.along(column);
            return;
        }
        let Some((n, draft)) = self.looking.take() else {
            return;
        };
        match self.sent.get(n + 1).cloned() {
            Some(text) => {
                self.set(&text);
                self.looking = Some((n + 1, draft));
            }
            None => self.set(&draft),
        }
    }

    fn along(&mut self, columns: usize) {
        let end = self.line_end();
        for _ in 0..columns {
            if self.at < end {
                self.at = self.after();
            }
        }
    }

    /// The text in rows of at most `cols`, and where the cursor is in them.
    pub fn rows(&self, cols: usize) -> (Vec<String>, (usize, usize)) {
        let cols = cols.max(2);
        let (mut rows, mut width) = (vec![String::new()], 0);
        let mut cursor = (0, 0);
        for (at, c) in self.text.char_indices() {
            let wide = c.width().unwrap_or(0);
            if c != '\n' && width + wide > cols {
                rows.push(String::new());
                width = 0;
            }
            if at == self.at {
                cursor = (rows.len() - 1, width);
            }
            match c {
                '\n' => {
                    rows.push(String::new());
                    width = 0;
                }
                c => {
                    rows.last_mut().expect("never empty").push(c);
                    width += wide;
                }
            }
        }
        if self.at == self.text.len() {
            if width == cols {
                rows.push(String::new());
                width = 0;
            }
            cursor = (rows.len() - 1, width);
        }
        (rows, cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_and_wide_characters_are_moved_over_whole() {
        let mut editor = Editor::default();
        editor.insert("añade 日本 ya");
        editor.word_left();
        editor.backspace();
        editor.backspace();
        assert_eq!(editor.text(), "añade 日ya");
        editor.home();
        editor.right();
        editor.delete();
        assert_eq!(editor.text(), "aade 日ya");
        editor.end();
        editor.delete_word();
        assert_eq!(editor.text(), "aade ");
    }

    #[test]
    fn the_cursor_is_where_the_text_wrapped() {
        let mut editor = Editor::default();
        editor.insert("abcdef\ngh");
        assert_eq!(
            editor.rows(4),
            (vec!["abcd".into(), "ef".into(), "gh".into()], (2, 2))
        );
        editor.up();
        assert_eq!(editor.rows(4).1, (0, 2));
        // A full row has no cell left for the cursor: it is on the next.
        editor.clear();
        editor.insert("abcd");
        assert_eq!(editor.rows(4), (vec!["abcd".into(), "".into()], (1, 0)));
        // And a character two cells wide is not cut in two.
        editor.clear();
        editor.insert("abc日");
        assert_eq!(editor.rows(4).0, ["abc", "日"]);
    }

    #[test]
    fn what_was_sent_comes_back_and_so_does_the_draft() {
        let mut editor = Editor::default();
        for sent in ["one", "two"] {
            editor.insert(sent);
            editor.take();
        }
        editor.insert("dra");
        editor.up();
        editor.up();
        editor.up();
        assert_eq!(editor.text(), "one");
        editor.down();
        assert_eq!(editor.text(), "two");
        editor.down();
        assert_eq!(editor.text(), "dra");
    }
}
