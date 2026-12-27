//! The live view: a window of its own with a tile for each Claude Code agent
//! that works, showing the file it reads or changes in its project's tree.
//! It only looks (see fleet/live_view); closed, it follows nothing.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    AnyElement, App, Bounds, Context, Entity, FocusHandle, FontWeight, Global, Hsla, MouseButton, MouseDownEvent, ScrollStrategy, SharedString, Task,
    UniformListScrollHandle, Window, WindowHandle, div, prelude::*, px, uniform_list,
};

use super::kit::{self, Button, ButtonStyle, icon};
use super::theme::{ActiveTheme, Theme, mono_font};
use crate::fleet::Engine;
use crate::fleet::live_view::folder::Text;
use crate::fleet::live_view::rows::{self, Kind, Row, TreeRow};
use crate::fleet::live_view::steps::{Hunk, Now, Step};
use crate::fleet::live_view::tiles::{self, Screen};
use crate::fleet::live_view::{self, Agent, Event, Shown, Tree, demo};

/// How often a tile looks whether its next step is due.
const TICK: Duration = Duration::from_millis(250);
/// How long old lines stay before they fold away.
const OLD: Duration = Duration::from_millis(1800);
/// Between two tries to follow a chat.
const AGAIN: Duration = Duration::from_secs(3);
/// Files that stay lit in the tree.
const LIT: usize = 3;
/// Finished agents named at the top.
const FINISHED: usize = 3;
const HOLDS: [u64; 3] = [2, 4, 8];
const ROW: f32 = 18.;
const GAP: f32 = 8.;
/// Longer lines are cut.
const LINE: usize = 400;

struct Tile {
    agent: Agent,
    screen: Screen,
    now: Now,
    lost: bool,
    problem: Option<String>,
    trees: HashMap<String, Arc<Tree>>,
    /// Folders the user opened or closed, until the agent goes elsewhere.
    turned: HashMap<String, bool>,
    file_rows: Rc<Vec<Row>>,
    tree_rows: Rc<Vec<TreeRow>>,
    /// Lit in the tree, the newest first.
    lit: Rc<Vec<String>>,
    /// When the old lines fold away.
    fold: Option<Instant>,
    whole_command: bool,
    file_scroll: UniformListScrollHandle,
    tree_scroll: UniformListScrollHandle,
    /// Ends with the tile, and what follows the chat with it.
    _events: Task<()>,
}

fn hunks(step: &Step) -> &[Hunk] {
    match step {
        Step::Edit { hunks, .. } | Step::Write { hunks, .. } | Step::Changed { hunks, .. } => hunks,
        _ => &[],
    }
}

fn name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// `path` from the root of its tree.
fn within<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    path.strip_prefix(root.trim_end_matches('/'))?.strip_prefix('/')
}

impl Tile {
    fn root(&self) -> &str {
        self.screen.file.as_ref().map_or(&self.agent.cwd, |f| &f.root)
    }

    /// Another step is on screen.
    fn turn(&mut self, now: Instant) {
        self.whole_command = false;
        let file = self.screen.file.as_ref();
        let old = file.is_some_and(|f| hunks(&f.step).iter().any(|h| h.lines.iter().any(|l| l.starts_with('-'))));
        // Under a command the file stays as it was.
        if self.screen.command.is_none() {
            self.turned.clear();
            self.fold = old.then(|| now + OLD);
            self.lay_out_file(true);
        }
        self.lay_out_tree(true);
    }

    fn lay_out_file(&mut self, old: bool) {
        let Some(file) = &self.screen.file else { return };
        let text = match file.text.as_deref() {
            Some(Text::Whole(t)) => Some(t.as_str()),
            _ => None,
        };
        let mut rows = rows::file_rows(text, hunks(&file.step));
        // What it was about: the change, or the line it reads from.
        let at = match &file.step {
            Step::Read { from, .. } => from.map(|n| n.saturating_sub(1) as usize),
            _ => rows::first_change(&rows),
        };
        if !old {
            rows.retain(|r| r.kind != Kind::Old);
        }
        let last = rows.len().saturating_sub(1);
        self.file_rows = Rc::new(rows);
        self.file_scroll.scroll_to_item(at.unwrap_or(0).min(last), ScrollStrategy::Center);
    }

