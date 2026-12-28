//! The files a Claude Code chat worked on, from the chat's own record on the
//! machine (`~/.claude/projects/<folder, dashed>/<id>.jsonl`), and the text of
//! one. Both are read as the Logs page reads a file, so any agent that has
//! that can do it. Nothing is written. The record's format is Claude Code's
//! own: when it changes, there are no files here, and nothing else breaks.

use std::sync::Arc;

use serde_json::Value;

use super::Engine;
use super::logs::LogSource;

/// Tool calls read at first, and after that: the last one, to see whether
/// there's anything new, then as many as it takes to reach what's known.
/// (Each comes with all it wrote, over the machine's connection.)
const FIRST: u64 = 200;
const AGAIN: [u64; 2] = [1, 12];
/// The most of a file that's read, in lines: what the agent gives at once.
const LINES: u64 = 5000;

/// A file a chat worked on. Times are the record's (RFC 3339, UTC), so they
/// sort as text.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatFile {
    pub path: String,
    /// When the chat last read or wrote it, and last wrote it.
    pub used: String,
    pub written: Option<String>,
}

impl ChatFile {
    pub fn is_markdown(&self) -> bool {
        is_markdown(&self.path)
    }
}

pub fn is_markdown(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| ["md", "markdown", "mdx"].iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// A file's text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileText {
    pub text: String,
    /// It's longer: this is its end.
    pub cut: bool,
}

/// Where Claude Code keeps the record of a chat that started in `cwd`.
fn record(cwd: &str, conversation: &str) -> Option<String> {
    let id_ok = !conversation.is_empty() && conversation.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    let dashed: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    (id_ok && cwd.starts_with('/')).then(|| format!("~/.claude/projects/{dashed}/{conversation}.jsonl"))
}

/// The file tool calls in lines of a record, oldest first.
fn calls(lines: &[String]) -> Vec<ChatFile> {
    let mut out = Vec::new();
    for v in lines.iter().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let at = v["timestamp"].as_str().unwrap_or_default();
        for call in v["message"]["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "tool_use") {
            let writes = match call["name"].as_str() {
                Some("Write" | "Edit" | "MultiEdit") => true,
                Some("Read") => false,
                _ => continue,
            };
            if let Some(path) = call["input"]["file_path"].as_str().filter(|p| p.starts_with('/')) {
                out.push(ChatFile { path: path.into(), used: at.into(), written: writes.then(|| at.into()) });
            }
        }
    }
    out
}

/// Whether the calls in the last `n` lines asked for (`got` came) go back to
/// `last`, so that none in between was missed.
fn reaches(calls: &[ChatFile], got: u64, n: u64, last: &str) -> bool {
    got < n || calls.first().is_some_and(|c| c.used.as_str() <= last)
}

/// Adds calls to the files known, the one used last first.
pub fn add(known: &mut Vec<ChatFile>, calls: Vec<ChatFile>) {
    for c in calls {
        match known.iter_mut().find(|k| k.path == c.path) {
            Some(k) => {
                k.used = c.used.max(std::mem::take(&mut k.used));
                k.written = c.written.max(k.written.take());
            }
            None => known.push(c),
        }
    }
    known.sort_by(|a, b| b.used.cmp(&a.used));
}

/// The Markdown file written last.
pub fn newest(known: &[ChatFile]) -> Option<&ChatFile> {
    known.iter().filter(|f| f.is_markdown() && f.written.is_some()).max_by(|a, b| a.written.cmp(&b.written))
}

impl Engine {
    /// The file tool calls of a chat since `last` (all it can find when None).
    pub async fn chat_files(self: &Arc<Self>, machine_id: &str, cwd: &str, conversation: &str, last: Option<&str>) -> Result<Vec<ChatFile>, String> {
        if self.demo_world().is_some() {
            return Ok(demo_files(conversation));
        }
        let source = LogSource::file(&record(cwd, conversation).ok_or("This chat keeps no record Muxin can read.")?);
        // Only lines with a tool call's file (JSON without spaces, as Claude Code writes it).
        let filter = Some("\"file_path\":\"");
        for n in AGAIN.into_iter().filter(|_| last.is_some()) {
            let lines = self.read_logs(machine_id, &source, n, filter).await?;
            let calls = calls(&lines);
            if reaches(&calls, lines.len() as u64, n, last.unwrap_or_default()) {
                return Ok(calls);
            }
        }
        match self.read_logs(machine_id, &source, FIRST, filter).await {
            Ok(lines) => Ok(calls(&lines)),
            // A chat has no record until its first message.
            Err(e) if e.starts_with("There's no ") => Ok(Vec::new()),
            Err(e) => Err(e),
        }
    }

