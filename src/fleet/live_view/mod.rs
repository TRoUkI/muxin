//! What the agents are doing, for the live view's window (ui/live_view.rs).
//! It only reads: Claude Code's chat files and the project's files.

pub mod demo;
pub mod folder;
pub mod rows;
pub mod steps;
pub mod tiles;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

use super::link::{CLOSE, DATA, Link};
use super::sessions::SessionInfo;
use folder::{File, Listing, Mark, Text};
use steps::{Now, Reader, Step};

/// The chat's lines read at first, for what it did last.
const FIRST_LINES: u32 = 100;
/// How often a folder is looked at while a command runs.
const CHECK: Duration = Duration::from_secs(2);
/// Files a command changed, shown from one check.
const CHANGES: usize = 3;
/// Texts kept to tell what a command changed in them.
const TEXTS: usize = 50;

/// A step, with its file as it was just after.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub step: Step,
    /// The folder of the tree it's in.
    pub root: String,
    /// None for a command.
    pub text: Option<Arc<Text>>,
}

impl From<Step> for Shown {
    fn from(step: Step) -> Shown {
        Shown { step, root: String::new(), text: None }
    }
}

#[derive(Debug, PartialEq)]
pub struct Tree {
    pub root: String,
    /// Every file, from the root, in order.
    pub files: Vec<String>,
    /// There are more.
    pub cut: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Comes before the steps in it.
    Tree(Arc<Tree>),
    Step(Shown),
    Now(Now),
    /// The chat's format isn't known (any more).
    Lost,
    /// Why there's nothing to follow for now.
    Problem(String),
}

/// An agent with a tile.
#[derive(Debug, Clone, PartialEq)]
pub struct Agent {
    /// Its session's.
    pub id: String,
    pub machine_id: String,
    pub machine: String,
    pub title: String,
    pub cwd: String,
    /// Claude Code's id of the chat.
    pub conversation: Option<String>,
    /// It waits for the user.
    pub waiting: bool,
}

/// The sessions with a tile: Claude Code, working or waiting for the user.
pub fn agents(sessions: &[SessionInfo], machine: impl Fn(&str) -> String) -> Vec<Agent> {
    let shown = |s: &&SessionInfo| s.agent == "claude" && s.status == "running" && matches!(s.state.as_str(), "working" | "needs_you");
    let agent = |s: &SessionInfo| Agent {
        id: s.id.clone(),
        machine_id: s.machine_id.clone(),
        machine: machine(&s.machine_id),
        title: if s.title.is_empty() { s.name.clone() } else { s.title.clone() },
        cwd: s.cwd.clone(),
        conversation: s.conversation_id.clone(),
        waiting: s.state == "needs_you",
    };
    sessions.iter().filter(shown).map(agent).collect()
}

/// "2 working, 1 waiting for you"
pub fn summary(agents: &[Agent]) -> String {
    let waiting = agents.iter().filter(|a| a.waiting).count();
    match (agents.len() - waiting, waiting) {
        (0, 0) => "No agent is working".into(),
        (w, 0) => format!("{w} working"),
        (0, n) => format!("{n} waiting for you"),
        (w, n) => format!("{w} working, {n} waiting for you"),
    }
}

/// Follows one Claude Code session until `tx` closes. An error says why it
/// couldn't go on; asking again later may work.
pub async fn follow(link: &Arc<Link>, id: &str, cwd: &str, tx: &UnboundedSender<Event>) -> Result<(), String> {
    let script = folder::chat_script(id).ok_or("This session has no chat to follow.")?;
    let mut f = Follower::new(link, cwd, tx);
    f.check().await;
    let chat = f.run(script).await?.trim_end().to_string();
    if chat.is_empty() {
        return Err("Its chat isn't on this machine yet.".into());
    }
    let (channel, mut frames) = link.open_channel();
    // Closes it when this ends, or is dropped with the window.
    let _open = Open { link: link.clone(), channel };
    let source = json!({ "kind": "file", "target": chat });
    let reply = link.request(json!({ "op": "logs", "channel": channel, "source": source, "lines": FIRST_LINES }), Duration::from_secs(20)).await?;
    if reply["ok"].as_bool() != Some(true) {
        return Err(reply["error"].as_str().unwrap_or("Its chat couldn't be opened.").to_string());
    }
    let mut tick = tokio::time::interval(CHECK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = tx.closed() => return Ok(()),
            frame = frames.recv() => {
                let mut lines = Vec::new();
                let mut next = frame;
                // Everything that's here: a burst counts as one.
                loop {
                    match next {
                        Some((DATA, bytes)) => lines.extend(bytes),
                        Some((CLOSE, _)) | None => return Err("Its chat stopped.".into()),
                        Some(_) => {}
                    }
                    match frames.try_recv() {
                        Ok(more) => next = Some(more),
                        Err(_) => break,
                    }
                }
                f.lines(&String::from_utf8_lossy(&lines)).await;
            }
            _ = tick.tick(), if f.stale => f.check().await,
        }
    }
}

