//! A reply's Markdown, drawn a line at a time as it arrives.
//!
//! Its marks become the terminal's weights and colours; nothing is moved or
//! wrapped, so what is copied from the screen is what was written. What is not
//! clearly a mark is printed as it is: `snake_case` and `2 * 3 * 4` are not
//! emphasis. Takes lines that are safe to print already (`screen::plain`).

use super::screen::{dim, width};
use crate::highlight::Chunk;

/// Past this many lines a block is printed without colours: each line is
/// coloured knowing the ones above it.
const COLOURED: usize = 200;

#[derive(Debug, Default)]
pub struct Markdown {
    fence: Option<Fence>,
    /// Rows of a table, held until it ends: its columns are as wide as their
    /// widest cell.
    table: Vec<String>,
}

#[derive(Debug)]
struct Fence {
    /// What closes it: the same character, as many times.
    mark: String,
    language: String,
    text: String,
    lines: usize,
}

impl Markdown {
    /// One whole line, drawn; nothing while it is held.
    pub fn line(&mut self, line: &str, cols: usize) -> Vec<String> {
        if let Some(fence) = &mut self.fence {
            let bare = line.trim();
            if bare.starts_with(&fence.mark) && bare.trim_start_matches(fence.first()).is_empty() {
                self.fence = None;
                return vec![dim(line)];
            }
            return vec![fence.line(line)];
        }
        if line.trim_start().starts_with('|') {
            self.table.push(line.to_string());
            return Vec::new();
        }
        let mut out = self.end_table(cols);
        if let Some(fence) = Fence::open(line) {
            self.fence = Some(fence);
            out.push(dim(line));
        } else {
            out.push(prose(line));
        }
        out
    }

    /// The reply ended, or a call came in the middle of it.
    pub fn finish(&mut self, cols: usize) -> Vec<String> {
        self.fence = None;
        self.end_table(cols)
    }

    fn end_table(&mut self, cols: usize) -> Vec<String> {
        let rows = std::mem::take(&mut self.table);
        let is_table = rows.len() > 1 && is_rule(&rows[1]);
        match is_table.then(|| table(&rows)) {
            Some(drawn) if drawn.iter().all(|row| width(row) <= cols) => drawn,
            // Not one, or wider than the screen: as it was written.
            _ => rows.iter().map(|row| inline(row)).collect(),
        }
    }
}

impl Fence {
    fn open(line: &str) -> Option<Self> {
        let bare = line.trim_start();
        let first = bare.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = bare.trim_start_matches(first);
        let mark = &bare[..bare.len() - rest.len()];
        // "```a``` b" is code in a line, not a block.
        (mark.len() >= 3 && !rest.contains('`')).then(|| Self {
            mark: mark.to_string(),
            language: rest.split_whitespace().next().unwrap_or("").to_string(),
            text: String::new(),
            lines: 0,
        })
    }

    fn first(&self) -> char {
        self.mark.chars().next().expect("three at least")
    }

    fn line(&mut self, line: &str) -> String {
        self.lines += 1;
        if self.lines > COLOURED || self.language.is_empty() {
            return line.to_string();
        }
        if !self.text.is_empty() {
            self.text.push('\n');
        }
        self.text.push_str(line);
        let (_, mut lines) = crate::highlight::fenced(&self.language, &self.text);
        // Only what says the same as the line itself.
        let drawn = lines.pop().unwrap_or_default();
        let said: String = drawn.iter().map(|chunk| chunk.text.as_str()).collect();
        match said == line {
            true => drawn.iter().map(coloured).collect(),
            false => line.to_string(),
        }
    }
}

fn coloured(chunk: &Chunk) -> String {
    let text = &chunk.text;
    match chunk.kind {
        Some("comment") => format!("\x1b[2m{text}\x1b[22m"),
        Some("keyword" | "tag" | "operator") => format!("\x1b[35m{text}\x1b[39m"),
        Some("string" | "literal") => format!("\x1b[32m{text}\x1b[39m"),
        Some("number" | "constant") => format!("\x1b[33m{text}\x1b[39m"),
        Some("function" | "heading") => format!("\x1b[34m{text}\x1b[39m"),
        Some("type" | "constructor" | "attribute") => format!("\x1b[36m{text}\x1b[39m"),
        _ => text.clone(),
    }
}