    fn lay_out_tree(&mut self, follow: bool) {
        let root = self.root().to_string();
        let mut lit: Vec<String> = Vec::new();
        let named = self.screen.command.as_ref().map(|c| match &c.step {
            Step::Command { files, .. } => files.clone(),
            _ => Vec::new(),
        });
        let current = self.screen.file.iter().filter_map(|f| f.step.path());
        let before = self.screen.trail.iter().rev().filter_map(|s| s.step.path());
        for path in named.iter().flatten().map(String::as_str).chain(current).chain(before) {
            if let Some(path) = within(&root, path)
                && !lit.iter().any(|l| l == path)
                && lit.len() < LIT
            {
                lit.push(path.to_string());
            }
        }
        let mut open: HashSet<String> = lit.iter().flat_map(|p| rows::folders_of(p)).map(String::from).collect();
        for (folder, is_open) in &self.turned {
            if *is_open {
                open.insert(folder.clone());
            } else {
                open.remove(folder);
            }
        }
        let files: &[String] = self.trees.get(&root).map_or(&[], |t| &t.files);
        // The file in use is there even when the list is older.
        let extra: Vec<String> = lit.iter().take(1).filter(|p| files.binary_search(p).is_err()).cloned().collect();
        let rows = rows::tree_rows(files, &extra, &open);
        if follow && let Some(at) = lit.first().and_then(|l| rows.iter().position(|r| r.path == *l)) {
            self.tree_scroll.scroll_to_item(at, ScrollStrategy::Center);
        }
        self.tree_rows = Rc::new(rows);
        self.lit = Rc::new(lit);
    }

    fn take(&mut self, event: Event, now: Instant) {
        match event {
            Event::Tree(tree) => {
                self.trees.insert(tree.root.clone(), tree);
                self.lay_out_tree(false);
            }
            Event::Step(shown) => {
                self.problem = None;
                if self.screen.push(shown, now) {
                    self.turn(now);
                }
            }
            Event::Now(n) => (self.now, self.problem) = (n, None),
            Event::Lost => self.lost = true,
            Event::Problem(why) => self.problem = Some(why),
        }
    }

    /// Whether something on screen changed.
    fn tick(&mut self, now: Instant) -> bool {
        if self.screen.tick(now) {
            self.turn(now);
            return true;
        }
        if self.fold.is_some_and(|at| now >= at) {
            self.fold = None;
            self.lay_out_file(false);
            return true;
        }
        false
    }

    fn doing(&self) -> &'static str {
        match self.now {
            _ if self.agent.waiting => "Waiting for you",
            Now::Waiting => "Waiting for you",
            Now::Working => "Working",
            _ => "Thinking",
        }
    }
}

pub struct LiveView {
    engine: Arc<Engine>,
    /// Every agent there is now, hidden ones too.
    agents: Vec<Agent>,
    /// In the order they came.
    tiles: Vec<Tile>,
    hidden: HashSet<String>,
    finished: Vec<String>,
    hold: Duration,
    ghost: bool,
    /// The ghost is up or down.
    up: bool,
    ticks: u32,
    focus: FocusHandle,
    _tasks: [Task<()>; 2],
}

struct Opened(WindowHandle<LiveView>);

impl Global for Opened {}

/// Opens the live view, or brings its window to the front.
pub fn open(engine: Arc<Engine>, cx: &mut App) {
    if let Some(window) = cx.try_global::<Opened>().map(|o| o.0)
        && window.update(cx, |_, window, _| window.activate_window()).is_ok()
    {
        return;
    }
    let title = "Muxin · Live view";
    let options = gpui::WindowOptions {
        window_bounds: Some(gpui::WindowBounds::Windowed(Bounds::centered(None, gpui::size(px(1440.), px(900.)), cx))),
        titlebar: Some(gpui::TitlebarOptions { title: Some(title.into()), appears_transparent: cfg!(target_os = "macos"), traffic_light_position: None }),
        window_min_size: Some(gpui::size(px(480.), px(320.))),
        app_id: Some("muxin".into()),
        window_decorations: super::frame::requested(),
        ..Default::default()
    };
    let opened = cx.open_window(options, |window, cx| {
        window.set_window_title(title);
        super::theme::apply(window, cx);
        let view = cx.new(|cx| LiveView::new(engine, window, cx));
        window.focus(&view.read(cx).focus);
        view
    });
    match opened {
        Ok(window) => cx.set_global(Opened(window)),
        Err(e) => tracing::warn!("couldn't open the live view: {e:#}"),
    }
}

