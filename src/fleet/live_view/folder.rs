//! The project's files, for the live view: small scripts a machine's agent
//! runs in a plain `sh` (Linux and macOS), and what they print. They only read.

use super::steps::{Hunk, secret};
use crate::ops::remote::sh_quote;

/// Larger files show their name only.
pub const MAX_TEXT: usize = 512 * 1024;
/// More files than this aren't listed.
const MAX_FILES: usize = 20_000;
/// Changes looked at in one check. A build or a checkout makes many more.
const MAX_CHANGED: usize = 40;

/// Where Claude Code's chat with this id is. None for what can't be an id.
pub fn chat_script(id: &str) -> Option<String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return None;
    }
    Some(format!(
        "for f in \"${{CLAUDE_CONFIG_DIR:-$HOME/.claude}}\"/projects/*/{id}.jsonl \"$HOME\"/.claude/projects/*/{id}.jsonl \"$HOME\"/.config/claude/projects/*/{id}.jsonl; do\n\
         [ -f \"$f\" ] && printf '%s\\n' \"$f\" && break\ndone\n"
    ))
}

/// Where a check left off: the next one tells what's new since.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mark {
    /// The machine's clock, in seconds.
    pub time: i64,
    /// A sum of the files' names.
    pub names: String,
}

#[derive(Debug, PartialEq)]
pub struct Listing {
    pub mark: Mark,
    /// Every file, from the folder. None: the same as at the mark.
    pub files: Option<Vec<String>>,
    /// Files written since the mark, with a sum of their text.
    pub changed: Vec<(String, String)>,
    /// There are more files than it lists.
    pub cut: bool,
}

/// Lists a folder, and what changed in it since `mark`.
pub fn list_script(root: &str, mark: Option<&Mark>) -> String {
    let (since, names) = mark.map_or((0, ""), |m| (m.time, m.names.as_str()));
    format!(
        r#"cd {root} 2>/dev/null || exit 0
now=$(date +%s)
depth=40
[ "$(pwd -P)" = "$(cd "$HOME" 2>/dev/null && pwd -P)" ] && depth=2
list() {{
  find . -maxdepth $depth \( -name .git -o -name .hg -o -name .svn -o -name node_modules -o -name target -o -name .venv -o -name __pycache__ -o -name .gradle -o -name .rustup -o -name .cargo -o -name .rust \) -prune -o \( -type f -o -type l \) "$@" -print 2>/dev/null
}}
files=$(list | head -n {MAX_FILES} | LC_ALL=C sort)
names=$(printf '%s\n' "$files" | cksum | tr ' ' -)
echo "now=$now"
echo "names=$names"
if [ {since} -gt 0 ]; then
  at=$(date -d @{since} '+%Y-%m-%d %H:%M:%S' 2>/dev/null || date -r {since} '+%Y-%m-%d %H:%M:%S')
  list -newermt "$at" | LC_ALL=C sort | head -n {MAX_CHANGED} | while IFS= read -r f; do
    [ -f "$f" ] && echo "changed=$(cksum < "$f" | tr ' ' -) $f"
  done
fi
if [ "$names" != {names} ]; then
  echo "files"
  printf '%s\n' "$files"
fi
"#,
        root = sh_quote(root),
        names = sh_quote(names),
    )
}

