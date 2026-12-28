//! Claude Code's chat lines (`~/.claude/projects/…/<id>.jsonl`), as the steps
//! the live view shows. The format is Claude Code's own and can change: what
//! isn't known is skipped, and `Reader::lost` says when nothing is known.

use serde_json::Value;

/// One place in a file that changed. Lines start with ' ', '-' or '+'.
#[derive(Debug, Clone, PartialEq)]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// `from`: the first line it asked for.
    Read { path: String, from: Option<u32> },
    /// Done, not only asked for. No hunks for a file that may hold secrets.
    Edit { path: String, hunks: Vec<Hunk> },
    Write { path: String, new: bool, hunks: Vec<Hunk> },
    /// A command, or another tool. `files`: those it names to read them.
    Command { what: String, command: String, files: Vec<String> },
    /// By a command that went well.
    Move { from: String, to: String },
    /// Written by something else than Claude's own tools, seen in the folder.
    Changed { path: String, hunks: Vec<Hunk> },
}

impl Step {
    /// The file it's about. None for a command.
    pub fn path(&self) -> Option<&str> {
        match self {
            Step::Read { path, .. } | Step::Edit { path, .. } | Step::Write { path, .. } | Step::Changed { path, .. } => Some(path),
            Step::Move { to, .. } => Some(to),
            Step::Command { .. } => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Now {
    #[default]
    Thinking,
    Working,
    /// Asked the user something.
    Waiting,
    Done,
}

/// Lines without one it knows before it says so.
const LOST: u32 = 50;

#[derive(Default)]
pub struct Reader {
    /// The calls without a result yet: (id, whether it asks the user, moves).
    calls: Vec<(String, bool, Vec<(String, String)>)>,
    done: bool,
    known: bool,
    unknown: u32,
}

impl Reader {
    /// The steps in the chat's next line.
    pub fn line(&mut self, line: &str) -> Vec<Step> {
        let Ok(v) = serde_json::from_str::<Value>(line) else { return Vec::new() };
        let content = &v["message"]["content"];
        let blocks = || content.as_array().into_iter().flatten();
        let mut steps = Vec::new();
        match v["type"].as_str() {
            Some("assistant") if content.is_array() => {
                self.known = true;
                self.done = v["message"]["stop_reason"] == "end_turn";
                for b in blocks().filter(|b| b["type"] == "tool_use") {
                    self.call(b, v["cwd"].as_str().unwrap_or("/"), &mut steps);
                }
            }
            Some("user") if !content.is_null() => {
                self.known = true;
                if v["isMeta"].as_bool() == Some(true) {
                    return steps;
                }
                let interrupted = |s: &Value| s.as_str().is_some_and(|s| s.starts_with("[Request interrupted by user"));
                self.done = interrupted(content) || blocks().any(|b| interrupted(&b["text"]));
                if self.done || content.is_string() {
                    self.calls.clear();
                }
                for b in blocks().filter(|b| b["type"] == "tool_result") {
                    let id = b["tool_use_id"].as_str().unwrap_or("");
                    let moves = match self.calls.iter().position(|(i, ..)| i == id) {
                        Some(i) => self.calls.remove(i).2,
                        None => Vec::new(),
                    };
                    if b["is_error"].as_bool() != Some(true) {
                        steps.extend(changed(&v["toolUseResult"]));
                        steps.extend(moves.into_iter().map(|(from, to)| Step::Move { from, to }));
                    }
                }
            }
            _ => self.unknown = self.unknown.saturating_add(1),
        }
        steps
    }

    fn call(&mut self, block: &Value, cwd: &str, steps: &mut Vec<Step>) {
        let (name, input) = (block["name"].as_str().unwrap_or(""), &block["input"]);
        let text = |key: &str| input[key].as_str().unwrap_or("").to_string();
        let asks = matches!(name, "AskUserQuestion" | "ExitPlanMode");
        let mut moves = Vec::new();
        match name {
            _ if asks => {}
            "Read" => steps.push(Step::Read { path: text("file_path"), from: input["offset"].as_u64().map(|n| n as u32) }),
            // Shown when they're done, with what changed.
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {}
            "Bash" => {
                let command = text("command");
                let named = named(&command, cwd);
                moves = named.moves;
                let first = || command.lines().map(str::trim).find(|l| !l.is_empty() && !l.starts_with('#')).unwrap_or("").to_string();
                let what = Some(text("description")).filter(|d| !d.is_empty()).unwrap_or_else(first);
                steps.push(Step::Command { what, command, files: named.reads });
            }
            _ => steps.push(Step::Command { what: in_words(name, input), command: String::new(), files: Vec::new() }),
        }
        self.calls.push((block["id"].as_str().unwrap_or("").to_string(), asks, moves));
    }

    pub fn now(&self) -> Now {
        if self.calls.iter().any(|(_, asks, _)| *asks) {
            Now::Waiting
        } else if !self.calls.is_empty() {
            Now::Working
        } else if self.done {
            Now::Done
        } else {
            Now::Thinking
        }
    }

    /// Many lines, and none of them known: the format has changed.
    pub fn lost(&self) -> bool {
        !self.known && self.unknown >= LOST
    }
}

/// The change a tool's result tells of, if it changed a file.
fn changed(result: &Value) -> Option<Step> {
    let path = result["filePath"].as_str().or(result["notebook_path"].as_str())?.to_string();
    let hunks = result["structuredPatch"].as_array().into_iter().flatten().map(|h| Hunk {
        old_start: h["oldStart"].as_u64().unwrap_or(0) as u32,
        new_start: h["newStart"].as_u64().unwrap_or(0) as u32,
        lines: h["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str().map(str::to_string)).collect(),
    });
    let hunks: Vec<Hunk> = if secret(&path) { Vec::new() } else { hunks.collect() };
    match result["type"].as_str() {
        Some("create") => {
            let lines: Vec<String> = result["content"].as_str().unwrap_or("").lines().map(|l| format!("+{l}")).collect();
            let hunks = if secret(&path) || lines.is_empty() { Vec::new() } else { vec![Hunk { old_start: 0, new_start: 1, lines }] };
            Some(Step::Write { path, new: true, hunks })
        }
        Some("update") => Some(Step::Write { path, new: false, hunks }),
        // A plan and other tools' results have a path too, but no change.
        _ if result.get("structuredPatch").is_some() || result.get("notebook_path").is_some() => Some(Step::Edit { path, hunks }),
        _ => None,
    }
}

/// A tool without a look of its own, in plain words.
fn in_words(name: &str, input: &Value) -> String {
    let text = |key: &str| input[key].as_str().unwrap_or("");
    match name {
        "Grep" | "Glob" => format!("Search for \"{}\"", text("pattern")),
        "WebSearch" => format!("Search the web for \"{}\"", text("query")),
        "WebFetch" => {
            let url = text("url");
            let host = url.split_once("://").map_or(url, |(_, rest)| rest).split(['/', '?', '#']).next().unwrap_or("");
            format!("Read a web page: {host}")
        }
        "Agent" | "Task" => format!("Helper: {}", text("description")),
        _ => match name.strip_prefix("mcp__").and_then(|n| n.split_once("__")) {
            Some((server, tool)) => format!("{} ({server})", tool.replace('_', " ")),
            None => name.to_string(),
        },
    }
}

/// A file that usually holds secrets: its name is shown, never its text.
pub fn secret(path: &str) -> bool {
    let path = path.replace('\\', "/").to_lowercase();
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
    if folder.split('/').any(|f| matches!(f, ".ssh" | ".gnupg" | ".aws")) {
        return true;
    }
    if name.ends_with(".pub") || [".example", ".sample", ".template"].iter().any(|e| name.ends_with(e)) {
        return false;
    }
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    name == ".env"
        || name.starts_with(".env.")
        || matches!(name, ".envrc" | ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials" | ".credentials.json")
        || name.starts_with("id_") && ext.is_empty()
        || matches!(ext, "env" | "pem" | "key" | "p12" | "pfx" | "jks" | "keystore" | "kdbx" | "tfvars")
        || matches!(stem, "secret" | "secrets" | "credentials") && matches!(ext, "" | "json" | "yaml" | "yml" | "toml" | "ini" | "txt")
}

#[derive(Default)]
struct Named {
    reads: Vec<String>,
    moves: Vec<(String, String)>,
}

/// The files a shell command names to read or move them. A guess from its
/// text: what the shell would fill in ($F, *.rs) is left out.
fn named(command: &str, cwd: &str) -> Named {
    let mut named = Named::default();
    // Unknown after a `cd` that can't be read.
    let mut cwd = Some(cwd.to_string());
    for words in commands(command) {
        let mut words = &words[..];
        if words.len() > 1 && words[0].text == "git" && words[1].text == "mv" {
            words = &words[1..];
        }
        let Some((program, args)) = words.split_first() else { continue };
        let program = program.text.rsplit('/').next().unwrap_or("");
        let mut args: Vec<&Word> = args.iter().filter(|w| !w.text.starts_with('-')).collect();
        if program == "cd" {
            cwd = match (&cwd, args.first()) {
                (Some(c), Some(w)) if w.plain => Some(join(c, &w.text)),
                _ => None,
            };
            continue;
        }
        let Some(cwd) = &cwd else { continue };
        match program {
            "mv" if args.len() > 1 && args.iter().all(|w| w.plain) => {
                let to = args.pop().map(|w| w.text.clone()).unwrap_or_default();
                let folder = args.len() > 1 || to.ends_with('/') || matches!(to.as_str(), "." | "..");
                for from in args {
                    let from = join(cwd, &from.text);
                    let name = from.rsplit('/').next().unwrap_or("");
                    let to = if folder { join(&join(cwd, &to), name) } else { join(cwd, &to) };
                    named.moves.push((from, to));
                }
            }
            "cat" | "head" | "tail" | "less" | "wc" | "bat" | "nl" | "grep" | "rg" | "sed" | "awk" | "jq" => {
                // The first is what to look for, or a script.
                let skip = matches!(program, "grep" | "rg" | "sed" | "awk" | "jq") as usize;
                let files = args.into_iter().skip(skip).filter(|w| w.plain && !w.text.is_empty() && !w.text.bytes().all(|b| b.is_ascii_digit()));
                named.reads.extend(files.map(|w| join(cwd, &w.text)));
            }
            _ => {}
        }
    }
    named
}

#[derive(Default)]
struct Word {
    text: String,
    /// Nothing in it for the shell to fill in.
    plain: bool,
}

/// A script's commands, as words: without comments, redirections and what's
/// written into files (<<'E' … E).
fn commands(script: &str) -> Vec<Vec<Word>> {
    let mut all: Vec<Vec<Word>> = vec![Vec::new()];
    let mut word: Option<Word> = None;
    // The next word is where a redirection goes; with the ends of <<E texts.
    let (mut redirect, mut heredoc) = (false, false);
    let mut ends: Vec<String> = Vec::new();
    let mut chars = script.chars().peekable();
    loop {
        let c = chars.next();
        let ends_word = c.is_none_or(|c| c.is_whitespace() || matches!(c, ';' | '|' | '&' | '(' | ')' | '<' | '>'));
        if ends_word && let Some(w) = word.take() {
            if heredoc {
                ends.push(w.text);
            } else if !(redirect || matches!(c, Some('<' | '>')) && w.text.bytes().all(|b| b.is_ascii_digit())) {
                all.last_mut().unwrap().push(w);
            }
            (redirect, heredoc) = (false, false);
        }
        let Some(c) = c else { break };
        let new = || Word { text: String::new(), plain: true };
        match c {
            '\n' => {
                for end in ends.drain(..) {
                    // Its text, up to the line that is only its end.
                    loop {
                        let mut line = String::new();
                        while let Some(c) = chars.next_if(|c| *c != '\n') {
                            line.push(c);
                        }
                        if chars.next().is_none() || line.trim_start_matches('\t') == end {
                            break;
                        }
                    }
                }
                all.push(Vec::new());
            }
            c if c.is_whitespace() => {}
            ';' | '|' | '(' | ')' => all.push(Vec::new()),
            // 2>&1 has a file's number after it.
            '&' if redirect => {}
            '&' if chars.next_if_eq(&'>').is_some() => redirect = true,
            '&' => all.push(Vec::new()),
            '<' | '>' => {
                redirect = true;
                while let Some(next) = chars.next_if(|n| *n == c) {
                    // <<< is a text, not the start of one.
                    heredoc = next == '<' && !heredoc;
                }
                if heredoc {
                    chars.next_if_eq(&'-');
                }
            }
            '#' if word.is_none() => while chars.next_if(|c| *c != '\n').is_some() {},
            '\'' => {
                let w = word.get_or_insert_with(new);
                w.text.extend(chars.by_ref().take_while(|c| *c != '\''));
            }
            '"' => {
                let w = word.get_or_insert_with(new);
                while let Some(c) = chars.next().filter(|c| *c != '"') {
                    match c {
                        '\\' => w.text.extend(chars.next()),
                        _ => {
                            w.plain &= !matches!(c, '$' | '`');
                            w.text.push(c);
                        }
                    }
                }
            }
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(c) => word.get_or_insert_with(new).text.push(c),
            },
            c => {
                let w = word.get_or_insert_with(new);
                w.plain &= !matches!(c, '$' | '`' | '*' | '?' | '[' | '{') && !(c == '~' && w.text.is_empty());
                w.text.push(c);
            }
        }
    }
    all.retain(|c| !c.is_empty());
    all
}

/// `path` from `cwd`, without its . and ..
fn join(cwd: &str, path: &str) -> String {
    let whole = if path.starts_with('/') { path.to_string() } else { format!("{cwd}/{path}") };
    let mut parts: Vec<&str> = Vec::new();
    for part in whole.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(id: &str, name: &str, input: Value) -> String {
        json!({ "type": "assistant", "cwd": "/p", "message": { "role": "assistant", "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } }).to_string()
    }

    fn result(id: &str, error: bool, detail: Value) -> String {
        json!({ "type": "user", "cwd": "/p", "toolUseResult": detail, "message": { "role": "user", "content": [{ "type": "tool_result", "tool_use_id": id, "is_error": error, "content": "x" }] } }).to_string()
    }

    fn patch() -> Value {
        json!([{ "oldStart": 3, "oldLines": 2, "newStart": 3, "newLines": 2, "lines": [" a", "-b", "+c"] }])
    }

    fn hunk() -> Hunk {
        Hunk { old_start: 3, new_start: 3, lines: vec![" a".into(), "-b".into(), "+c".into()] }
    }

    fn command(text: &str) -> (Vec<String>, Vec<Step>) {
        let mut r = Reader::default();
        let files = match r.line(&call("1", "Bash", json!({ "command": text }))).remove(0) {
            Step::Command { files, .. } => files,
            s => panic!("{s:?}"),
        };
        (files, r.line(&result("1", false, json!({ "stdout": "" }))))
    }

    #[test]
    fn a_read_shows_at_once() {
        let mut r = Reader::default();
        assert_eq!(r.line(&call("1", "Read", json!({ "file_path": "/p/a.rs", "offset": 40 }))), [Step::Read { path: "/p/a.rs".into(), from: Some(40) }]);
        assert_eq!(r.now(), Now::Working);
        assert_eq!(r.line(&result("1", false, json!({ "type": "text" }))), []);
        assert_eq!(r.now(), Now::Thinking);
    }

    #[test]
    fn an_edit_shows_once_its_done() {
        let mut r = Reader::default();
        assert_eq!(r.line(&call("1", "Edit", json!({ "file_path": "/p/a.rs", "old_string": "b", "new_string": "c" }))), []);
        assert_eq!(r.line(&result("1", false, json!({ "filePath": "/p/a.rs", "oldString": "b", "structuredPatch": patch() }))), [Step::Edit { path: "/p/a.rs".into(), hunks: vec![hunk()] }]);
    }

    #[test]
    fn an_edit_that_failed_or_was_refused_isnt_shown() {
        let mut r = Reader::default();
        r.line(&call("1", "Edit", json!({ "file_path": "/p/a.rs" })));
        assert_eq!(r.line(&result("1", true, json!("Error: String to replace not found"))), []);
        assert_eq!(r.now(), Now::Thinking);
    }

    #[test]
    fn an_edit_whose_call_came_before_the_part_that_was_read() {
        let mut r = Reader::default();
        assert_eq!(r.line(&result("9", false, json!({ "filePath": "/p/a.rs", "oldString": "b", "structuredPatch": patch() }))), [Step::Edit { path: "/p/a.rs".into(), hunks: vec![hunk()] }]);
    }

    #[test]
    fn a_new_file_is_all_new_lines() {
        let mut r = Reader::default();
        r.line(&call("1", "Write", json!({ "file_path": "/p/n.md", "content": "one\ntwo\n" })));
        let got = r.line(&result("1", false, json!({ "type": "create", "filePath": "/p/n.md", "content": "one\ntwo\n", "structuredPatch": [] })));
        assert_eq!(got, [Step::Write { path: "/p/n.md".into(), new: true, hunks: vec![Hunk { old_start: 0, new_start: 1, lines: vec!["+one".into(), "+two".into()] }] }]);
    }

    #[test]
    fn a_file_written_over_shows_what_changed() {
        let mut r = Reader::default();
        r.line(&call("1", "Write", json!({ "file_path": "/p/n.md", "content": "c" })));
        let got = r.line(&result("1", false, json!({ "type": "update", "filePath": "/p/n.md", "content": "c", "structuredPatch": patch() })));
        assert_eq!(got, [Step::Write { path: "/p/n.md".into(), new: false, hunks: vec![hunk()] }]);
    }

    #[test]
    fn the_text_of_a_secret_file_is_left_out() {
        let mut r = Reader::default();
        assert_eq!(r.line(&result("1", false, json!({ "filePath": "/p/.env", "oldString": "b", "structuredPatch": patch() }))), [Step::Edit { path: "/p/.env".into(), hunks: vec![] }]);
        assert_eq!(r.line(&result("2", false, json!({ "type": "create", "filePath": "/p/k.pem", "content": "x" }))), [Step::Write { path: "/p/k.pem".into(), new: true, hunks: vec![] }]);
        for p in ["/p/.env", "/p/.env.local", ".envrc", "/h/.ssh/config", "/h/.ssh/id_ed25519", "/p/server.KEY", "/h/.netrc", "/h/.aws/credentials", "C:\\p\\.env", "/p/secrets.yaml", "/p/id_rsa"] {
            assert!(secret(p), "{p}");
        }
        for p in ["/p/.env.example", "/p/src/environment.rs", "/p/keyboard.rs", "/p/id_rsa.pub", "/p/src/secrets.rs"] {
            assert!(!secret(p), "{p}");
        }
    }

    #[test]
    fn a_command_has_claudes_own_words() {
        let mut r = Reader::default();
        assert_eq!(
            r.line(&call("1", "Bash", json!({ "command": "cargo test", "description": "Run the tests" }))),
            [Step::Command { what: "Run the tests".into(), command: "cargo test".into(), files: vec![] }]
        );
        // Without them: its first line that isn't a comment.
        assert_eq!(
            r.line(&call("2", "Bash", json!({ "command": "# Affects: nothing\n\nls -la\npwd" }))),
            [Step::Command { what: "ls -la".into(), command: "# Affects: nothing\n\nls -la\npwd".into(), files: vec![] }]
        );
    }

    #[test]
    fn a_command_lights_the_files_it_reads() {
        assert_eq!(command("cat src/a.rs | head -20").0, ["/p/src/a.rs"]);
        assert_eq!(command("cd src && sed -n '1,20p' a.rs ../b.rs").0, ["/p/src/a.rs", "/p/b.rs"]);
        assert_eq!(command("grep -n 'a | b.rs' \"my file.txt\" 2>/dev/null").0, ["/p/my file.txt"]);
        assert_eq!(command("cat $F *.rs; echo a.rs").0, [] as [&str; 0]);
        // What's written into a file isn't a command.
        assert_eq!(command("cat > new.py <<'E'\ncat old.py\nE\nhead x.py").0, ["/p/x.py"]);
    }

    #[test]
    fn a_move_shows_once_its_done() {
        let mv = |a: &str, b: &str| Step::Move { from: a.into(), to: b.into() };
        assert_eq!(command("mv a.rs b.rs").1, [mv("/p/a.rs", "/p/b.rs")]);
        assert_eq!(command("cd src; git mv -f a.rs old/").1, [mv("/p/src/a.rs", "/p/src/old/a.rs")]);
        assert_eq!(command("mv a b dir").1, [mv("/p/a", "/p/dir/a"), mv("/p/b", "/p/dir/b")]);
        assert_eq!(command("mv \"$A\" b; echo mv a b").1, []);
        let mut r = Reader::default();
        r.line(&call("1", "Bash", json!({ "command": "mv a b" })));
        assert_eq!(r.line(&result("1", true, json!("Error: Exit code 1"))), []);
    }

    #[test]
    fn other_tools_in_plain_words() {
        let mut r = Reader::default();
        let mut what = |name: &str, input: Value| match r.line(&call("1", name, input)).remove(0) {
            Step::Command { what, .. } => what,
            s => panic!("{s:?}"),
        };
        assert_eq!(what("Grep", json!({ "pattern": "fn main" })), "Search for \"fn main\"");
        assert_eq!(what("WebSearch", json!({ "query": "gpui" })), "Search the web for \"gpui\"");
        assert_eq!(what("WebFetch", json!({ "url": "https://a.b/c?d=e" })), "Read a web page: a.b");
        assert_eq!(what("Agent", json!({ "description": "Find the bug" })), "Helper: Find the bug");
        assert_eq!(what("mcp__claude-artifacts__read_file", json!({})), "read file (claude-artifacts)");
        assert_eq!(what("Something", json!({})), "Something");
    }

    #[test]
    fn what_its_doing_now() {
        let mut r = Reader::default();
        let said = |stop: Value| json!({ "type": "assistant", "message": { "role": "assistant", "stop_reason": stop, "content": [{ "type": "text", "text": "Hi" }] } }).to_string();
        let user = |t: &str| json!({ "type": "user", "message": { "role": "user", "content": t } }).to_string();
        r.line(&user("Do it"));
        assert_eq!(r.now(), Now::Thinking);
        r.line(&said(Value::Null));
        assert_eq!(r.now(), Now::Thinking);
        // Two at once: working till both are done.
        r.line(&call("1", "Bash", json!({ "command": "a" })));
        r.line(&call("2", "Bash", json!({ "command": "b" })));
        r.line(&result("1", false, json!({})));
        assert_eq!(r.now(), Now::Working);
        r.line(&result("2", false, json!({})));
        assert_eq!(r.now(), Now::Thinking);
        assert_eq!(r.line(&call("3", "AskUserQuestion", json!({ "questions": [] }))), []);
        assert_eq!(r.now(), Now::Waiting);
        r.line(&result("3", false, json!({})));
        r.line(&said(json!("end_turn")));
        assert_eq!(r.now(), Now::Done);
        r.line(&call("4", "Bash", json!({ "command": "a" })));
        r.line(&user("[Request interrupted by user]"));
        assert_eq!(r.now(), Now::Done);
    }

    #[test]
    fn lines_it_doesnt_know() {
        let mut r = Reader::default();
        for l in ["", "not json", "[]", "{\"type\":\"user\"}", "{\"type\":\"assistant\",\"message\":{\"content\":[7]}}"] {
            assert_eq!(r.line(l), [], "{l}");
        }
        assert!(!r.lost());
        let mut r = Reader::default();
        for _ in 0..50 {
            r.line("{\"kind\":\"new\"}");
        }
        assert!(r.lost());
        r.line(&call("1", "Read", json!({ "file_path": "/p/a" })));
        assert!(!r.lost());
    }
}