impl LiveView {
    fn new(engine: Arc<Engine>, window: &mut Window, cx: &mut Context<Self>) -> LiveView {
        let mut snapshots = engine.subscribe();
        snapshots.mark_changed();
        let sessions = cx.spawn(async move |this, cx| {
            while snapshots.changed().await.is_ok() {
                let snapshot = snapshots.borrow_and_update().clone();
                let agents = if snapshot.demo {
                    demo::agents()
                } else {
                    let machine = |id: &str| snapshot.machines.iter().find(|m| m.id == id).map_or(id.to_string(), |m| m.name.clone());
                    live_view::agents(&snapshot.sessions, machine)
                };
                if this.update(cx, |this, cx| this.set_agents(agents, cx)).is_err() {
                    return;
                }
            }
        });
        let ticks = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(TICK).await;
                if this.update_in(cx, |this, window, cx| this.tick(window, cx)).is_err() {
                    return;
                }
            }
        });
        LiveView {
            engine,
            agents: Vec::new(),
            tiles: Vec::new(),
            hidden: HashSet::new(),
            finished: Vec::new(),
            hold: Duration::from_secs(4),
            ghost: true,
            up: false,
            ticks: 0,
            focus: cx.focus_handle(),
            _tasks: [sessions, ticks],
        }
    }

    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let now = Instant::now();
        let mut changed = false;
        for tile in &mut self.tiles {
            changed |= tile.tick(now);
        }
        self.ticks = self.ticks.wrapping_add(1);
        // The ghost only moves in a window someone may look at.
        if self.ghost && !self.tiles.is_empty() && self.ticks % 3 == 0 && window.is_window_active() {
            self.up = !self.up;
            changed = true;
        }
        if changed {
            cx.notify();
        }
    }

    fn set_agents(&mut self, agents: Vec<Agent>, cx: &mut Context<Self>) {
        if agents == self.agents {
            return;
        }
        for gone in self.agents.iter().filter(|a| !agents.iter().any(|b| b.id == a.id)) {
            self.finished.retain(|t| *t != gone.title);
            self.finished.insert(0, gone.title.clone());
        }
        self.finished.retain(|t| !agents.iter().any(|a| a.title == *t));
        self.finished.truncate(FINISHED);
        self.agents = agents;
        self.arrange(cx);
    }

    /// A tile for each agent on a machine that isn't hidden.
    fn arrange(&mut self, cx: &mut Context<Self>) {
        let shown: Vec<Agent> = self.agents.iter().filter(|a| !self.hidden.contains(&a.machine_id)).cloned().collect();
        let mut order: Vec<String> = self.tiles.iter().map(|t| t.agent.id.clone()).collect();
        tiles::arrange(&mut order, &shown.iter().map(|a| a.id.clone()).collect::<Vec<_>>());
        let mut before = std::mem::take(&mut self.tiles);
        for id in order {
            let Some(agent) = shown.iter().find(|a| a.id == id).cloned() else { continue };
            // The same chat goes on; a new one starts over.
            let same = before.iter().position(|t| t.agent.id == id && t.agent.conversation == agent.conversation);
            let tile = match same {
                Some(i) => Tile { agent, ..before.swap_remove(i) },
                None => self.tile(agent, cx),
            };
            self.tiles.push(tile);
        }
        cx.notify();
    }

    fn tile(&self, agent: Agent, cx: &mut Context<Self>) -> Tile {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Event>();
        let id = agent.id.clone();
        if self.engine.is_demo() {
            let number = demo::agents().iter().position(|a| a.id == id).unwrap_or(0);
            self.engine.runtime().spawn(async move {
                let mut script = demo::Script::new(number);
                loop {
                    let (events, wait) = script.next();
                    if events.into_iter().any(|e| tx.send(e).is_err()) {
                        return;
                    }
                    tokio::time::sleep(wait).await;
                }
            });
        } else {
            let (machine, chat, cwd) = (agent.machine_id.clone(), agent.conversation.clone(), agent.cwd.clone());
            self.engine.runtime().spawn(async move {
                while !tx.is_closed() {
                    // Only over the connection Muxin has: nothing is started or
                    // installed on the machine for this.
                    let why = match (crate::fleet::link::current(&machine), &chat) {
                        (None, _) => "Not connected to its machine.".to_string(),
                        (_, None) => "Its chat isn't known yet.".to_string(),
                        (Some(link), Some(chat)) => match live_view::follow(&link, chat, &cwd, &tx).await {
                            Ok(()) => return,
                            Err(why) => why,
                        },
                    };
                    let _ = tx.send(Event::Problem(why));
                    tokio::time::sleep(AGAIN).await;
                }
            });
        }
        let events = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                let alive = this.update(cx, |this, cx| {
                    let now = Instant::now();
                    if let Some(tile) = this.tiles.iter_mut().find(|t| t.agent.id == id) {
                        batch.into_iter().for_each(|e| tile.take(e, now));
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        Tile {
            agent,
            screen: Screen::holding(self.hold),
            now: Now::Thinking,
            lost: false,
            problem: None,
            trees: HashMap::new(),
            turned: HashMap::new(),
            file_rows: Default::default(),
            tree_rows: Default::default(),
            lit: Default::default(),
            fold: None,
            whole_command: false,
            file_scroll: UniformListScrollHandle::new(),
            tree_scroll: UniformListScrollHandle::new(),
            _events: events,
        }
    }

    fn with_tile(&mut self, id: &str, cx: &mut Context<Self>, f: impl FnOnce(&mut Tile)) {
        if let Some(tile) = self.tiles.iter_mut().find(|t| t.agent.id == id) {
            f(tile);
            cx.notify();
        }
    }

    fn bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        // Machines with an agent, by name; a click hides or shows them.
        let mut machines: Vec<(String, String)> = self.agents.iter().map(|a| (a.machine.clone(), a.machine_id.clone())).collect();
        machines.sort();
        machines.dedup();
        let machines = (machines.len() > 1 || !self.hidden.is_empty()).then_some(machines).unwrap_or_default().into_iter().enumerate().map(|(i, (label, id))| {
            let hidden = self.hidden.contains(&id);
            Button::new(("live-machine", i), label)
                .style(if hidden { ButtonStyle::Ghost } else { ButtonStyle::Outlined })
                .tooltip(if hidden { "Show this machine's agents" } else { "Hide this machine's agents" })
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.hidden.remove(&id) {
                        this.hidden.insert(id.clone());
                    }
                    this.arrange(cx);
                }))
        });
        let holds = HOLDS.map(|s| {
            let chosen = self.hold.as_secs() == s;
            Button::new(("live-hold", s as usize), format!("{s} s")).style(if chosen { ButtonStyle::Outlined } else { ButtonStyle::Ghost }).tooltip("How long a change stays on screen").on_click(
                cx.listener(move |this, _, _, cx| {
                    this.hold = Duration::from_secs(s);
                    this.tiles.iter_mut().for_each(|t| t.screen.hold = Duration::from_secs(s));
                    cx.notify();
                }),
            )
        });
        let ghost = Button::new("live-ghost", "Ghost")
            .icon("ghost")
            .style(if self.ghost { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
            .tooltip(if self.ghost { "Hide the ghost" } else { "Show the ghost" })
            .on_click(cx.listener(|this, _, _, cx| {
                this.ghost = !this.ghost;
                cx.notify();
            }));
        let title_bar = super::frame::ours(window);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(38.))
            .px(px(14.))
            .overflow_hidden()
            .border_b_1()
            .border_color(theme.border_variant)
            .bg(theme.surface)
            .when(title_bar, |d| {
                d.on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, _| super::title_bar_press(e, window))
                    .on_mouse_down(MouseButton::Right, |e: &MouseDownEvent, window, _| super::frame::title_bar_menu(e, window))
            })
            .child(div().flex_none().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(live_view::summary(&self.agents)))
            .child(div().flex_1().min_w(px(0.)).truncate().text_size(px(12.)).text_color(theme.text_placeholder).when(!self.finished.is_empty(), |d| {
                d.child(format!("Finished: {}", self.finished.join(", ")))
            }))
            .children(machines)
            .children(holds)
            .child(ghost)
            .children(super::frame::window_buttons(window, cx))
            .into_any_element()
    }

    fn tile_view(&self, tile: &Tile, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let view = cx.entity();
        let id = tile.agent.id.clone();
        let waiting = tile.agent.waiting || tile.now == Now::Waiting;
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(32.))
            .px(px(10.))
            .border_b_1()
            .border_color(theme.border_variant)
            .child(kit::dot(theme.state(if waiting { "needs_you" } else { "working" }), 7.))
            .child(div().min_w(px(0.)).truncate().text_size(px(13.)).font_weight(FontWeight::MEDIUM).text_color(theme.text).child(tile.agent.title.clone()))
            .child(div().flex_none().text_size(px(12.)).text_color(theme.text_placeholder).child(tile.agent.machine.clone()))
            .child(div().flex_1())
            .child(div().flex_none().text_size(px(12.)).text_color(if waiting { theme.warning } else { theme.text_muted }).child(tile.doing()));
        let trouble = match (&tile.problem, tile.lost) {
            (_, true) => Some("Claude Code writes its chats in a new way that this Muxin can't read yet.".to_string()),
            (Some(why), _) => Some(why.clone()),
            _ => None,
        }
        .map(|why| div().flex_none().px(px(10.)).py(px(4.)).text_size(px(12.)).text_color(theme.warning).child(why));
        let body = match &tile.screen.file {
            Some(file) => div()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .child(tree(tile, &theme, view.clone(), if narrow { 170. } else { 230. }))
                .child(self.file(tile, file, &theme))
                .into_any_element(),
            // Nothing specific yet: the big word.
            None => div()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .items_center()
                .justify_center()
                .gap(px(12.))
                .when(self.ghost, |d| d.child(self.ghost(&theme, 34.)))
                .child(div().text_size(px(22.)).text_color(theme.text_muted).child(tile.doing()))
                .into_any_element(),
        };
        let (command_id, trail_view) = (id.clone(), view.clone());
        let command = tile.screen.command.as_ref().and_then(|c| match &c.step {
            Step::Command { what, command, .. } => Some((what.clone(), command.clone())),
            _ => None,
        });
        let command = command.map(|(what, command)| {
            div()
                .id(SharedString::from(format!("live-command-{id}")))
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(4.))
                .px(px(10.))
                .py(px(5.))
                .border_b_1()
                .border_color(theme.border_variant)
                .bg(theme.element)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(icon("terminal", 13., theme.text_muted))
                        .child(div().min_w(px(0.)).truncate().text_size(px(12.5)).text_color(theme.text).child(what)),
                )
                .when(tile.whole_command && !command.is_empty(), |d| {
                    let lines = command.lines().take(12).map(|l| div().truncate().child(cut(l)));
                    d.child(div().flex().flex_col().font_family(mono_font()).text_size(px(11.5)).text_color(theme.text_muted).children(lines))
                })
                .when(!command.is_empty(), |d| d.cursor_pointer())
                .on_click(move |_, _, cx| view.update(cx, |v, cx| v.with_tile(&command_id, cx, |t| t.whole_command = !t.whole_command)))
        });
        let count = tile.screen.trail.len();
        let trail = tile.screen.trail.iter().enumerate().rev().map(|(i, shown)| {
            let (view, id) = (trail_view.clone(), id.clone());
            let (glyph, label) = short(&shown.step);
            div()
                .id(("live-trail", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .px(px(6.))
                .h(px(20.))
                .rounded(kit::corner(4.))
                .cursor_pointer()
                .hover(|d| d.bg(theme.ghost_hover))
                .text_size(px(11.))
                .text_color(if i + 1 == count { theme.text_muted } else { theme.text_placeholder })
                .child(icon(glyph, 11., theme.text_placeholder))
                .child(div().max_w(px(150.)).truncate().child(label))
                .on_click(move |_, _, cx| {
                    view.update(cx, |v, cx| {
                        v.with_tile(&id, cx, |t| {
                            let now = Instant::now();
                            t.screen.pick(i, now);
                            t.turn(now);
                        })
                    })
                })
        });
        div()
            .id(SharedString::from(format!("live-tile-{id}")))
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .rounded(kit::corner(8.))
            .border_1()
            .border_color(if waiting { theme.warning } else { theme.border })
            .bg(theme.surface)
            .child(head)
            .children(trouble)
            .children(command)
            .child(body)
            .child(div().flex().flex_none().items_center().h(px(26.)).px(px(6.)).overflow_hidden().border_t_1().border_color(theme.border_variant).children(trail))
            .into_any_element()
    }

    fn file(&self, tile: &Tile, file: &Shown, theme: &Theme) -> AnyElement {
        let path = file.step.path().unwrap_or("");
        let (what, color) = match &file.step {
            Step::Read { .. } => ("Reading".to_string(), theme.info),
            Step::Edit { .. } => ("Edited".to_string(), theme.success),
            Step::Write { new: true, .. } => ("New file".to_string(), theme.success),
            Step::Write { .. } => ("Written anew".to_string(), theme.success),
            Step::Move { from, .. } => (format!("Moved from {}", within(&file.root, from).unwrap_or(from)), theme.info),
            Step::Changed { .. } => ("Changed by a command".to_string(), theme.warning),
            Step::Command { .. } => (String::new(), theme.info),
        };
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(26.))
            .px(px(10.))
            .text_size(px(12.))
            .child(div().min_w(px(0.)).truncate().font_family(mono_font()).text_color(theme.text).child(within(&file.root, path).unwrap_or(path).to_string()))
            .child(div().flex_none().text_color(color).child(what));
        let instead = match file.text.as_deref() {
            Some(Text::Secret) => Some("This file may hold secrets: only its name is shown."),
            Some(Text::Large) => Some("This file is too large to show."),
            Some(Text::Binary) => Some("This file isn't text."),
            Some(Text::Gone) => Some("This file is gone."),
            Some(Text::Whole(t)) if t.is_empty() => Some("This file is empty."),
            None => Some("Its text couldn't be read."),
            _ => None,
        }
        .filter(|_| tile.file_rows.is_empty());
        let body = match instead {
            Some(why) => div().flex().size_full().items_center().justify_center().text_size(px(12.5)).text_color(theme.text_placeholder).child(why).into_any_element(),
            None => {
                let (rows, theme) = (tile.file_rows.clone(), *theme);
                uniform_list(SharedString::from(format!("live-file-{}", tile.agent.id)), rows.len(), move |range, _, _| range.map(|i| line(&rows[i], &theme)).collect())
                    .track_scroll(tile.file_scroll.clone())
                    .size_full()
                    .font_family(mono_font())
                    .text_size(px(12.))
                    .into_any_element()
            }
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .child(bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .child(body)
                    .when(self.ghost, |d| d.child(div().absolute().right(px(16.)).bottom(px(if self.up { 15. } else { 12. })).child(self.ghost(theme, 30.)))),
            )
            .into_any_element()
    }

    fn ghost(&self, theme: &Theme, size: f32) -> impl IntoElement {
        icon("ghost", size, theme.text_accent.opacity(0.75))
    }
}