impl Listing {
    /// None when the folder couldn't be opened.
    pub fn read(out: &str) -> Option<Listing> {
        let mut l = Listing { mark: Mark::default(), files: None, changed: Vec::new(), cut: false };
        let name = |f: &str| f.strip_prefix("./").unwrap_or(f).to_string();
        let mut lines = out.lines();
        while let Some(line) = lines.next() {
            if line == "files" {
                let files: Vec<String> = lines.by_ref().filter(|f| !f.is_empty()).map(name).collect();
                l.cut = files.len() >= MAX_FILES;
                l.files = Some(files);
            } else if let Some((key, value)) = line.split_once('=') {
                match key {
                    "now" => l.mark.time = value.parse().ok()?,
                    "names" => l.mark.names = value.to_string(),
                    "changed" => l.changed.extend(value.split_once(' ').map(|(sum, f)| (name(f), sum.to_string()))),
                    _ => {}
                }
            }
        }
        (l.mark.time > 0).then_some(l)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Text {
    Whole(String),
    /// These show the file's name only.
    Large,
    Binary,
    Secret,
    Gone,
}

#[derive(Debug, PartialEq)]
pub struct File {
    /// Its project: the git checkout it's in, or else its folder.
    pub root: String,
    pub text: Text,
}

/// Reads a file, and finds the project it belongs to.
pub fn file_script(path: &str) -> String {
    let folder = path.rsplit_once('/').map_or("/", |(f, _)| if f.is_empty() { "/" } else { f });
    let find = format!(
        "f={}\nd={}\nroot=$(git -C \"$d\" rev-parse --show-toplevel 2>/dev/null)\nprintf 'root=%s\\n' \"${{root:-$d}}\"\n",
        sh_quote(path),
        sh_quote(folder)
    );
    if secret(path) {
        return find + "echo secret\n";
    }
    // A link's own name can hide what it leads to: links aren't followed.
    find + &format!(
        r#"if [ -L "$f" ]; then echo binary
elif [ ! -f "$f" ] || [ ! -r "$f" ]; then echo gone
elif [ "$(wc -c < "$f")" -gt {MAX_TEXT} ]; then echo large
elif [ "$(head -c 8000 "$f" | wc -c)" -ne "$(head -c 8000 "$f" | tr -d '\000' | wc -c)" ]; then echo binary
else echo text; cat "$f"
fi
"#
    )
}

impl File {
    pub fn read(out: &str) -> Option<File> {
        let (root, rest) = out.strip_prefix("root=")?.split_once('\n')?;
        let (kind, text) = rest.split_once('\n')?;
        let text = match kind {
            "text" => Text::Whole(text.to_string()),
            "large" => Text::Large,
            "binary" => Text::Binary,
            "secret" => Text::Secret,
            _ => Text::Gone,
        };
        Some(File { root: root.to_string(), text })
    }
}

/// What a command changed in a file, as one place: from the first line that
/// differs to the last.
pub fn difference(old: &str, new: &str) -> Vec<Hunk> {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let start = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let end = old[start..].iter().rev().zip(new[start..].iter().rev()).take_while(|(a, b)| a == b).count();
    let (gone, come) = (&old[start..old.len() - end], &new[start..new.len() - end]);
    if gone.is_empty() && come.is_empty() {
        return Vec::new();
    }
    let lines = gone.iter().map(|l| format!("-{l}")).chain(come.iter().map(|l| format!("+{l}"))).collect();
    vec![Hunk { old_start: start as u32 + 1, new_start: start as u32 + 1, lines }]
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    /// A folder of its own, removed at the end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let p = std::env::temp_dir().join(format!("muxin-live-view-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&p).unwrap();
            Dir(p.canonicalize().unwrap())
        }

        fn write(&self, path: &str, text: impl AsRef<[u8]>) -> String {
            let p = self.0.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, text).unwrap();
            p.display().to_string()
        }

