//! A list to choose one from: the sessions of `/resume`, the models of
//! `/model`. What is typed narrows it.

use super::screen::{Live, bold, cut, dim, width};
use super::server::Destination;

#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    Session {
        id: String,
        live: bool,
    },
    Model(Destination),
    /// One sent before, to be written again.
    Prompt(String),
}

/// Its text is safe to print: whoever makes one passed it through `plain`.
#[derive(Debug, Clone)]
pub struct Choice {
    pub label: String,
    pub note: String,
    pub pick: Pick,
}

#[derive(Debug)]
pub struct List {
    title: &'static str,
    choices: Vec<Choice>,
    typed: String,
    /// Which of the ones that match is marked.
    at: usize,
}

impl List {
    pub fn new(title: &'static str, choices: Vec<Choice>, typed: String) -> Self {
        Self {
            title,
            choices,
            typed,
            at: 0,
        }
    }

    /// Every word typed is in the label or the note.
    fn matching(&self) -> Vec<&Choice> {
        let words: Vec<String> = self
            .typed
            .split_whitespace()
            .map(str::to_lowercase)
            .collect();
        self.choices
            .iter()
            .filter(|choice| {
                let text = format!("{} {}", choice.label, choice.note).to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect()
    }

    pub fn typed(&mut self, c: char) {
        self.typed.push(c);
        self.at = 0;
    }

    pub fn erase(&mut self) {
        self.typed.pop();
        self.at = 0;
    }

    pub fn up(&mut self) {
        self.at = self.at.saturating_sub(1);
    }

    pub fn down(&mut self) {
        self.at = (self.at + 1).min(self.matching().len().saturating_sub(1));
    }

    pub fn marked(&self) -> Option<Pick> {
        self.matching()
            .get(self.at)
            .map(|choice| choice.pick.clone())
    }

    pub fn live(&self, cols: usize, lines: usize) -> Live {
        let found = self.matching();
        let typed = cut(&format!("{}: {}", self.title, self.typed), cols);
        let cursor = (1, width(&typed));
        let mut rows = vec![String::new(), typed];
        let room = lines.saturating_sub(6).clamp(3, 12);
        let from = (self.at + 1).saturating_sub(room);
        for (n, choice) in found.iter().enumerate().skip(from).take(room) {
            // The label gives way to the note, up to half the row.
            let note = cut(&choice.note, cols / 2);
            let label = cut(&choice.label, cols.saturating_sub(width(&note) + 4));
            rows.push(match n == self.at {
                true => format!("› {}  {}", bold(&label), dim(&note)),
                false => format!("  {label}  {}", dim(&note)),
            });
        }
        let count = match (found.len(), self.choices.len()) {
            (0, _) => "nothing matches".to_string(),
            (found, all) if found == all => format!("{all}"),
            (found, all) => format!("{found} of {all}"),
        };
        let keys = format!("{count} · type to narrow · ↑ ↓ · Enter picks · Esc");
        rows.push(dim(&cut(&keys, cols)));
        Live { rows, cursor }
    }
}
