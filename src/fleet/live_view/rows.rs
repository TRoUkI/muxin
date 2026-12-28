//! The rows of a tile: a file's lines with what changed in them, and the
//! folders of the tree that are open.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use super::steps::Hunk;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Same,
    Old,
    New,
    /// Lines left out between two places.
    Gap,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub kind: Kind,
    /// Its line in the file as it is now. None for old lines.
    pub number: Option<u32>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TreeRow {
    pub depth: usize,
    pub name: String,
    /// From the root, without a slash at the end.
    pub path: String,
    /// Some(open) for a folder.
    pub folder: Option<bool>,
}

/// The file as it is now, whole, with the old lines above the new ones. Only
/// the places that changed when there's no text, or it's another by now.
pub fn file_rows(text: Option<&str>, hunks: &[Hunk]) -> Vec<Row> {
    text.and_then(|t| whole(t, hunks)).unwrap_or_else(|| places(hunks))
}

fn row(kind: Kind, number: Option<u32>, text: &str) -> Row {
    Row { kind, number, text: text.replace('\t', "    ") }
}

fn whole(text: &str, hunks: &[Hunk]) -> Option<Vec<Row>> {
    let mut lines = text.lines().zip(1u32..).peekable();
    let mut rows = Vec::new();
    for hunk in hunks {
        while let Some((line, n)) = lines.next_if(|(_, n)| *n < hunk.new_start) {
            rows.push(row(Kind::Same, Some(n), line));
        }
        for change in &hunk.lines {
            let (kind, old) = match change.chars().next() {
                Some('-') => (Kind::Old, &change[1..]),
                Some('+') => (Kind::New, &change[1..]),
                Some(' ') => (Kind::Same, &change[1..]),
                None => (Kind::Same, ""),
                // "\ No newline at end of file"
                Some(_) => continue,
            };
            if kind == Kind::Old {
                rows.push(row(kind, None, old));
            } else {
                let (line, n) = lines.next().filter(|(line, _)| *line == old.trim_end_matches('\r'))?;
                rows.push(row(kind, Some(n), line));
            }
        }
    }
    rows.extend(lines.map(|(line, n)| row(Kind::Same, Some(n), line)));
    Some(rows)
}

fn places(hunks: &[Hunk]) -> Vec<Row> {
    let mut rows = Vec::new();
    for (i, hunk) in hunks.iter().enumerate() {
        if i > 0 {
            rows.push(row(Kind::Gap, None, ""));
        }
        let mut n = hunk.new_start;
        for change in &hunk.lines {
            let kind = match change.chars().next() {
                Some('-') => Kind::Old,
                Some('+') => Kind::New,
                Some(' ') | None => Kind::Same,
                Some(_) => continue,
            };
            let number = (kind != Kind::Old).then_some(n);
            n += number.is_some() as u32;
            rows.push(row(kind, number, change.get(1..).unwrap_or("")));
        }
    }
    rows
}

pub fn first_change(rows: &[Row]) -> Option<usize> {
    rows.iter().position(|r| matches!(r.kind, Kind::Old | Kind::New))
}

/// The folders a file is in, outermost first.
pub fn folders_of(path: &str) -> Vec<&str> {
    path.match_indices('/').map(|(i, _)| &path[..i]).collect()
}