fn prose(line: &str) -> String {
    let bare = line.trim_start();
    let indent = &line[..line.len() - bare.len()];
    let hashes = bare.len() - bare.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) && bare[hashes..].starts_with(' ') {
        let title = bare[hashes..].trim().trim_end_matches('#').trim_end();
        return format!("{indent}\x1b[1m{}\x1b[0m", inline(title));
    }
    let marks: String = bare.chars().filter(|c| !c.is_whitespace()).collect();
    if marks.len() >= 3
        && ["-", "*", "_"]
            .iter()
            .any(|c| marks.replace(c, "").is_empty())
    {
        return dim("────────────────────");
    }
    if let Some(quoted) = bare.strip_prefix('>') {
        let quoted = quoted.strip_prefix(' ').unwrap_or(quoted);
        return format!("{indent}{} {}", dim("│"), inline(quoted));
    }
    for mark in ["- ", "* ", "+ "] {
        if let Some(item) = bare.strip_prefix(mark) {
            let (tick, item) = match item.get(..4) {
                Some("[ ] ") => ("☐", &item[4..]),
                Some("[x] " | "[X] ") => ("☑", &item[4..]),
                _ => ("•", item),
            };
            return format!("{indent}{tick} {}", inline(item));
        }
    }
    format!("{indent}{}", inline(bare))
}

/// Code, emphasis and links within a line. Each turns off only itself, so one
/// inside another leaves the outer one on.
fn inline(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    let mut before: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        if let Some((drawn, taken)) = mark(rest, before) {
            out.push_str(&drawn);
            before = rest[..taken].chars().next_back();
            rest = &rest[taken..];
            continue;
        }
        // An escaped mark is the character itself.
        let escaped = rest[c.len_utf8()..]
            .chars()
            .next()
            .filter(|next| c == '\\' && "*_`~[]#|".contains(*next));
        let c = escaped.unwrap_or(c);
        out.push(c);
        before = Some(c);
        rest = &rest[c.len_utf8() + usize::from(escaped.is_some())..];
    }
    out
}

/// What `rest` starts with, drawn, and how many bytes of it that was.
fn mark(rest: &str, before: Option<char>) -> Option<(String, usize)> {
    if rest.starts_with('`') {
        let ticks = rest.len() - rest.trim_start_matches('`').len();
        let (fence, inside) = rest.split_at(ticks);
        let end = inside.find(fence).filter(|end| *end > 0)?;
        return Some((
            format!("\x1b[36m{}\x1b[39m", &inside[..end]),
            ticks + end + ticks,
        ));
    }
    let in_a_word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    // `a[0](x)` is a call.
    if rest.starts_with('[') && !in_a_word(before) {
        let middle = rest.find("](")?;
        let end = middle + 2 + rest[middle + 2..].find(')')?;
        let (words, to) = (&rest[1..middle], &rest[middle + 2..end]);
        if words.is_empty() || words.contains('[') || to.contains(char::is_whitespace) {
            return None;
        }
        // Where it goes is said, always: the words may name another place.
        let drawn = match words == to {
            true => format!("\x1b[4m{to}\x1b[24m"),
            false => format!("{} \x1b[2m(\x1b[4m{to}\x1b[24m)\x1b[22m", inline(words)),
        };
        return Some((drawn, end + 1));
    }
    for (mark, on, off) in [
        ("**", "\x1b[1m", "\x1b[22m"),
        ("__", "\x1b[1m", "\x1b[22m"),
        ("~~", "\x1b[9m", "\x1b[29m"),
        ("*", "\x1b[3m", "\x1b[23m"),
        ("_", "\x1b[3m", "\x1b[23m"),
    ] {
        let Some(inside) = rest.strip_prefix(mark) else {
            continue;
        };
        if in_a_word(before) || inside.starts_with(char::is_whitespace) {
            return None;
        }
        let first = mark.chars().next().expect("not empty");
        let end = inside.match_indices(mark).map(|(at, _)| at).find(|at| {
            let last = inside[..*at].chars().next_back();
            let after = inside[at + mark.len()..].chars().next();
            last.is_some_and(|c| !c.is_whitespace() && c != first)
                && !in_a_word(after)
                && (mark.len() > 1 || after != Some(first))
        });
        let end = end?;
        return Some((
            format!("{on}{}{off}", inline(&inside[..end])),
            mark.len() + end + mark.len(),
        ));
    }
    None
}

fn cells(row: &str) -> Vec<String> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    let row = row.strip_suffix('|').unwrap_or(row);
    let mut cells = vec![String::new()];
    let mut escaped = false;
    for c in row.chars() {
        match c {
            '|' if !escaped => cells.push(String::new()),
            c => cells.last_mut().expect("never empty").push(c),
        }
        escaped = c == '\\';
    }
    cells.iter().map(|cell| cell.trim().to_string()).collect()
}

/// `|---|:-:|`, what tells a table from lines that begin with a bar.
fn is_rule(row: &str) -> bool {
    cells(row).iter().all(|cell| {
        let bare = cell.trim_matches(':');
        !bare.is_empty() && bare.chars().all(|c| c == '-')
    })
}