struct Open {
    link: Arc<Link>,
    channel: u32,
}

impl Drop for Open {
    fn drop(&mut self) {
        self.link.close_channel(self.channel);
    }
}

struct Follower {
    link: Arc<Link>,
    tx: UnboundedSender<Event>,
    reader: Reader,
    now: Option<Now>,
    lost: bool,
    root: String,
    mark: Option<Mark>,
    /// The folder may have changed since the last check.
    stale: bool,
    /// Changed by Claude's own tools since then: shown already.
    own: HashSet<String>,
    /// By path: the sum of a file's text at the last check that saw it.
    sums: HashMap<String, String>,
    texts: HashMap<String, Arc<Text>>,
}

impl Follower {
    fn new(link: &Arc<Link>, cwd: &str, tx: &UnboundedSender<Event>) -> Follower {
        Follower {
            link: link.clone(),
            tx: tx.clone(),
            reader: Reader::default(),
            now: None,
            lost: false,
            root: cwd.to_string(),
            mark: None,
            stale: false,
            own: HashSet::new(),
            sums: HashMap::new(),
            texts: HashMap::new(),
        }
    }

    fn tell(&self, event: Event) {
        let _ = self.tx.send(event);
    }

    async fn run(&self, script: String) -> Result<String, String> {
        let reply = self.link.request(json!({ "op": "sh", "script": script, "timeout": 15, "login": false }), Duration::from_secs(25)).await?;
        if reply["ok"].as_bool() != Some(true) || reply["timed_out"].as_bool() == Some(true) {
            return Err(reply["error"].as_str().unwrap_or("The machine took too long to answer.").to_string());
        }
        Ok(reply["stdout"].as_str().unwrap_or("").to_string())
    }

    async fn lines(&mut self, text: &str) {
        let mut steps: Vec<Step> = text.lines().flat_map(|l| self.reader.line(l)).collect();
        // Older ones than a tile can show; but never the last file.
        let last = steps.iter().rposition(|s| s.path().is_some());
        let first = steps.len().saturating_sub(tiles::TRAIL).min(last.unwrap_or(usize::MAX));
        let steps = steps.split_off(first);
        for step in steps {
            if matches!(step, Step::Command { .. } | Step::Write { .. } | Step::Move { .. }) {
                self.stale = true;
            }
            if let Step::Edit { path, .. } | Step::Write { path, .. } = &step {
                self.own.insert(path.clone());
            }
            self.show(step).await;
        }
        let now = self.reader.now();
        if self.now != Some(now) {
            self.now = Some(now);
            self.tell(Event::Now(now));
        }
        if self.reader.lost() && !self.lost {
            self.lost = true;
            self.tell(Event::Lost);
        }
    }

    /// Sends a step with its file's text, and the tree it's in when that's another.
    async fn show(&mut self, step: Step) {
        let mut text = None;
        if let Some(path) = step.path().map(str::to_string) {
            let file = self.run(folder::file_script(&path)).await.ok().and_then(|out| File::read(&out));
            if let Some(file) = file {
                if !inside(&self.root, &path) && file.text != Text::Gone {
                    self.root = file.root;
                    self.mark = None;
                    self.check_tree().await;
                }
                text = Some(self.keep(&path, file.text));
            }
        }
        self.tell(Event::Step(Shown { step, root: self.root.clone(), text }));
    }

    fn keep(&mut self, path: &str, text: Text) -> Arc<Text> {
        if self.texts.len() >= TEXTS {
            self.texts.clear();
        }
        let text = Arc::new(text);
        self.texts.insert(path.to_string(), text.clone());
        text
    }