/// The rows of a tree with these folders open: folders first, then files.
/// `extra`: files to show even if the list doesn't have them.
pub fn tree_rows(files: &[String], extra: &[String], open: &HashSet<String>) -> Vec<TreeRow> {
    // By folder: its folders and its files, by name without regard to capitals.
    type Names<'a> = BTreeSet<(String, &'a str)>;
    let mut folders: BTreeMap<&str, (Names, Names)> = BTreeMap::new();
    for path in files.iter().chain(extra) {
        let (mut parent, mut start) = ("", 0);
        while let Some(end) = path[start..].find('/').map(|i| start + i) {
            let name = &path[start..end];
            folders.entry(parent).or_default().0.insert((name.to_lowercase(), name));
            (parent, start) = (&path[..end], end + 1);
        }
        let name = &path[start..];
        folders.entry(parent).or_default().1.insert((name.to_lowercase(), name));
    }
    fn add(folder: &str, depth: usize, folders: &BTreeMap<&str, (Names, Names)>, open: &HashSet<String>, rows: &mut Vec<TreeRow>) {
        let Some((inner, files)) = folders.get(folder) else { return };
        let path = |name: &str| if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
        for (_, name) in inner {
            let path = path(name);
            let is_open = open.contains(&path);
            rows.push(TreeRow { depth, name: name.to_string(), path: path.clone(), folder: Some(is_open) });
            if is_open {
                add(&path, depth + 1, folders, open, rows);
            }
        }
        rows.extend(files.iter().map(|(_, name)| TreeRow { depth, name: name.to_string(), path: path(name), folder: None }));
    }
    let mut rows = Vec::new();
    add("", 0, &folders, open, &mut rows);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hunk(old: u32, new: u32, lines: &[&str]) -> Hunk {
        Hunk { old_start: old, new_start: new, lines: lines.iter().map(|s| s.to_string()).collect() }
    }

    fn drawn(rows: &[Row]) -> Vec<String> {
        let sign = |k| match k {
            Kind::Same => ' ',
            Kind::Old => '-',
            Kind::New => '+',
            Kind::Gap => '~',
        };
        rows.iter().map(|r| format!("{}{}{}", r.number.map(|n| n.to_string()).unwrap_or_default(), sign(r.kind), r.text)).collect()
    }

    #[test]
    fn a_whole_file_with_its_change() {
        let hunks = [hunk(1, 1, &[" a", "-b", "+B", "+C", " d"]), hunk(5, 6, &["-f", " g"])];
        assert_eq!(drawn(&file_rows(Some("a\nB\nC\nd\ne\ng\n"), &hunks)), ["1 a", "-b", "2+B", "3+C", "4 d", "5 e", "-f", "6 g"]);
    }

    #[test]
    fn a_file_without_a_change() {
        assert_eq!(drawn(&file_rows(Some("a\n\tb"), &[])), ["1 a", "2     b"]);
        assert_eq!(drawn(&file_rows(Some(""), &[])), [] as [&str; 0]);
        assert_eq!(drawn(&file_rows(None, &[])), [] as [&str; 0]);
    }

    #[test]
    fn lines_taken_out_at_the_end() {
        assert_eq!(drawn(&file_rows(Some("a\n"), &[hunk(1, 1, &[" a", "-b", "\\ No newline at end of file"])])), ["1 a", "-b"]);
        assert_eq!(drawn(&file_rows(Some(""), &[hunk(1, 0, &["-a"])])), ["-a"]);
    }

    #[test]
    fn without_the_text_or_when_its_another_by_now() {
        let hunks = [hunk(3, 3, &["-b", "+B"]), hunk(9, 9, &["+x"])];
        let only = ["-b", "3+B", "~", "9+x"];
        assert_eq!(drawn(&file_rows(None, &hunks)), only);
        assert_eq!(drawn(&file_rows(Some("quite\nanother\ntext\n"), &hunks)), only);
    }

    #[test]
    fn where_to_look() {
        let rows = file_rows(Some("a\nb\nC\n"), &[hunk(3, 3, &["-c", "+C"])]);
        assert_eq!(first_change(&rows), Some(2));
        assert_eq!(first_change(&file_rows(Some("a"), &[])), None);
    }

    #[test]
    fn a_tree_with_open_folders() {
        let files: Vec<String> = ["Cargo.toml", "src/ui/b.rs", "src/ui/a.rs", "src/main.rs", "docs/x.md", "a.md"].map(String::from).into();
        let open = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<HashSet<_>>();
        let rows = |o: &[&str], extra: &[&str]| {
            let extra: Vec<String> = extra.iter().map(|s| s.to_string()).collect();
            tree_rows(&files, &extra, &open(o)).iter().map(|r| format!("{}{}{}", " ".repeat(r.depth), r.name, match r.folder { Some(true) => " v", Some(false) => " >", None => "" })).collect::<Vec<_>>()
        };
        // Folders first, closed; names without regard to capitals.
        assert_eq!(rows(&[], &[]), ["docs >", "src >", "a.md", "Cargo.toml"]);
        assert_eq!(rows(&["src", "src/ui"], &[]), ["docs >", "src v", " ui v", "  a.rs", "  b.rs", " main.rs", "a.md", "Cargo.toml"]);
        // One the list doesn't have, like a file that is just gone.
        assert_eq!(rows(&["new"], &["new/z", "a.md"]), ["docs >", "new v", " z", "src >", "a.md", "Cargo.toml"]);
        assert_eq!(tree_rows(&files, &[], &open(&["src"]))[2].path, "src/ui");
        assert_eq!(folders_of("src/ui/a.rs"), ["src", "src/ui"]);
        assert_eq!(folders_of("a.rs"), [] as [&str; 0]);
    }
}
