//! Names of files in a terminal's text. A name the session's agent used is
//! found however it's shown: only its end, broken over lines, with spaces in
//! it. Any other has to be a path in one piece.

use std::ops::Range;

use super::targets::{Row, indent};

/// What a session's terminal can name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Files {
    /// Its folder, for paths that start there.
    pub cwd: String,
    /// Full paths its agent used, the latest first.
    pub known: Vec<String>,
}

/// Files that open as text, by their ending.
const TEXT: &[&str] = &[
    "md", "markdown", "mdx", "txt", "log", "json", "jsonl", "yaml", "yml", "toml", "ini", "conf", "cfg", "env", "csv", "tsv", "xml", "html", "css", "scss", "js", "jsx", "mjs", "cjs", "ts", "tsx", "vue", "svelte", "py", "rs", "go",
    "rb", "php", "java", "kt", "swift", "c", "h", "cc", "cpp", "hpp", "cs", "sh", "bash", "zsh", "fish", "ps1", "sql", "lua", "pl", "r", "dart", "ex", "exs", "tf", "nix", "lock", "diff", "patch", "service",
];
/// Ones that are a file's name on their own, not a word with a dot in it ("node.js").
const NAMES: &[&str] = &["md", "markdown", "mdx", "txt"];

type Spans = Vec<(usize, Range<usize>)>;

/// A character that goes on a name: what's beside one can't be this.
fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '/' | '~' | '…')
}

/// The file named at (`row`, `col`): its path, and where the name is.
pub(super) fn file_at(rows: &[Row], row: usize, col: usize, files: &Files) -> Option<(String, Spans)> {
    if *rows.get(row)?.chars.get(col)? == ' ' && files.known.iter().all(|k| !k.contains(' ')) {
        return None;
    }
    known_at(rows, row, col, &files.known).or_else(|| path_at(&rows[row], col, &files.cwd).map(|(path, cols)| (path, vec![(row, cols)])))
}

/// The text of rows without what's around it: (character, row, column).
fn flat(rows: &[Row]) -> Vec<(char, usize, usize)> {
    let mut out = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        let end = row.chars.iter().rposition(|c| *c != ' ').map_or(0, |i| i + 1);
        out.extend((indent(row)..end).map(|c| (row.chars[c], r, c)));
    }
    out
}

fn known_at(rows: &[Row], row: usize, col: usize, known: &[String]) -> Option<(String, Spans)> {
    let text = flat(rows);
    // A space in a name can be where a line was broken, and isn't in the text then.
    let starts_row = |i: usize| i > 0 && text[i - 1].1 != text[i].1;
    let mut best: Option<(usize, &String, Range<usize>)> = None;
    for path in known {
        let whole: Vec<char> = path.chars().collect();
        let name = whole.iter().rposition(|c| *c == '/').map_or(0, |i| i + 1);
        if name == whole.len() {
            continue;
        }
        for from in 0..text.len() {
            if text[from].0 != whole[name] {
                continue;
            }
            // Its last part, from here on.
            let (mut i, mut p) = (from, name);
            while p < whole.len() && i < text.len() {
                if text[i].0 == whole[p] {
                    i += 1;
                    p += 1;
                } else if whole[p] == ' ' && starts_row(i) {
                    p += 1;
                } else {
                    break;
                }
            }
            if p < whole.len() || text[i - 1].1 < row {
                continue;
            }
            let after = |i: usize| text.get(i).filter(|t| t.1 == text[from].1 || !starts_row(i)).map(|t| t.0);
            let goes_on = match after(i) {
                Some('.') => after(i + 1).is_some_and(char::is_alphanumeric),
                c => c.is_some_and(in_name),
            };
            // As much of the way there as is shown before it.
            let (mut start, mut left) = (from, name);
            while start > 0 && left > 0 {
                if text[start - 1].0 == whole[left - 1] {
                    start -= 1;
                    left -= 1;
                } else if whole[left - 1] == ' ' && starts_row(start) {
                    left -= 1;
                } else {
                    break;
                }
            }
            // Only whole parts of it, and nothing else before them.
            let before = (start > 0 && !starts_row(start)).then(|| text[start - 1].0);
            let whole_part = left == 0 || whole[left - 1] == '/' || text[start].0 == '/';
            let home = || before == Some('~') && matches!(whole[..left].iter().collect::<String>().split('/').collect::<Vec<_>>()[..], ["", "home" | "Users", _] | ["", "root"]);
            let short = text[start].0 == '/' && matches!(before, Some('…' | '.'));
            if goes_on || !whole_part || before.is_some_and(in_name) && !home() && !short {
                continue;
            }
            if text[start..i].iter().any(|t| (t.1, t.2) == (row, col)) && best.as_ref().is_none_or(|(n, ..)| i - start > *n) {
                best = Some((i - start, path, start..i));
            }
        }
    }
    let (_, path, at) = best?;
    let mut spans: Spans = Vec::new();
    for (_, r, c) in &text[at] {
        match spans.last_mut() {
            Some((row, cols)) if row == r => cols.end = c + 1,
            _ => spans.push((*r, *c..c + 1)),
        }
    }
    Some((path.clone(), spans))
}