        fn path(&self) -> String {
            self.0.display().to_string()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// As the machine's agent runs it: a plain sh, the script on stdin.
    fn sh(script: &str, home: &str) -> String {
        let mut c = Command::new("/bin/sh").arg("-s").env("HOME", home).env_remove("CLAUDE_CONFIG_DIR").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        c.stdin.take().unwrap().write_all(script.as_bytes()).unwrap();
        String::from_utf8_lossy(&c.wait_with_output().unwrap().stdout).into_owned()
    }

    #[test]
    fn finds_a_chat_by_its_id() {
        let d = Dir::new("chat");
        let chat = d.write(".claude/projects/-p-it's/0a-1b.jsonl", "{}");
        assert_eq!(sh(&chat_script("0a-1b").unwrap(), &d.path()).trim(), chat);
        assert_eq!(sh(&chat_script("0a-1c").unwrap(), &d.path()).trim(), "");
        for id in ["", "../x", "a b", "$(id)", "*"] {
            assert_eq!(chat_script(id), None, "{id}");
        }
    }

    #[test]
    fn lists_a_folder_and_what_changed_in_it() {
        let d = Dir::new("list");
        d.write("src/it's a.rs", "a");
        d.write("b.md", "b");
        d.write("node_modules/x/y.js", "x");
        d.write(".git/HEAD", "x");
        d.write("target/debug/z", "x");
        let first = Listing::read(&sh(&list_script(&d.path(), None), "/nowhere")).unwrap();
        assert_eq!(first.files.as_deref(), Some(&["b.md".to_string(), "src/it's a.rs".into()][..]));
        assert_eq!((first.changed.len(), first.cut), (0, false));
        // Nothing new: the names aren't sent again.
        let past = Mark { time: first.mark.time - 100, names: first.mark.names.clone() };
        let same = Listing::read(&sh(&list_script(&d.path(), Some(&past)), "/nowhere")).unwrap();
        assert_eq!(same.files, None);
        assert_eq!(same.changed.iter().map(|(p, _)| p.as_str()).collect::<Vec<_>>(), ["b.md", "src/it's a.rs"]);
        // The same text gives the same sum, another text another.
        d.write("b.md", "bb");
        d.write("c.md", "c");
        let more = Listing::read(&sh(&list_script(&d.path(), Some(&past)), "/nowhere")).unwrap();
        assert_eq!(more.files.map(|f| f.len()), Some(3));
        let sum = |l: &[(String, String)], p: &str| l.iter().find(|(q, _)| q == p).unwrap().1.clone();
        assert_ne!(sum(&same.changed, "b.md"), sum(&more.changed, "b.md"));
        assert_eq!(sum(&same.changed, "src/it's a.rs"), sum(&more.changed, "src/it's a.rs"));
        let later = Mark { time: first.mark.time + 1000, names: String::new() };
        assert_eq!(Listing::read(&sh(&list_script(&d.path(), Some(&later)), "/nowhere")).unwrap().changed, []);
    }

    #[test]
    fn the_home_folder_isnt_searched_to_the_bottom() {
        let d = Dir::new("home");
        d.write("a/b", "x");
        d.write("a/b2/c/d", "x");
        let l = Listing::read(&sh(&list_script(&d.path(), None), &d.path())).unwrap();
        assert_eq!(l.files, Some(vec!["a/b".to_string()]));
    }

    #[test]
    fn a_folder_that_is_gone() {
        assert_eq!(Listing::read(&sh(&list_script("/no/such folder", None), "/nowhere")), None);
        assert_eq!(Listing::read(""), None);
    }

    #[test]
    fn reads_a_file() {
        let d = Dir::new("file");
        let read = |p: &str| File::read(&sh(&file_script(p), "/nowhere")).unwrap();
        let p = d.write("sub/it's.md", "one\n\nfile=two\n");
        assert_eq!(read(&p), File { root: format!("{}/sub", d.path()), text: Text::Whole("one\n\nfile=two\n".into()) });
        assert_eq!(read(&d.write("empty", "")).text, Text::Whole(String::new()));
        assert_eq!(read(&d.write("pic.png", b"\x89PNG\0\0")).text, Text::Binary);
        assert_eq!(read(&d.write("big.txt", "x".repeat(MAX_TEXT + 1))).text, Text::Large);
        assert_eq!(read(&format!("{}/none", d.path())).text, Text::Gone);
        // In a git checkout: the checkout is its project.
        let git = Command::new("git").args(["init", "-q", &d.path()]).status();
        if git.is_ok_and(|s| s.success()) {
            assert_eq!(read(&p).root, d.path());
        }
    }

    #[test]
    fn the_text_of_a_secret_file_isnt_asked_for() {
        let d = Dir::new("secret");
        let p = d.write(".env", "TOKEN=abc");
        let out = sh(&file_script(&p), "/nowhere");
        assert!(!out.contains("abc"));
        assert_eq!(File::read(&out).unwrap().text, Text::Secret);
        // Nor through a link with a harmless name.
        std::os::unix::fs::symlink(&p, d.0.join("notes.txt")).unwrap();
        assert!(!sh(&file_script(&format!("{}/notes.txt", d.path())), "/nowhere").contains("abc"));
    }

    #[test]
    fn what_a_command_changed() {
        let lines = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(difference("a\nb\nc\n", "a\nb\nc\n"), []);
        assert_eq!(difference("a\nb\nc\n", "a\nX\nY\nc\n"), [Hunk { old_start: 2, new_start: 2, lines: lines(&["-b", "+X", "+Y"]) }]);
        assert_eq!(difference("a\na\n", "a\na\na\n"), [Hunk { old_start: 3, new_start: 3, lines: lines(&["+a"]) }]);
        assert_eq!(difference("a\n", ""), [Hunk { old_start: 1, new_start: 1, lines: lines(&["-a"]) }]);
    }
}
