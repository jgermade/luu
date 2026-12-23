//! `@file` in a prompt: the files offered while one is typed, and the ones a
//! prompt names.

use agent_core::fragment::Spec;
use serde::Deserialize;

/// A file of the folder, as the server lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct File {
    pub path: String,
    pub bytes: u64,
}

/// The files `typed` may be the start of, the likeliest first: by the name's
/// beginning, then anywhere in it, then anywhere in the path.
pub fn matching<'a>(files: &'a [File], typed: &str, most: usize) -> Vec<&'a File> {
    let typed = typed.to_lowercase();
    let mut found: Vec<((u8, usize, usize), &File)> = files
        .iter()
        .filter_map(|file| {
            let path = file.path.to_lowercase();
            let name = path.rsplit('/').next().unwrap_or(&path);
            let rank = match () {
                () if name.starts_with(&typed) || path.starts_with(&typed) => 0,
                () if name.contains(&typed) => 1,
                () if path.contains(&typed) => 2,
                () => return None,
            };
            let depth = path.matches('/').count();
            Some(((rank, depth, path.len()), file))
        })
        .collect();
    found.sort_by(|a, b| (a.0, &a.1.path).cmp(&(b.0, &b.1.path)));
    found.into_iter().take(most).map(|(_, file)| file).collect()
}

/// The files `text` names with `@`, as the server is asked for them. Only ones
/// that are there: `@property` is a word, and stays one.
pub fn named(text: &str, files: &[File]) -> Vec<String> {
    let is_file = |spec: &str| {
        let path = Spec::parse(spec).path;
        files
            .iter()
            .any(|file| path.as_os_str() == file.path.as_str())
    };
    let mut found: Vec<String> = Vec::new();
    let mut before = ' ';
    for (at, c) in text.char_indices() {
        let opens = c == '@' && (before.is_whitespace() || "([{\"'".contains(before));
        before = c;
        if !opens {
            continue;
        }
        let rest = &text[at + 1..];
        let spec = match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next().unwrap_or(quoted),
            None => {
                let word = rest.split(char::is_whitespace).next().unwrap_or(rest);
                // `(see @a.py).` names `a.py`.
                let ends = |c: char| ".,;:!?)]}'\"".contains(c);
                match is_file(word) {
                    true => word,
                    false => word.trim_end_matches(ends),
                }
            }
        };
        if is_file(spec) && !found.iter().any(|one| one == spec) {
            found.push(spec.to_string());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<File> {
        paths
            .iter()
            .map(|path| File {
                path: path.to_string(),
                bytes: 1,
            })
            .collect()
    }

    #[test]
    fn a_name_is_found_before_a_folder() {
        let files = files(&["cart/readme.md", "src/cart.py", "cart.py", "src/my_cart.py"]);
        let found = |typed| -> Vec<&str> {
            matching(&files, typed, 3)
                .iter()
                .map(|file| file.path.as_str())
                .collect()
        };
        assert_eq!(
            found("cart.p"),
            ["cart.py", "src/cart.py", "src/my_cart.py"]
        );
        assert_eq!(found("SRC/"), ["src/cart.py", "src/my_cart.py"]);
        assert!(found("nothing").is_empty());
    }

    #[test]
    fn only_what_is_there_is_named() {
        let files = files(&["a.py", "src/b.rs", "my notes.md"]);
        assert_eq!(
            named(
                "Fix @a.py, (see @src/b.rs:3-9) and @\"my notes.md\". @property me@a.py @a.py @c.py",
                &files
            ),
            ["a.py", "src/b.rs:3-9", "my notes.md"]
        );
    }
}