    /// The text of a file on a machine.
    pub async fn read_text(self: &Arc<Self>, machine_id: &str, path: &str) -> Result<FileText, String> {
        if self.demo_world().is_some() {
            return demo_text(path).map(|t| FileText { text: t.into(), cut: false }).ok_or_else(|| format!("There's no {path} on this machine."));
        }
        text_of(self.read_logs(machine_id, &LogSource::file(path), LINES, None).await?)
    }
}

fn text_of(lines: Vec<String>) -> Result<FileText, String> {
    if lines.iter().any(|l| l.contains('\0')) {
        return Err("This isn't a text file.".into());
    }
    Ok(FileText { cut: lines.len() as u64 >= LINES, text: lines.join("\n") })
}

fn demo_files(conversation: &str) -> Vec<ChatFile> {
    if !conversation.starts_with("claude-7f3a") {
        return Vec::new();
    }
    let file = |path: &str, at: &str, wrote: bool| ChatFile { path: format!("/Users/ci/code/checkout/{path}"), used: at.into(), written: wrote.then(|| at.into()) };
    vec![file("docs/notes.md", "2026-10-12T16:02:00Z", true), file("e2e/checkout.spec.ts", "2026-10-12T16:04:00Z", false), file("docs/coupons.md", "2026-10-12T16:09:00Z", true)]
}

fn demo_text(path: &str) -> Option<&'static str> {
    Some(match path.rsplit('/').next()? {
        "coupons.md" => include_str!("demo_coupons.md"),
        "notes.md" => "# Notes\n\n- [ ] Ask about gift cards\n- [x] Read the tax rules\n",
        "checkout.spec.ts" => "import { test, expect } from \"@playwright/test\";\n\ntest(\"a coupon comes off before tax\", async ({ page }) => {\n  await page.goto(\"/checkout\");\n});\n",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(at: &str, tool: &str, path: &str) -> String {
        serde_json::json!({ "type": "assistant", "timestamp": at, "message": { "content": [{ "type": "text", "text": "x" }, { "type": "tool_use", "name": tool, "input": { "file_path": path, "content": "y" } }] } }).to_string()
    }

    #[test]
    fn finds_a_chats_record() {
        assert_eq!(record("/home/a/my_app.v2", "5f-0c").as_deref(), Some("~/.claude/projects/-home-a-my-app-v2/5f-0c.jsonl"));
        for (cwd, id) in [("/a", ""), ("/a", "../../x"), ("", "5f"), ("C:\\a", "5f")] {
            assert_eq!(record(cwd, id), None, "{cwd} {id}");
        }
    }

    #[test]
    fn lists_the_files_a_chat_used() {
        let lines = [
            line("2026-01-01T10:00:00Z", "Write", "/a/one.md"),
            line("2026-01-01T10:01:00Z", "Edit", "/a/two.MD"),
            line("2026-01-01T10:02:00Z", "Read", "/a/one.md"),
            line("2026-01-01T10:03:00Z", "Write", "/a/x.rs"),
            line("2026-01-01T10:04:00Z", "Glob", "/a/no"),
            line("2026-01-01T10:05:00Z", "Write", "relative.md"),
            "not json \"file_path\":\"/a/b.md\"".into(),
            "{\"message\":{\"content\":\"text\"}}".into(),
        ];
        let mut known = Vec::new();
        add(&mut known, calls(&lines));
        assert_eq!(known.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(), ["/a/x.rs", "/a/one.md", "/a/two.MD"]);
        // Reading a file isn't writing it: two.MD is the newest.
        assert_eq!(newest(&known).unwrap().path, "/a/two.MD");
        let before = known.clone();
        add(&mut known, calls(&lines));
        assert_eq!(known, before, "the same calls again change nothing");
        add(&mut known, calls(&[line("2026-01-01T11:00:00Z", "Edit", "/a/one.md")]));
        assert_eq!((newest(&known).unwrap().path.as_str(), known.len()), ("/a/one.md", 3));
    }

    #[test]
    fn asks_for_more_only_when_some_may_be_missing() {
        let calls = calls(&[line("2026-01-01T10:05:00Z", "Write", "/a/1.md"), line("2026-01-01T10:06:00Z", "Write", "/a/2.md")]);
        assert!(reaches(&calls, 2, 2, "2026-01-01T10:05:00Z"));
        assert!(!reaches(&calls, 2, 2, "2026-01-01T10:04:00Z"), "one between may be missing");
        assert!(reaches(&calls, 2, 12, "2026-01-01T10:04:00Z"), "that's all there is");
        assert!(!reaches(&[], 1, 1, "2026-01-01T10:04:00Z"), "a line that isn't a file's call says nothing");
    }

    #[test]
    fn says_when_a_file_is_cut_or_not_text() {
        assert_eq!(text_of(vec!["a".into(), "".into(), "b".into()]).unwrap(), FileText { text: "a\n\nb".into(), cut: false });
        assert!(text_of(vec!["x".into(); LINES as usize]).unwrap().cut);
        assert!(text_of(vec!["a\0b".into()]).is_err());
    }
}