/// A path written in one piece on a row.
fn path_at(row: &Row, col: usize, cwd: &str) -> Option<(String, Range<usize>)> {
    let part = |c: char| c.is_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '~' | '+' | '@');
    if !part(*row.chars.get(col)?) {
        return None;
    }
    let mut from = row.chars[..col].iter().rposition(|c| !part(*c)).map_or(0, |i| i + 1);
    let mut to = col + row.chars[col..].iter().position(|c| !part(*c)).unwrap_or(row.chars.len() - col);
    // Shown shortened: the rest of it isn't known.
    if from > 0 && row.chars[from - 1] == '…' || row.chars.get(to) == Some(&'…') {
        return None;
    }
    while to > from && row.chars[to - 1] == '.' {
        to -= 1;
    }
    // "@docs/a.md", as you name a file to Claude Code.
    if row.chars[from] == '@' {
        from += 1;
    }
    if !(from..to).contains(&col) {
        return None;
    }
    let path: String = row.chars[from..to].iter().collect();
    let (stem, ending) = path.rsplit_once('.')?;
    let ending = ending.to_ascii_lowercase();
    if stem.is_empty() || !TEXT.contains(&ending.as_str()) || path.contains("//") || path.contains('@') {
        return None;
    }
    let full = if path.starts_with('/') || path.starts_with("~/") {
        path
    } else if cwd.is_empty() || path.starts_with('~') || !path.contains('/') && !NAMES.contains(&ending.as_str()) {
        return None;
    } else {
        format!("{}/{path}", cwd.trim_end_matches('/'))
    };
    Some((tidy(&full), from..to))
}

/// Without its "." and ".." parts.
pub fn tidy(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." if out.len() > 1 => {
                out.pop();
            }
            ".." => {}
            _ => out.push(part),
        }
    }
    out.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::terminal::targets::tests::rows;

    fn files() -> Files {
        Files {
            cwd: "/home/a/app".into(),
            known: ["/home/a/app/docs/design.md", "/home/a/box/Working dir/md panel/notes.md", "/home/a/app/notes.md", "/home/a/app/src/main.rs"].map(String::from).to_vec(),
        }
    }

    fn at(lines: &[&str], row: usize, col: usize) -> Option<String> {
        file_at(&rows(60, lines), row, col, &files()).map(|f| f.0)
    }

    #[test]
    fn finds_a_file_the_agent_used_by_what_is_shown_of_it() {
        for (text, col, path) in [
            ("● Write(design.md)", 10, "/home/a/app/docs/design.md"),
            ("● Update(docs/design.md)", 10, "/home/a/app/docs/design.md"),
            ("see ~/app/docs/design.md.", 6, "/home/a/app/docs/design.md"),
            ("see …/docs/design.md, then", 8, "/home/a/app/docs/design.md"),
            ("/home/a/app/docs/design.md:12", 1, "/home/a/app/docs/design.md"),
            // The latest of two with this name, and the other by more of its path.
            ("notes.md", 0, "/home/a/box/Working dir/md panel/notes.md"),
            ("app/notes.md", 0, "/home/a/app/notes.md"),
            ("'Working dir/md panel/notes.md'", 8, "/home/a/box/Working dir/md panel/notes.md"),
            ("main.rs", 2, "/home/a/app/src/main.rs"),
        ] {
            assert_eq!(at(&[text], 0, col).as_deref(), Some(path), "{text}");
        }
    }

    #[test]
    fn follows_a_name_over_broken_lines() {
        let text = ["  in /home/a/box/Working", "  dir/md panel/no", "  tes.md, and more"];
        for (row, col) in [(0, 5), (1, 3), (1, 8), (2, 2)] {
            assert_eq!(at(&text, row, col).as_deref(), Some("/home/a/box/Working dir/md panel/notes.md"), "{row},{col}");
        }
        let (_, spans) = file_at(&rows(60, &text), 1, 3, &files()).unwrap();
        assert_eq!(spans, vec![(0, 5..24), (1, 2..17), (2, 2..8)]);
        assert_eq!(at(&text, 2, 8), None);
        assert_eq!(at(&text, 0, 0), None);
    }

    #[test]
    fn is_not_fooled_by_part_of_another_name() {
        for (text, col) in [("mydesign.md", 4), ("design.md.bak", 2), ("design.mdx/a", 2), ("x-design.md5", 4), ("Working dir", 7), ("design", 2)] {
            assert_ne!(at(&[text], 0, col).as_deref(), Some("/home/a/app/docs/design.md"), "{text}");
        }
        // Another folder's file of that name, not the one the agent used.
        assert_eq!(at(&["other/design.md"], 0, 8).as_deref(), Some("/home/a/app/other/design.md"));
    }

    #[test]
    fn takes_any_other_path_in_one_piece() {
        for (text, col, path) in [
            ("README.md", 1, Some("/home/a/app/README.md")),
            ("at ./src/../lib/x.ts:12:4", 6, Some("/home/a/app/lib/x.ts")),
            ("/etc/fstab.conf", 3, Some("/etc/fstab.conf")),
            ("~/a.txt", 0, Some("~/a.txt")),
            ("@docs/a.md", 2, Some("/home/a/app/docs/a.md")),
            ("node.js", 1, None),
            ("a sentence.md5 end", 4, None),
            ("very/long/pa….md", 2, None),
            ("…/long/path.md", 8, None),
            ("me@x.dev/a.md", 4, None),
            ("src/image.png", 4, None),
            ("a/b", 1, None),
        ] {
            assert_eq!(at(&[text], 0, col).as_deref(), path, "{text}");
        }
        assert_eq!(file_at(&rows(60, &["README.md"]), 0, 1, &Files::default()), None);
    }

    #[test]
    fn tidies_a_path() {
        assert_eq!(tidy("/a/./b/../c.md"), "/a/c.md");
        assert_eq!(tidy("/../../c.md"), "/c.md");
        assert_eq!(tidy("~/a/../c.md"), "~/c.md");
    }
}