fn table(rows: &[String]) -> Vec<String> {
    let right: Vec<bool> = cells(&rows[1])
        .iter()
        .map(|cell| cell.ends_with(':') && !cell.starts_with(':'))
        .collect();
    let drawn: Vec<Vec<String>> = rows
        .iter()
        .enumerate()
        .filter(|(n, _)| *n != 1)
        .map(|(_, row)| cells(row).iter().map(|cell| inline(cell)).collect())
        .collect();
    let columns = drawn.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|n| {
            let cells = drawn.iter().filter_map(|row| row.get(n));
            cells.map(|cell| width(cell)).max().unwrap_or(0)
        })
        .collect();
    let mut out = Vec::new();
    for (at, row) in drawn.iter().enumerate() {
        let padded: Vec<String> = widths
            .iter()
            .enumerate()
            .map(|(n, wide)| {
                let cell = row.get(n).map_or("", String::as_str);
                let space = " ".repeat(wide - width(cell));
                match (at, right.get(n)) {
                    (0, _) => format!("\x1b[1m{cell}\x1b[0m{space}"),
                    (_, Some(true)) => format!("{space}{cell}"),
                    _ => format!("{cell}{space}"),
                }
            })
            .collect();
        out.push(padded.join(&dim(" │ ")));
        if at == 0 {
            let rule: Vec<String> = widths.iter().map(|wide| "─".repeat(*wide)).collect();
            out.push(dim(&rule.join("─┼─")));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drawn, with its colours as `<n>`.
    fn seen(text: &str) -> String {
        let mut markdown = Markdown::default();
        let mut out: Vec<String> = text
            .split('\n')
            .flat_map(|line| markdown.line(line, 60))
            .collect();
        out.extend(markdown.finish(60));
        let mut said = String::new();
        let mut rest = out.join("\n");
        while let Some(at) = rest.find("\x1b[") {
            let end = at + rest[at..].find('m').expect("a colour");
            said.push_str(&format!("{}<{}>", &rest[..at], &rest[at + 2..end]));
            rest = rest[end + 1..].to_string();
        }
        said + &rest
    }

    #[test]
    fn its_marks_are_weights_and_colours() {
        for (text, wanted) in [
            ("a **bold** word", "a <1>bold<22> word"),
            ("*all `code` in*", "<3>all <36>code<39> in<23>"),
            ("## Title ##", "<1>Title<0>"),
            ("  - one\n1. two", "  • one\n1. two"),
            ("- [x] done", "☑ done"),
            ("> said", "<2>│<0> said"),
            (
                "[docs](https://a.b/c)",
                "docs <2>(<4>https://a.b/c<24>)<22>",
            ),
            ("áé **ñ**.", "áé <1>ñ<22>."),
            (r"\*not\*", "*not*"),
        ] {
            assert_eq!(seen(text), wanted, "{text}");
        }
    }

    #[test]
    fn what_is_not_a_mark_is_left_alone() {
        for text in [
            "a snake_case_name and __init__.py's f(*args, **kwargs)",
            "2 * 3 * 4 and 2*3*4",
            "**never closed",
            "`never closed",
            "#include and #1",
            "a[0](x) and [ ]",
            "| only a bar",
            "日本 * ",
        ] {
            let drawn = seen(text);
            // `__init__` before a dot is emphasis to Markdown too.
            if !text.contains("__init__") {
                assert_eq!(drawn, text);
            } else {
                assert!(drawn.contains("snake_case_name"), "{drawn}");
                assert!(drawn.contains("*args, **kwargs"), "{drawn}");
            }
        }
    }

    #[test]
    fn code_is_coloured_and_not_read_as_markdown() {
        let drawn = seen("```python\n# a **comment**\nx = \"*s*\"\n```\n*out*");
        assert!(
            drawn.starts_with("<2>```python<0>\n<2># a **comment**<22>\n"),
            "{drawn}"
        );
        assert!(drawn.contains("\"*s*\""), "{drawn}");
        assert!(drawn.ends_with("<2>```<0>\n<3>out<23>"), "{drawn}");
        assert_eq!(seen("```\n**a**\n```"), "<2>```<0>\n**a**\n<2>```<0>");
        // A shorter fence inside a longer one is its text.
        assert_eq!(seen("````\n```\n````"), "<2>````<0>\n```\n<2>````<0>");
    }

    #[test]
    fn a_table_has_its_columns_lined_up() {
        let text = "| Name | Qty |\n|---|--:|\n| `日本` | 5 |\n| b |";
        let drawn = seen(text);
        let rows: Vec<&str> = drawn.split('\n').collect();
        assert_eq!(rows[0], "<1>Name<0><2> │ <0><1>Qty<0>");
        assert_eq!(rows[1], "<2>─────┼────<0>");
        assert_eq!(rows[2], "<36>日本<39><2> │ <0>  5");
        assert_eq!(rows[3], "b   <2> │ <0>   ");
        let wide = format!("| a | b |\n|---|---|\n| {} | y |", "x".repeat(70));
        assert_eq!(seen(&wide), wide);
    }
}
