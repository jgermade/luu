//! A model's reply as it streams, turned into the lines a person reads.
//!
//! Under the fenced transport a call is text in the reply, and so is the
//! thinking of a model that thinks. Neither is prose: a call is drawn when the
//! server says it was made, and thinking is said in one line. What only looked
//! like a call is printed after all, so nothing the model said is lost.

use agent_core::tools::parse_call;

const HELD: [(&str, &str); 4] = [
    ("<think>", "</think>"),
    ("<tool_call>", "</tool_call>"),
    ("```tool", "```"),
    ("```json", "```"),
];

#[derive(Debug, PartialEq)]
pub enum Piece {
    /// A whole line of prose.
    Line(String),
    /// The model thought, this many words.
    Thought(usize),
}

#[derive(Debug, Default)]
pub struct Reply {
    /// What has arrived and is neither printed nor dropped.
    rest: String,
    /// Which of [`HELD`] `rest` starts with, once one opened.
    held: Option<usize>,
}

impl Reply {
    pub fn push(&mut self, text: &str) -> Vec<Piece> {
        self.rest.push_str(text);
        let mut out = Vec::new();
        loop {
            if let Some(n) = self.held {
                let (open, close) = HELD[n];
                let Some(found) = self.rest[open.len()..].find(close) else {
                    return out;
                };
                let block: String = self
                    .rest
                    .drain(..open.len() + found + close.len())
                    .collect();
                self.held = None;
                self.settle(n, &block, &mut out);
                // The block's own line end is not a blank line of prose.
                if self.rest.starts_with('\n') {
                    self.rest.remove(0);
                }
                continue;
            }
            let opened = HELD
                .iter()
                .enumerate()
                .filter_map(|(n, (open, _))| self.rest.find(open).map(|at| (at, n)))
                .min();
            if let Some((at, n)) = opened {
                let before: String = self.rest.drain(..at).collect();
                lines(before.trim_end_matches('\n'), &mut out);
                self.held = Some(n);
                continue;
            }
            // The last line may be the start of one: it waits for its end.
            if let Some(end) = self.rest.rfind('\n') {
                let whole: String = self.rest.drain(..=end).collect();
                lines(&whole[..end], &mut out);
            }
            return out;
        }
    }

    /// The reply ended: what is left of it.
    pub fn finish(&mut self) -> Vec<Piece> {
        let mut out = Vec::new();
        let rest = std::mem::take(&mut self.rest);
        match self.held.take() {
            Some(n) => self.settle(n, &rest, &mut out),
            // A bare object is a call too, for a model that drops the fence.
            None if parse_call(&rest).is_none() => lines(&rest, &mut out),
            None => {}
        }
        out
    }

    fn settle(&self, n: usize, block: &str, out: &mut Vec<Piece>) {
        match n {
            0 => {
                let words = block
                    .trim_start_matches("<think>")
                    .trim_end_matches("</think>")
                    .split_whitespace()
                    .count();
                if words > 0 {
                    out.push(Piece::Thought(words));
                }
            }
            _ if parse_call(block).is_some() => {}
            _ => lines(block, out),
        }
    }

    /// The line being written, or what is being written instead of one.
    pub fn tail(&self) -> Result<&str, &'static str> {
        match self.held {
            Some(0) => Err("thinking"),
            Some(_) => Err("writing a call"),
            None => Ok(&self.rest),
        }
    }
}

fn lines(text: &str, out: &mut Vec<Piece>) {
    if !text.is_empty() {
        // An end a template left behind when it opened the block itself.
        out.extend(
            text.split('\n')
                .map(|line| Piece::Line(line.replace("</think>", ""))),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole, and a character at a time: where a chunk ends decides nothing.
    fn read(text: &str) -> Vec<Piece> {
        let mut whole = Reply::default();
        let mut at_once = whole.push(text);
        at_once.extend(whole.finish());
        let mut slow = Reply::default();
        let mut by_char: Vec<Piece> = Vec::new();
        for c in text.chars() {
            by_char.extend(slow.push(&c.to_string()));
        }
        by_char.extend(slow.finish());
        assert_eq!(at_once, by_char, "{text:?}");
        at_once
    }

    fn line(text: &str) -> Piece {
        Piece::Line(text.into())
    }

    #[test]
    fn a_call_is_not_prose_in_any_form_it_comes_in() {
        let call = r#"{"name":"read_file","arguments":{"path":"a"}}"#;
        for block in [
            format!("```tool\n{call}\n```"),
            format!("```json\n{call}\n```"),
            format!("<tool_call>{call}</tool_call>"),
        ] {
            assert_eq!(read(&format!("Looking.\n{block}")), [line("Looking.")]);
        }
        assert_eq!(read(call), []);
    }

    #[test]
    fn what_only_looked_like_a_call_is_printed() {
        assert_eq!(
            read("So:\n```json\n{\"a\": 1}\n```\nDone."),
            [
                line("So:"),
                line("```json"),
                line("{\"a\": 1}"),
                line("```"),
                line("Done.")
            ]
        );
        // Cut short, by a limit or a person.
        assert_eq!(read("```tool\n{\"na"), [line("```tool"), line("{\"na")]);
    }

    #[test]
    fn thinking_is_one_line() {
        assert_eq!(
            read("<think>one two\nthree</think>\nYes."),
            [Piece::Thought(3), line("Yes.")]
        );
        assert_eq!(read("<think></think>\nYes."), [line("Yes.")]);
    }
}