    /// Looks at the folder: its files, and what changed in them by itself.
    async fn check(&mut self) {
        // Once more after the last command is done.
        self.stale = self.reader.now() == Now::Working;
        for path in self.check_tree().await {
            let old = self.texts.get(&path).cloned();
            let Some(file) = self.run(folder::file_script(&path)).await.ok().and_then(|out| File::read(&out)) else { continue };
            let text = self.keep(&path, file.text);
            let hunks = match (old.as_deref(), &*text) {
                (Some(Text::Whole(old)), Text::Whole(new)) => folder::difference(old, new),
                _ => Vec::new(),
            };
            self.tell(Event::Step(Shown { step: Step::Changed { path, hunks }, root: self.root.clone(), text: Some(text) }));
        }
    }

    /// Sends the tree when it's another, and tells which files changed.
    async fn check_tree(&mut self) -> Vec<String> {
        let own = std::mem::take(&mut self.own);
        let listing = self.run(folder::list_script(&self.root, self.mark.as_ref())).await.ok().and_then(|out| Listing::read(&out));
        let Some(l) = listing else { return Vec::new() };
        self.mark = Some(l.mark);
        if let Some(files) = l.files {
            self.tell(Event::Tree(Arc::new(Tree { root: self.root.clone(), files, cut: l.cut })));
        }
        let mut changed = Vec::new();
        for (file, sum) in l.changed {
            let path = format!("{}/{file}", self.root.trim_end_matches('/'));
            let same = self.sums.insert(path.clone(), sum.clone()) == Some(sum);
            if !same && !own.contains(&path) && changed.len() < CHANGES {
                changed.push(path);
            }
        }
        changed
    }
}