/// The start of a very long line.
fn cut(line: &str) -> String {
    line.chars().take(LINE).collect()
}

/// A step's glyph and name in the last row.
fn short(step: &Step) -> (&'static str, String) {
    let glyph = match step {
        Step::Read { .. } => "eye",
        Step::Edit { .. } | Step::Changed { .. } => "pencil",
        Step::Write { .. } => "file",
        Step::Move { .. } => "arrow-right-left",
        Step::Command { what, .. } => return ("terminal", what.clone()),
    };
    (glyph, name(step.path().unwrap_or("")).to_string())
}

/// One line of a file.
fn line(row: &Row, theme: &Theme) -> AnyElement {
    let (bg, sign, color): (Option<Hsla>, &str, Hsla) = match row.kind {
        Kind::Same => (None, " ", theme.text_muted),
        Kind::Old => (Some(theme.error.opacity(0.16)), "-", theme.text_muted),
        Kind::New => (Some(theme.success.opacity(0.16)), "+", theme.text),
        Kind::Gap => (None, " ", theme.text_placeholder),
    };
    let text = if row.kind == Kind::Gap { "…".to_string() } else { cut(&row.text) };
    div()
        .flex()
        .w_full()
        .h(px(ROW))
        .whitespace_nowrap()
        .overflow_hidden()
        .when_some(bg, |d, bg| d.bg(bg))
        .child(div().flex_none().w(px(46.)).pr(px(8.)).text_right().text_color(theme.text_placeholder).child(row.number.map(|n| n.to_string()).unwrap_or_default()))
        .child(div().flex_none().w(px(14.)).text_color(color).child(sign))
        .child(div().text_color(color).child(text))
        .into_any_element()
}

