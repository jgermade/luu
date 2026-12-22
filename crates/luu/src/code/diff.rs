//! What a write would change, against the file as it is.

use super::screen::{dim, green, plain, red};

/// Unchanged lines shown on each side of a change.
const AROUND: usize = 3;
/// Past this many cells, what changed is shown as all of it: the table below
/// is a line by a line.
const CELLS: usize = 4_000_000;

/// The file a write is held on, as the server reads it.
#[derive(Debug, Clone, PartialEq)]
pub enum Now {
    /// There is none.
    Absent,
    Text(String),
    /// Too big, not readable, or not asked for: nothing is said about it.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Mark {
    Same,
    Out,
    In,
}

/// `old` turned into `new`, a line each, with what was taken out before what
/// was put in.
fn lines<'a>(old: &'a str, new: &'a str) -> Vec<(Mark, &'a str)> {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    let same = |(a, b): &(&&str, &&str)| a == b;
    let head = old.iter().zip(&new).take_while(same).count();
    let tail = old[head..]
        .iter()
        .rev()
        .zip(new[head..].iter().rev())
        .take_while(same)
        .count();
    let (a, b) = (&old[head..old.len() - tail], &new[head..new.len() - tail]);

    // The longest run of lines both have, from each pair of places on.
    let wide = b.len() + 1;
    let fits = (a.len() + 1).saturating_mul(wide) <= CELLS;
    let mut common = vec![0u32; if fits { (a.len() + 1) * wide } else { 0 }];
    if fits {
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                common[i * wide + j] = match a[i] == b[j] {
                    true => common[(i + 1) * wide + j + 1] + 1,
                    false => common[(i + 1) * wide + j].max(common[i * wide + j + 1]),
                };
            }
        }
    }
    let mut out: Vec<(Mark, &str)> = old[..head].iter().map(|line| (Mark::Same, *line)).collect();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if fits && i < a.len() && j < b.len() && a[i] == b[j] {
            out.push((Mark::Same, a[i]));
            (i, j) = (i + 1, j + 1);
        } else if i < a.len()
            && (!fits || j == b.len() || common[(i + 1) * wide + j] >= common[i * wide + j + 1])
        {
            out.push((Mark::Out, a[i]));
            i += 1;
        } else {
            out.push((Mark::In, b[j]));
            j += 1;
        }
    }
    out.extend(
        old[old.len() - tail..]
            .iter()
            .map(|line| (Mark::Same, *line)),
    );
    out
}

/// The changes, each with the lines around it. `numbered` where `old` is the
/// whole file, and a line's number is its own.
pub fn drawn(old: &str, new: &str, numbered: bool) -> Vec<String> {
    let lines = lines(old, new);
    let near = |n: usize| {
        let around = n.saturating_sub(AROUND)..(n + AROUND + 1).min(lines.len());
        lines[around].iter().any(|(mark, _)| *mark != Mark::Same)
    };
    let wide = lines.len().to_string().len();
    let (mut was, mut is) = (0, 0);
    let mut out = Vec::new();
    let mut skipped = false;
    for (n, (mark, line)) in lines.iter().enumerate() {
        was += usize::from(*mark != Mark::In);
        is += usize::from(*mark != Mark::Out);
        // What follows the last line end is not a line.
        if n + 1 == lines.len() && line.is_empty() && *mark == Mark::Same {
            break;
        }
        if !near(n) {
            skipped = true;
            continue;
        }
        if std::mem::take(&mut skipped) && !out.is_empty() {
            out.push(dim("  ⋯"));
        }
        let number = match (numbered, mark) {
            (false, _) => String::new(),
            (true, Mark::Out) => format!("{was:>wide$} "),
            (true, _) => format!("{is:>wide$} "),
        };
        let line = plain(line);
        out.push(match mark {
            Mark::Same => dim(&format!("  {number}  {line}")),
            Mark::Out => red(&format!("  {number}- {line}")),
            Mark::In => green(&format!("  {number}+ {line}")),
        });
    }
    // The one change the lines do not show.
    if old.ends_with('\n') != new.ends_with('\n') && !new.is_empty() && !old.is_empty() {
        out.push(dim(match new.ends_with('\n') {
            true => "  and a line end at the end of the file",
            false => "  and no line end at the end of the file",
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bare(rows: Vec<String>) -> String {
        rows.join("\n")
            .replace("\x1b[2m", "")
            .replace("\x1b[31m", "")
            .replace("\x1b[32m", "")
            .replace("\x1b[0m", "")
    }

    #[test]
    fn only_what_changed_is_shown_with_what_is_around_it() {
        let old: String = (1..=20).map(|n| format!("line {n}\n")).collect();
        let new = old
            .replace("line 5\n", "LINE 5\nand more\n")
            .replace("line 19\n", "");
        assert_eq!(
            bare(drawn(&old, &new, true)),
            "   2   line 2\n   3   line 3\n   4   line 4\n   5 - line 5\n   5 + LINE 5\n   \
             6 + and more\n   7   line 6\n   8   line 7\n   9   line 8\n  ⋯\n  17   line 16\n  \
             18   line 17\n  19   line 18\n  19 - line 19\n  20   line 20"
        );
    }

    #[test]
    fn what_both_have_in_the_middle_is_kept() {
        let of = |old: &str, new: &str| bare(drawn(old, new, false));
        assert_eq!(
            of("a\nb\nc", "x\nb\ny"),
            "  - a\n  + x\n    b\n  - c\n  + y"
        );
        assert_eq!(of("a\nb", "a\nb"), "");
        assert_eq!(of("", "a"), "  - \n  + a");
        assert!(of("a\n", "a").ends_with("no line end at the end of the file"));
        // Too many to compare: still all of it, and nothing said to be the same.
        let many = |c: char| (0..3000).map(|n| format!("{c}{n}\n")).collect::<String>();
        assert_eq!(drawn(&many('a'), &many('b'), true).len(), 6000);
    }
}
