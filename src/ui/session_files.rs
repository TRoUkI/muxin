//! Files given to a session (an image pasted, files dropped on its terminal):
//! copied one at a time, each path typed at the prompt once it's there, with a
//! small line over the terminal while that goes on (see fleet::session_files).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use super::kit::{self, icon, spinner};
use super::root::Root;
use super::theme::Theme;
use crate::fleet::model::Snapshot;
use crate::fleet::session_files::{Given, SessionFile, typed};

/// A copy shows once it has taken this long: most are done before.
const SHOW_AFTER: Duration = Duration::from_millis(300);
/// How much of a file's name the line shows.
const NAME_SHOWN: usize = 32;

/// What one session is being given.
#[derive(Default)]
pub struct Giving {
    waiting: VecDeque<SessionFile>,
    current: Option<Current>,
    failed: Option<SharedString>,
    /// When it last went from nothing to copy to something.
    since: Option<Instant>,
}

impl Giving {
    pub(super) fn copying(&self) -> bool {
        self.current.is_some()
    }
}

struct Current {
    op: u64,
    name: String,
}

impl Root {
    pub(super) fn give_files(&mut self, sid: &str, files: Vec<SessionFile>, cx: &mut Context<Self>) {
        if files.is_empty() {
            return;
        }
        let giving = self.giving.entry(sid.to_string()).or_default();
        giving.failed = None;
        giving.waiting.extend(files);
        if !giving.copying() {
            giving.since = Some(Instant::now());
            self.give_next(sid, cx);
        }
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SHOW_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        });
        self.track(timer);
        cx.notify();
    }

    /// Goes on with the next file, until one has to be copied or none is left.
    fn give_next(&mut self, sid: &str, cx: &mut Context<Self>) {
        loop {
            let Some(giving) = self.giving.get_mut(sid) else { return };
            let Some(file) = giving.waiting.pop_front() else {
                if giving.failed.is_none() {
                    self.giving.remove(sid);
                }
                return;
            };
            let name = file.name();
            let Some(session) = self.snapshot.sessions.iter().find(|s| s.id == sid).cloned() else {
                self.giving.remove(sid);
                return;
            };
            match self.engine.give_session(&session, file) {
                Ok(Given::Here(path)) => self.type_path(sid, &path, cx),
                Err(e) => self.giving_failed(sid, e),
                Ok(Given::Copying { op, job }) => {
                    if let Some(giving) = self.giving.get_mut(sid) {
                        giving.current = Some(Current { op, name });
                    }
                    let sid = sid.to_string();
                    let task = cx.spawn(async move |this, cx| {
                        let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
                        let _ = this.update(cx, |this, cx| {
                            // Cancelled meanwhile: it isn't wanted any more.
                            let Some(giving) = this.giving.get_mut(&sid).filter(|g| g.current.as_ref().is_some_and(|c| c.op == op)) else { return };
                            giving.current = None;
                            match result {
                                Ok(path) => this.type_path(&sid, &path, cx),
                                Err(e) => this.giving_failed(&sid, e),
                            }
                            this.give_next(&sid, cx);
                            cx.notify();
                        });
                    });
                    self.track(task);
                    return;
                }
            }
        }
    }

    fn type_path(&mut self, sid: &str, path: &str, cx: &mut Context<Self>) {
        let Some(text) = typed(path) else {
            return self.giving_failed(sid, "That file's name has characters that can't be typed.".into());
        };
        let went = self.terminals.get(sid).cloned().is_some_and(|t| t.update(cx, |t, cx| t.type_text(&format!("{text} "), cx)));
        if !went {
            self.giving_failed(sid, format!("The terminal isn't connected. The file is at {path}"));
        }
    }

    fn giving_failed(&mut self, sid: &str, why: String) {
        if let Some(giving) = self.giving.get_mut(sid) {
            giving.failed = Some(why.into());
        }
    }

    /// Stops what's being copied, and forgets what waits and what failed.
    fn stop_giving(&mut self, sid: &str) {
        if let Some(op) = self.giving.remove(sid).and_then(|g| g.current).map(|c| c.op) {
            self.engine.cancel_op(op);
        }
    }

    /// Sessions that ended take no more files.
    pub(super) fn stop_giving_ended(&mut self, now: &Snapshot) {
        let ended: Vec<String> = self.giving.keys().filter(|id| !now.sessions.iter().any(|s| &s.id == *id)).cloned().collect();
        for sid in ended {
            self.stop_giving(&sid);
        }
    }

    /// The line over a session's terminal: what's being copied and how many
    /// wait, or what went wrong. It lies over the terminal rather than beside
    /// it, so the terminal keeps its size.
    pub(super) fn giving_line(&self, sid: &str, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let giving = self.giving.get(sid)?;
        let line = div().flex().items_center().gap(px(7.)).min_w(px(0.));
        let line = match (&giving.current, &giving.failed) {
            (Some(c), _) => {
                if giving.since.is_some_and(|t| t.elapsed() < SHOW_AFTER) {
                    return None;
                }
                let waiting = giving.waiting.len();
                line.text_color(theme.text_muted)
                    .child(spinner(SharedString::from(format!("giving-{sid}")), 11., theme.text_muted))
                    .child(format!("Copying {}", shortened(&c.name)))
                    .when(waiting > 0, |d| d.child(div().text_color(theme.text_placeholder).child(format!("+{waiting}"))))
            }
            (None, Some(why)) => line.text_color(theme.error).child(div().min_w(px(0.)).child(why.clone())),
            (None, None) => return None,
        };
        let id = sid.to_string();
        let tip = if giving.current.is_some() { "Cancel" } else { "Dismiss" };
        let close = div()
            .id(SharedString::from(format!("giving-stop-{sid}")))
            .flex_none()
            .p(px(3.))
            .rounded(kit::corner(4.))
            .cursor_pointer()
            .hover(|st| st.bg(theme.ghost_hover))
            .tooltip(move |window, cx| kit::Tooltip::view(tip.into(), window, cx))
            .child(icon("x", 10., theme.text_placeholder))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.stop_giving(&id);
                cx.notify();
            }));
        Some(
            div()
                .absolute()
                .bottom(px(8.))
                .right(px(12.))
                .max_w(px(460.))
                // Clicks on it aren't the terminal's.
                .occlude()
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(9.))
                .pr(px(5.))
                .py(px(3.))
                .rounded(kit::corner(6.))
                .bg(theme.elevated)
                .border_1()
                .border_color(theme.border_variant)
                .text_size(px(11.5))
                .child(line)
                .child(close)
                .into_any_element(),
        )
    }
}

/// A name cut in the middle, where it says least.
fn shortened(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= NAME_SHOWN {
        return name.to_string();
    }
    let half = (NAME_SHOWN - 1) / 2;
    format!("{}…{}", chars[..half].iter().collect::<String>(), chars[chars.len() - half..].iter().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_names_keep_both_ends() {
        assert_eq!(shortened("shot.png"), "shot.png");
        let s = shortened("Screenshot 2026-12-23 at 10.15.42 in the morning.png");
        assert!(s.chars().count() <= NAME_SHOWN && s.starts_with("Screenshot") && s.ends_with(".png"), "{s}");
    }
}