fn tree(tile: &Tile, theme: &Theme, view: Entity<LiveView>, width: f32) -> AnyElement {
    let (rows, lit, theme) = (tile.tree_rows.clone(), tile.lit.clone(), *theme);
    let root = tile.root().to_string();
    let id = tile.agent.id.clone();
    let cut = tile.trees.get(&root).is_some_and(|t| t.cut);
    let list = uniform_list(SharedString::from(format!("live-tree-{id}")), rows.len(), move |range, _, _| {
        range
            .map(|i| {
                let row = &rows[i];
                let place = lit.iter().position(|l| *l == row.path);
                let (view, id, path) = (view.clone(), id.clone(), row.path.clone());
                let is_open = row.folder;
                div()
                    .id(i)
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .w_full()
                    .h(px(ROW + 2.))
                    .pl(px(8. + 12. * row.depth as f32))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    // The one in use is lit, the ones before it faintly.
                    .when_some(place, |d, n| d.bg(theme.accent.opacity(if n == 0 { 0.28 } else { 0.10 })))
                    .text_color(if place == Some(0) { theme.text } else { theme.text_muted })
                    .child(match is_open {
                        Some(true) => icon("chevron-down", 11., theme.text_placeholder),
                        Some(false) => icon("chevron-right", 11., theme.text_placeholder),
                        None => icon("file", 11., theme.text_placeholder),
                    })
                    .child(row.name.clone())
                    .when_some(is_open, |d, open| {
                        d.cursor_pointer().on_click(move |_, _, cx| {
                            view.update(cx, |v, cx| {
                                v.with_tile(&id, cx, |t| {
                                    t.turned.insert(path.clone(), !open);
                                    t.lay_out_tree(false);
                                })
                            })
                        })
                    })
            })
            .collect()
    })
    .track_scroll(tile.tree_scroll.clone())
    .flex_1()
    .min_h(px(0.));
    div()
        .flex()
        .flex_col()
        .flex_none()
        .w(px(width))
        .border_r_1()
        .border_color(theme.border_variant)
        .text_size(px(12.))
        .child(div().flex_none().h(px(26.)).px(px(10.)).pt(px(5.)).truncate().font_weight(FontWeight::MEDIUM).text_color(theme.text_muted).child(name(&root).to_string()))
        .child(list)
        .when(cut, |d| d.child(div().flex_none().px(px(10.)).py(px(3.)).text_size(px(11.)).text_color(theme.text_placeholder).child("There are more files.")))
        .into_any_element()
}

