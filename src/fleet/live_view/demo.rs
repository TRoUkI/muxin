//! Made-up agents for the demo (`--demo`): they "work" on the live view's own
//! source, in memory. Nothing is read or changed.

use std::sync::Arc;
use std::time::Duration;

use super::folder::{Text, difference};
use super::steps::{Now, Step};
use super::{Agent, Event, Shown, Tree};

const ROOT: &str = "/home/ci/muxin";
const TEXTS: [(&str, &str); 4] = [
    ("src/fleet/live_view/steps.rs", include_str!("steps.rs")),
    ("src/fleet/live_view/tiles.rs", include_str!("tiles.rs")),
    ("src/fleet/live_view/folder.rs", include_str!("folder.rs")),
    ("src/fleet/live_view/rows.rs", include_str!("rows.rs")),
];
const OTHERS: [&str; 12] = [
    ".gitignore", "Cargo.lock", "Cargo.toml", "README.md", "agent/Cargo.toml", "agent/src/link.rs", "agent/src/logs.rs", "assets/icons/ghost.svg",
    "src/fleet/live_view/demo.rs", "src/fleet/live_view/mod.rs", "src/main.rs", "src/ui/live_view.rs",
];
/// Seconds between steps, as measured with real agents: mostly around ten,
/// now and then several at once.
const PACE: [u64; 8] = [3, 7, 1, 11, 6, 0, 9, 13];

pub fn agents() -> Vec<Agent> {
    [("forge", "The Forge", "Checkout fix"), ("beacon", "Beacon", "Add rate limits"), ("forge", "The Forge", "Tidy the tests"), ("pebble", "Pebble", "Docs refresh"), ("orbit", "Orbit", "Faster start")]
        .into_iter()
        .enumerate()
        .map(|(i, (id, machine, title))| Agent {
            id: format!("{id}/demo-{i}"),
            machine_id: id.into(),
            machine: machine.into(),
            title: title.into(),
            cwd: ROOT.into(),
            conversation: None,
            waiting: false,
        })
        .collect()
}

pub struct Script {
    texts: Vec<(String, String)>,
    /// A file it made, and takes away again.
    extra: Option<String>,
    agent: usize,
    at: usize,
}

impl Script {
    pub fn new(agent: usize) -> Script {
        Script { texts: TEXTS.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect(), extra: None, agent, at: 0 }
    }

    fn tree(&self) -> Event {
        let mut files: Vec<String> = self.texts.iter().map(|(p, _)| p.clone()).chain(OTHERS.map(String::from)).chain(self.extra.clone()).collect();
        files.sort();
        Event::Tree(Arc::new(Tree { root: ROOT.into(), files, cut: false }))
    }

    /// What happens next, and how long until the step after it.
    pub fn next(&mut self) -> (Vec<Event>, Duration) {
        let n = self.at;
        self.at += 1;
        let file = (self.agent + n / 6) % self.texts.len();
        let path = format!("{ROOT}/{}", self.texts[file].0);
        let mut events = if n == 0 { vec![self.tree()] } else { Vec::new() };
        let shown = |step, text: Option<&str>| Event::Step(Shown { step, root: ROOT.into(), text: text.map(|t| Arc::new(Text::Whole(t.into()))) });
        let command = |what: &str, command: &str, files: Vec<String>| shown(Step::Command { what: what.into(), command: command.into(), files }, None);
        let mut now = Now::Working;
        match (n + self.agent) % 6 {
            0 => events.push(shown(Step::Read { path, from: None }, Some(&self.texts[file].1))),
            1 => events.push(command("Look for where it's used", "grep -rn 'Screen' src | head -20", vec![format!("{ROOT}/src/ui/live_view.rs")])),
            k @ (2 | 4) => {
                let old = self.texts[file].1.clone();
                let mut lines: Vec<String> = old.lines().map(String::from).collect();
                let at = (n * 37 + 11 * self.agent) % lines.len();
                match lines[at].strip_suffix(" // looked at") {
                    Some(line) => lines[at] = line.to_string(),
                    None => {
                        lines[at] += " // looked at";
                        lines.insert(at + 1, "// And a line of its own.".into());
                    }
                }
                let new = lines.join("\n") + "\n";
                let hunks = difference(&old, &new);
                let step = if k == 2 { Step::Edit { path, hunks } } else { Step::Changed { path, hunks } };
                events.push(shown(step, Some(&new)));
                self.texts[file].1 = new;
            }
            3 => events.push(command("Run the tests", "cargo test --workspace", Vec::new())),
            _ => {
                let name = "src/fleet/live_view/notes.md";
                if self.extra.take().is_some() {
                    events.push(self.tree());
                    now = Now::Thinking;
                } else {
                    self.extra = Some(name.into());
                    events.push(self.tree());
                    let text = "# Notes\n\nA new file, made by a made-up agent.\n";
                    events.push(shown(Step::Write { path: format!("{ROOT}/{name}"), new: true, hunks: difference("", text) }, Some(text)));
                }
            }
        }
        events.push(Event::Now(now));
        (events, Duration::from_millis(400 + PACE[(n + 3 * self.agent) % PACE.len()] * 1000))
    }
}

#[cfg(test)]
mod tests {
    use super::super::rows::{Kind, file_rows};
    use super::*;

    #[test]
    fn its_steps_fit_their_texts() {
        for agent in 0..agents().len() {
            let mut s = Script::new(agent);
            for n in 0..200 {
                for e in s.next().0 {
                    let Event::Step(Shown { step: Step::Edit { hunks, .. } | Step::Changed { hunks, .. }, text: Some(text), .. }) = e else { continue };
                    let Text::Whole(text) = &*text else { panic!() };
                    // The whole file is there, not only the places that changed.
                    let rows = file_rows(Some(text), &hunks);
                    assert_eq!(rows.iter().filter(|r| r.kind != Kind::Old).count(), text.lines().count(), "{agent} {n}");
                }
            }
        }
    }
}
