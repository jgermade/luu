//! The part of the terminal that is redrawn, below the part that is not.
//!
//! What is finished is printed once and belongs to the terminal from then on:
//! its scrollback, its search, its selection. Only the last rows, the reply as
//! it arrives, a question, the prompt's box, are cleared and drawn again.

use std::io::Write;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// The rows to redraw, and the cell the cursor is left in.
#[derive(Debug, Default)]
pub struct Live {
    pub rows: Vec<String>,
    pub cursor: (usize, usize),
}

#[derive(Debug, Default)]
pub struct Screen {
    /// How wide each row drawn last was, down to the cursor's.
    above: Vec<usize>,
}

impl Screen {
    /// Prints `done` where the live rows were and draws those again under it.
    pub fn draw(
        &mut self,
        out: &mut impl Write,
        done: &[String],
        mut live: Live,
        (cols, lines): (usize, usize),
    ) -> std::io::Result<()> {
        // Rows scrolled off the top could not be cleared again.
        let room = lines.saturating_sub(1).max(1);
        if live.rows.len() > room {
            let gone = live.rows.len() - room;
            live.rows.drain(..gone);
            live.cursor.0 = live.cursor.0.saturating_sub(gone);
        }
        // Synchronized, where the terminal can: no half-drawn frame.
        write!(out, "\x1b[?2026h\x1b[?25l")?;
        self.home(out, cols)?;
        for line in done {
            write!(out, "{line}\r\n")?;
        }
        for (n, row) in live.rows.iter().enumerate() {
            if n > 0 {
                write!(out, "\r\n")?;
            }
            write!(out, "{row}")?;
        }
        let (row, column) = live.cursor;
        let below = live.rows.len().saturating_sub(row + 1);
        if below > 0 {
            write!(out, "\x1b[{below}A")?;
        }
        write!(out, "\r")?;
        if column > 0 {
            write!(out, "\x1b[{column}C")?;
        }
        write!(out, "\x1b[?25h\x1b[?2026l")?;
        self.above = live.rows.iter().take(row).map(|row| width(row)).collect();
        out.flush()
    }

    /// Clears the live rows and leaves the cursor where they began. A terminal
    /// made narrower since has wrapped them, so they are counted again.
    pub fn home(&mut self, out: &mut impl Write, cols: usize) -> std::io::Result<()> {
        let up: usize = self
            .above
            .drain(..)
            .map(|width| width.div_ceil(cols.max(1)).max(1))
            .sum();
        if up > 0 {
            write!(out, "\x1b[{up}A")?;
        }
        write!(out, "\r\x1b[J")
    }
}

/// Text from a model, a tool or a file, safe to print: a control character is
/// shown and not obeyed, or a file's content could move the cursor, rename the
/// window or draw over the question a person is about to answer. The characters
/// that reorder a line are shown too, since what is read there is approved.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\r' => {}
            '\t' => out.push_str("    "),
            c if c.is_control()
                || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}' | '\u{feff}') =>
            {
                out.extend(c.escape_unicode());
            }
            c => out.push(c),
        }
    }
    out
}

/// The cells `text` takes, its colours aside.
pub fn width(text: &str) -> usize {
    let mut cells = 0;
    let mut rest = text;
    while let Some(at) = rest.find('\x1b') {
        cells += rest[..at].width();
        rest = match rest[at..].find('m') {
            Some(end) => &rest[at + end + 1..],
            None => "",
        };
    }
    cells + rest.width()
}

/// Plain text cut to `cols` cells, with `…` where it was cut.
pub fn cut(text: &str, cols: usize) -> String {
    if text.width() <= cols {
        return text.to_string();
    }
    let mut out = String::new();
    let mut cells = 0;
    for c in text.chars() {
        cells += c.width().unwrap_or(0);
        if cells >= cols {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// Plain text in rows of at most `cols` cells.
pub fn wrap(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(2);
    let (mut rows, mut cells) = (vec![String::new()], 0);
    for c in text.chars() {
        let wide = c.width().unwrap_or(0);
        if cells + wide > cols {
            rows.push(String::new());
            cells = 0;
        }
        rows.last_mut().expect("never empty").push(c);
        cells += wide;
    }
    rows
}

pub fn dim(text: &str) -> String {
    format!("\x1b[2m{text}\x1b[0m")
}
pub fn bold(text: &str) -> String {
    format!("\x1b[1m{text}\x1b[0m")
}
pub fn green(text: &str) -> String {
    format!("\x1b[32m{text}\x1b[0m")
}
pub fn red(text: &str) -> String {
    format!("\x1b[31m{text}\x1b[0m")
}
pub fn yellow(text: &str) -> String {
    format!("\x1b[33m{text}\x1b[0m")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_file_says_is_shown_and_not_obeyed() {
        assert_eq!(plain("a\x1b[2Jb\tc\r\n"), "a\\u{1b}[2Jb    c\n");
        assert_eq!(plain("rm \u{202e}x"), "rm \\u{202e}x");
        assert_eq!(plain("añade 日本"), "añade 日本");
    }

    #[test]
    fn the_live_rows_are_cleared_as_they_wrapped() {
        let mut screen = Screen::default();
        let mut out = Vec::new();
        let live = |rows: &[&str], cursor| Live {
            rows: rows.iter().map(|row| row.to_string()).collect(),
            cursor,
        };
        screen
            .draw(
                &mut out,
                &[],
                live(&[&"x".repeat(30), "> "], (1, 2)),
                (40, 10),
            )
            .unwrap();
        // Half as wide now, so the first row takes two.
        out.clear();
        screen
            .draw(&mut out, &["done".into()], live(&["> "], (0, 2)), (20, 10))
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\x1b[2A\r\x1b[Jdone\r\n> "), "{text:?}");
    }

    #[test]
    fn colours_take_no_cells() {
        assert_eq!(width(&dim("日本 a")), 6);
        assert_eq!(cut("abcdef", 4), "abc…");
        assert_eq!(wrap("abcdef", 4), ["abcd", "ef"]);
    }
}