impl Render for LiveView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let mac_bar = if cfg!(target_os = "macos") && !window.is_fullscreen() { 28. } else { 0. };
        let size = window.viewport_size();
        let narrow = f32::from(size.width) < 900.;
        let places = tiles::places(self.tiles.len(), narrow);
        let shown = tiles::rows_shown(self.tiles.len(), narrow) as f32;
        let room = f32::from(size.height) - mac_bar - 38. - GAP;
        let height = (room / shown - GAP).max(240.);
        let mut rows: Vec<gpui::Div> = Vec::new();
        for (tile, place) in self.tiles.iter().zip(&places) {
            if place.row == rows.len() {
                rows.push(div().flex().flex_none().gap(px(GAP)).w_full().h(px(height)));
            }
            let cell = div().flex_1().min_w(px(0.)).h_full().child(self.tile_view(tile, narrow || !place.wide, cx));
            if let Some(row) = rows.pop() {
                rows.push(row.child(cell));
            }
        }
        let body = if self.tiles.is_empty() {
            let text = if self.agents.is_empty() { "When Claude works in a Muxin session, it shows here." } else { "The machines with working agents are hidden." };
            div().flex().flex_1().items_center().justify_center().child(kit::empty_state(&theme, "eye", text)).into_any_element()
        } else {
            div().id("live-tiles").flex().flex_col().flex_1().min_h(px(0.)).gap(px(GAP)).p(px(GAP)).overflow_y_scroll().children(rows).into_any_element()
        };
        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .track_focus(&self.focus)
            .bg(theme.canvas)
            .text_color(theme.text)
            .when(super::frame::bordered(window), |d| d.border_1().border_color(theme.border))
            .when(mac_bar > 0., |d| {
                d.child(div().id("live-title").flex_none().h(px(mac_bar)).on_mouse_down(MouseButton::Left, |e: &MouseDownEvent, window, _| super::title_bar_press(e, window)))
            })
            .child(self.bar(window, cx))
            .child(body)
            .children(super::frame::resize_edges(window))
    }
}