/// Whether `path` is somewhere in `folder`.
fn inside(folder: &str, path: &str) -> bool {
    path.strip_prefix(folder.trim_end_matches('/')).is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::fleet::link_e2e::{TestAgent, runtime};
    use serde_json::Value;
    use std::io::Write;
    use std::path::Path;

    #[test]
    fn whats_inside_a_folder() {
        assert!(inside("/p", "/p/a") && inside("/", "/a") && inside("/p/", "/p/a/b"));
        assert!(!inside("/p", "/pq/a") && !inside("/p", "/p"));
    }

    #[test]
    fn which_sessions_have_a_tile() {
        let s = |name: &str, agent: &str, status: &str, state: &str| SessionInfo {
            id: format!("m/{name}"),
            machine_id: "m".into(),
            name: name.into(),
            agent: agent.into(),
            status: status.into(),
            state: state.into(),
            ..Default::default()
        };
        let all = [s("a", "claude", "running", "working"), s("b", "claude", "running", "needs_you"), s("c", "claude", "running", "done"), s("d", "claude", "exited", "working"), s("e", "codex", "running", "working")];
        let shown = agents(&all, |m| m.to_uppercase());
        assert_eq!(shown.iter().map(|a| (a.id.as_str(), a.machine.as_str(), a.title.as_str(), a.waiting)).collect::<Vec<_>>(), [("m/a", "M", "a", false), ("m/b", "M", "b", true)]);
        assert_eq!(summary(&shown), "1 working, 1 waiting for you");
        assert_eq!([summary(&shown[..1]), summary(&shown[1..]), summary(&[])], ["1 working", "1 waiting for you", "No agent is working"]);
    }

    fn add(chat: &Path, line: Value) {
        let mut f = std::fs::OpenOptions::new().append(true).create(true).open(chat).unwrap();
        writeln!(f, "{line}").unwrap();
    }

    fn call(id: &str, name: &str, input: Value) -> Value {
        json!({ "type": "assistant", "cwd": "/", "message": { "content": [{ "type": "tool_use", "id": id, "name": name, "input": input }] } })
    }

    fn result(id: &str, detail: Value) -> Value {
        json!({ "type": "user", "toolUseResult": detail, "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": "" }] } })
    }

    /// The next event that `wanted` takes, within ten seconds.
    async fn next<T>(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Event>, what: &str, wanted: impl Fn(&Event) -> Option<T>) -> T {
        let mut seen = Vec::new();
        let find = async {
            loop {
                let e = rx.recv().await.expect("it goes on");
                if let Some(t) = wanted(&e) {
                    return t;
                }
                seen.push(format!("{e:?}").chars().take(300).collect::<String>());
            }
        };
        match tokio::time::timeout(Duration::from_secs(10), find).await {
            Ok(t) => t,
            Err(_) => panic!("no {what}; got {seen:#?}"),
        }
    }

    /// Against a real agent (see fleet/link_e2e.rs): MUXIN_TEST_AGENT.
    #[test]
    #[ignore]
    fn follows_a_session() {
        runtime().block_on(async {
            let (machine, link) = TestAgent::start("liveview", None).await;
            let home = machine.home.canonicalize().unwrap();
            let (p, other) = (home.join("proj"), home.join("other"));
            let chat = home.join(".claude/projects/-proj/0a-1b.jsonl");
            for d in [&p, &other, &chat.parent().unwrap().to_path_buf()] {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::write(p.join("a.md"), "one\ntwo\n").unwrap();
            std::fs::write(other.join("o.md"), "o").unwrap();
            let path = |f: &Path| f.display().to_string();
            let (a, root) = (path(&p.join("a.md")), path(&p));
            add(&chat, call("1", "Read", json!({ "file_path": a })));
            add(&chat, result("1", json!({})));
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let (l, r) = (link.clone(), root.clone());
            let following = tokio::spawn(async move { follow(&l, "0a-1b", &r, &tx).await });
            let text = |s: &str| Some(Arc::new(Text::Whole(s.into())));

            // What was there: the tree first, then its last step with the text.
            let files = next(&mut rx, "tree", |e| if let Event::Tree(t) = e { Some((t.root.clone(), t.files.clone())) } else { None }).await;
            assert_eq!(files, (root.clone(), vec!["a.md".to_string()]));
            let step = |e: &Event| if let Event::Step(s) = e { Some(s.clone()) } else { None };
            assert_eq!(next(&mut rx, "read", step).await, Shown { step: Step::Read { path: a.clone(), from: None }, root: root.clone(), text: text("one\ntwo\n") });
            next(&mut rx, "thinking", |e| (*e == Event::Now(Now::Thinking)).then_some(())).await;

            // An edit, after a very long line.
            std::fs::write(p.join("a.md"), "one\n2\n").unwrap();
            add(&chat, json!({ "type": "attachment", "data": "é".repeat(3 << 19) }));
            add(&chat, result("2", json!({ "filePath": a, "structuredPatch": [{ "oldStart": 2, "newStart": 2, "lines": ["-two", "+2"] }] })));
            let s = next(&mut rx, "edit", step).await;
            assert!(matches!(&s.step, Step::Edit { hunks, .. } if hunks.len() == 1), "{s:?}");
            assert_eq!(s.text, text("one\n2\n"));

            // What a command does to the files, seen in the folder.
            add(&chat, call("3", "Bash", json!({ "command": "make", "description": "Build it" })));
            assert!(matches!(next(&mut rx, "command", step).await.step, Step::Command { .. }));
            next(&mut rx, "working", |e| (*e == Event::Now(Now::Working)).then_some(())).await;
            tokio::time::sleep(Duration::from_millis(1100)).await;
            std::fs::write(p.join("a.md"), "one\n3\n").unwrap();
            std::fs::write(p.join("new.md"), "n").unwrap();
            let files = next(&mut rx, "new tree", |e| if let Event::Tree(t) = e { Some(t.files.clone()) } else { None }).await;
            assert_eq!(files, ["a.md", "new.md"]);
            let s = next(&mut rx, "changed", step).await;
            let hunks = vec![steps::Hunk { old_start: 2, new_start: 2, lines: vec!["-2".into(), "+3".into()] }];
            assert_eq!(s, Shown { step: Step::Changed { path: a.clone(), hunks }, root: root.clone(), text: text("one\n3\n") });
            assert_eq!(next(&mut rx, "new file", step).await.step, Step::Changed { path: path(&p.join("new.md")), hunks: vec![] });
            add(&chat, result("3", json!({})));

            // A file of another project brings its tree.
            add(&chat, call("4", "Read", json!({ "file_path": path(&other.join("o.md")) })));
            let t = next(&mut rx, "other tree", |e| if let Event::Tree(t) = e { Some(t.root.clone()) } else { None }).await;
            assert_eq!(t, path(&other));
            assert_eq!(next(&mut rx, "other read", step).await.root, path(&other));

            // Nobody looks any more: it ends, and nothing is left running.
            let tails = || std::process::Command::new("pgrep").args(["-f", &format!("^tail .*{}", path(&chat))]).output().unwrap().stdout.len();
            assert!(tails() > 0);
            drop(rx);
            assert_eq!(tokio::time::timeout(Duration::from_secs(5), following).await.unwrap().unwrap(), Ok(()));
            for _ in 0..30 {
                if tails() == 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert_eq!(tails(), 0);
            machine.stop(&link).await;
        });
    }
}
