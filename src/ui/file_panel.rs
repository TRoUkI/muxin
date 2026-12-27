//! The files panel: a file beside a session's terminal, Markdown drawn as
//! such. It opens the name clicked in the terminal or dragged to the side,
//! and while it's open it goes to each Markdown file the session's Claude
//! Code chat writes (unless pinned). It only reads (see fleet::chat_files).

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{AnyElement, App, ClipboardItem, Context, Entity, EntityId, EventEmitter, FontWeight, ListAlignment, ListState, Render, Task, Window, div, list, prelude::*, px};

use super::format;
use super::kit::{self, Button, ButtonStyle, corner, icon, spinner};
use super::markdown::{self, Block, OnLink};
use super::root::Root;
use super::terminal::{Files, LocalUrl, tidy, web_address};
use super::theme::{ActiveTheme, Theme, mono_font};
use crate::fleet::Engine;
use crate::fleet::chat_files::{self, ChatFile, FileText};
use crate::fleet::sessions::SessionInfo;

/// How often an open panel looks for what its chat wrote, while the session
/// does something, and (every so many looks) for changes others made to its file.
const EVERY: Duration = Duration::from_millis(2500);
const REREAD: u32 = 4;
/// An open panel that wasn't drawn for this long isn't on screen: it doesn't look.
const UNSEEN: Duration = Duration::from_secs(4);
/// Files the list shows.
const LISTED: usize = 40;
/// Files whose names are looked for in the terminal's text: the latest.
const NAMED: usize = 300;

/// A file's name dragged out of a terminal.
#[derive(Clone)]
pub struct DraggedFile {
    pub path: String,
    /// The terminal it's from.
    pub from: EntityId,
}

impl Render for DraggedFile {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(10.))
            .py(px(5.))
            .rounded(corner(6.))
            .bg(theme.elevated)
            .border_1()
            .border_color(theme.border)
            .text_size(px(12.5))
            .text_color(theme.text)
            .child(icon("file", 13., theme.text_muted))
            .child(name_of(&self.path).to_string())
    }
}

fn name_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

struct Doc {
    path: String,
    file: FileText,
    blocks: Rc<Vec<Block>>,
    /// Why it couldn't be read (again): what's shown is from before.
    error: Option<String>,
}

pub struct FilePanel {
    engine: Arc<Engine>,
    machine: String,
    cwd: String,
    /// The Claude Code chat it follows.
    chat: Option<String>,
    working: bool,
    /// The session printed something since the last look, and when it last did.
    stirred: bool,
    output: Option<chrono::DateTime<chrono::Utc>>,
    files: Vec<ChatFile>,
    /// What its terminal can name.
    names: Arc<Mutex<Arc<Files>>>,
    /// The last write it knows of (None: it hasn't looked yet).
    last: Option<String>,
    pub open: bool,
    pinned: bool,
    /// A file was written that it isn't showing: closed (a dot on the button), or pinned.
    newer: Option<String>,
    doc: Option<Doc>,
    /// The file being opened.
    opening: Option<String>,
    choosing: bool,
    looking: bool,
    reading: bool,
    drawn: Instant,
    scroll: ListState,
    _watch: Task<()>,
}

/// A link in a file to a server on its machine was clicked.
impl EventEmitter<LocalUrl> for FilePanel {}

impl FilePanel {
    pub fn new(engine: Arc<Engine>, info: &SessionInfo, cx: &mut Context<Self>) -> Self {
        let watch = cx.spawn(async move |this, cx| {
            let mut looks = 0u32;
            loop {
                cx.background_executor().timer(EVERY).await;
                let alive = this.update(cx, |this: &mut Self, cx| {
                    if this.open && this.drawn.elapsed() < UNSEEN {
                        if this.working || std::mem::take(&mut this.stirred) {
                            this.look(cx);
                        }
                        looks = looks.wrapping_add(1);
                        // Not one that couldn't be read: asking again can be
                        // what cuts the machine's link (a file too big for it).
                        if looks % REREAD == 0 && this.doc.as_ref().is_some_and(|d| d.error.is_none()) {
                            this.read_again(cx);
                        }
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        });
        let mut panel = FilePanel {
            engine,
            machine: info.machine_id.clone(),
            cwd: info.cwd.clone(),
            chat: None,
            working: false,
            stirred: false,
            output: None,
            files: Vec::new(),
            names: Arc::new(Mutex::new(Arc::new(Files { cwd: info.cwd.clone(), known: Vec::new() }))),
            last: None,
            open: false,
            pinned: false,
            newer: None,
            doc: None,
            opening: None,
            choosing: false,
            looking: false,
            reading: false,
            drawn: Instant::now(),
            scroll: ListState::new(0, ListAlignment::Top, px(600.)),
            _watch: watch,
        };
        panel.follow(info, cx);
        panel
    }

    /// The session as it is now: looks when its chat changed (another one,
    /// after /clear) or has finished a turn.
    pub fn follow(&mut self, info: &SessionInfo, cx: &mut Context<Self>) {
        let chat = info.conversation_id.clone().filter(|_| info.agent == "claude");
        let working = info.state == "working";
        let stopped = self.working && !working;
        self.working = working;
        self.stirred |= info.last_output_at != self.output;
        self.output = info.last_output_at;
        // (An agent that doesn't say its chat for a moment is still in it.)
        if chat.is_some() && chat != self.chat {
            self.chat = chat;
            self.files.clear();
            self.last = None;
            self.newer = None;
            self.name_files();
            self.look(cx);
        } else if stopped {
            self.look(cx);
        }
    }

    /// Finds the files its terminal's text names.
    pub fn names(&self) -> Arc<dyn Fn() -> Arc<Files> + Send + Sync> {
        let names = self.names.clone();
        Arc::new(move || names.lock().unwrap().clone())
    }

    fn name_files(&self) {
        let known = self.files.iter().take(NAMED).map(|f| f.path.clone()).collect();
        *self.names.lock().unwrap() = Arc::new(Files { cwd: self.cwd.clone(), known });
    }

    /// Asks the machine for what the chat did since the last look.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.chat.clone().filter(|_| !self.looking) else { return };
        self.looking = true;
        let (engine, machine, cwd) = (self.engine.clone(), self.machine.clone(), self.cwd.clone());
        let used = self.files.first().map(|f| f.used.clone());
        let asked = chat.clone();
        let job = self.engine.runtime().spawn(async move { engine.chat_files(&machine, &cwd, &chat, used.as_deref()).await });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.looking = false;
                if this.chat.as_ref() != Some(&asked) {
                    // Another chat by now.
                    this.look(cx);
                } else if let Ok(Ok(calls)) = result {
                    this.found(calls, cx);
                }
                // (No record yet, or the machine is away: the next look may find it.)
            });
        })
        .detach();
    }

    fn found(&mut self, calls: Vec<ChatFile>, cx: &mut Context<Self>) {
        let before = self.files.clone();
        chat_files::add(&mut self.files, calls);
        if self.files != before {
            self.name_files();
            cx.notify();
        }
        let newest = chat_files::newest(&self.files).map(|f| (f.path.clone(), f.written.clone().unwrap_or_default()));
        let first = self.last.is_none();
        let news = newest.as_ref().is_some_and(|(_, at)| self.last.as_ref().is_none_or(|last| at > last));
        self.last = Some(newest.as_ref().map(|(_, at)| at.clone()).or(self.last.take()).unwrap_or_default());
        let Some((path, _)) = newest.filter(|_| news) else { return };
        let shown = self.opening.as_ref().or(self.doc.as_ref().map(|d| &d.path));
        if self.open && shown == Some(&path) {
            self.read_again(cx);
        } else if self.open && !self.pinned && (!first || shown.is_none()) {
            self.show(path, cx);
        } else if !first {
            // What was there when it first looked isn't news.
            self.newer = Some(path);
            cx.notify();
        }
    }

    /// Opens or closes it. Opened, it's at the newest file (or the pinned one).
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.open = !self.open;
        self.choosing = false;
        self.drawn = Instant::now();
        if self.open {
            let newest = chat_files::newest(&self.files).map(|f| f.path.clone());
            match newest.filter(|_| self.doc.is_none() || self.newer.is_some() && !self.pinned) {
                Some(path) => self.show(path, cx),
                None => self.read_again(cx),
            }
            self.look(cx);
        }
        cx.notify();
    }

    /// Opens a file in it.
    pub fn show(&mut self, path: String, cx: &mut Context<Self>) {
        self.open = true;
        self.choosing = false;
        self.drawn = Instant::now();
        if self.newer.as_ref() == Some(&path) {
            self.newer = None;
        }
        self.opening = Some(path.clone());
        self.read(path, cx);
        cx.notify();
    }

    fn read_again(&mut self, cx: &mut Context<Self>) {
        if self.opening.is_none() && !self.reading && let Some(doc) = &self.doc {
            self.read(doc.path.clone(), cx);
        }
    }

    fn read(&mut self, path: String, cx: &mut Context<Self>) {
        self.reading = true;
        let (engine, machine, p) = (self.engine.clone(), self.machine.clone(), path.clone());
        let job = self.engine.runtime().spawn(async move { engine.read_text(&machine, &p).await });
        cx.spawn(async move |this, cx| {
            let result = job.await.unwrap_or_else(|e| Err(e.to_string()));
            let _ = this.update(cx, |this, cx| {
                this.reading = false;
                this.arrived(path, result, cx);
            });
        })
        .detach();
    }

    fn arrived(&mut self, path: String, result: Result<FileText, String>, cx: &mut Context<Self>) {
        // Another file was asked for since.
        if self.opening.as_ref().or(self.doc.as_ref().map(|d| &d.path)) != Some(&path) {
            return;
        }
        self.opening = None;
        let same = self.doc.as_mut().filter(|d| d.path == path);
        match (result, same) {
            (Err(e), Some(doc)) => {
                if doc.error.as_ref() == Some(&e) {
                    return;
                }
                doc.error = Some(e);
            }
            (Ok(file), Some(doc)) if doc.file == file && doc.error.is_none() => return,
            (result, same) => {
                let at = same.is_some().then(|| self.scroll.logical_scroll_top());
                let (file, error) = match result {
                    Ok(file) => (file, None),
                    Err(e) => (FileText::default(), Some(e)),
                };
                let blocks = match &error {
                    Some(_) => Vec::new(),
                    None if chat_files::is_markdown(&path) => markdown::parse(&file.text),
                    None => markdown::plain(&file.text),
                };
                self.scroll.reset(blocks.len());
                if let Some(at) = at {
                    self.scroll.scroll_to(at);
                }
                self.doc = Some(Doc { path, file, blocks: Rc::new(blocks), error });
            }
        }
        cx.notify();
    }

    /// A link in the file: the web in the browser, another file here.
    fn follow_link(&mut self, link: &str, cx: &mut Context<Self>) {
        if let Some(url) = web_address(link) {
            match LocalUrl::parse(&url) {
                Some(local) => cx.emit(local),
                None => cx.open_url(&url),
            }
        } else if let Some(path) = self.doc.as_ref().and_then(|d| linked(&d.path, link)) {
            self.show(path, cx);
        }
    }

    fn render_header(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let path = self.opening.clone().or(self.doc.as_ref().map(|d| d.path.clone()));
        let text = self.doc.as_ref().filter(|d| d.error.is_none()).map(|d| d.file.text.clone());
        let title = path.as_deref().map_or("Files", name_of).to_string();
        let folder = path.as_deref().and_then(|p| p.rsplit_once('/')).map(|(f, _)| format::short_folder(f)).unwrap_or_default();
        let choices = self.files.iter().any(|f| f.is_markdown() && f.written.is_some());
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .pl(px(14.))
            .pr(px(8.))
            .py(px(6.))
            .min_h(px(44.))
            .border_b_1()
            .border_color(theme.border_variant)
            .child(
                div()
                    .id("file-title")
                    .flex_1()
                    .min_w(px(0.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(corner(6.))
                    .when(choices, |d| d.cursor_pointer().hover(|st| st.bg(theme.ghost_hover)).on_click(cx.listener(|this, _, _, cx| {
                        this.choosing = !this.choosing;
                        cx.notify();
                    })))
                    .when_some(path, |d, path| d.tooltip(move |window, cx| kit::Tooltip::view(path.clone().into(), window, cx)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().min_w(px(0.)).truncate().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).text_color(theme.text).child(title))
                            .when(choices, |d| d.child(icon("chevron-down", 12., theme.text_placeholder))),
                    )
                    .when(!folder.is_empty(), |d| d.child(div().truncate().font_family(mono_font()).text_size(px(11.)).text_color(theme.text_placeholder).child(folder))),
            )
            .child(
                Button::icon_only("file-pin", "pin")
                    .style(if self.pinned { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
                    .tooltip(if self.pinned { "Pinned: click to go to each new file again" } else { "Stay on this file" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.pinned = !this.pinned;
                        cx.notify();
                    })),
            )
            .when_some(text, |d, text| {
                d.child(Button::icon_only("file-copy", "copy").tooltip("Copy the whole file's text").on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone()))))
            })
            .child(Button::icon_only("file-close", "x").tooltip("Close").on_click(cx.listener(|this, _, _, cx| this.toggle(cx))))
            .into_any_element()
    }

    /// The Markdown files the chat wrote, to pick one.
    fn render_choices(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let shown = self.doc.as_ref().map(|d| d.path.clone());
        let mut files: Vec<&ChatFile> = self.files.iter().filter(|f| f.is_markdown() && f.written.is_some()).collect();
        files.sort_by(|a, b| b.written.cmp(&a.written));
        div()
            .id("file-choices")
            .absolute()
            .top(px(2.))
            .left(px(12.))
            .right(px(12.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .occlude()
            .p(px(4.))
            .bg(theme.elevated)
            .border_1()
            .border_color(theme.border)
            .rounded(corner(8.))
            .when(!kit::square(), |d| d.shadow_lg())
            .children(files.into_iter().take(LISTED).enumerate().map(|(i, f)| {
                let path = f.path.clone();
                let at = f.written.as_deref().and_then(|t| t.parse().ok());
                div()
                    .id(("file-choice", i))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(corner(5.))
                    .cursor_pointer()
                    .when(shown.as_ref() == Some(&path), |d| d.bg(theme.element_selected))
                    .hover(|st| st.bg(theme.ghost_hover))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(div().truncate().text_size(px(12.5)).text_color(theme.text).child(name_of(&path).to_string()))
                            .child(div().truncate().font_family(mono_font()).text_size(px(10.5)).text_color(theme.text_placeholder).child(format::short_folder(path.rsplit_once('/').map_or("", |p| p.0)))),
                    )
                    .child(div().flex_none().text_size(px(11.)).text_color(theme.text_placeholder).child(format::ago(at)))
                    .on_click(cx.listener(move |this, _, _, cx| this.show(path.clone(), cx)))
            }))
            .into_any_element()
    }
}

/// The file a link in `from` goes to.
fn linked(from: &str, link: &str) -> Option<String> {
    let link = link.split(['#', '?']).next().unwrap_or_default();
    if link.is_empty() || link.contains(':') {
        return None;
    }
    let mut bytes = Vec::new();
    let mut rest = link.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = |b: Option<&u8>| b.and_then(|b| (*b as char).to_digit(16));
        match (first, hex(tail.first()), hex(tail.get(1))) {
            (b'%', Some(a), Some(b)) => {
                bytes.push((a * 16 + b) as u8);
                rest = &tail[2..];
            }
            _ => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    let link = String::from_utf8(bytes).ok()?;
    let full = if link.starts_with('/') || link.starts_with("~/") { link } else { format!("{}/{link}", from.rsplit_once('/')?.0) };
    Some(tidy(&full))
}

impl Render for FilePanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.drawn = Instant::now();
        let theme = cx.theme();
        let banner = |id: &'static str, icon_name: &'static str, text: String| {
            div()
                .id(id)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(7.))
                .px(px(20.))
                .py(px(6.))
                .bg(theme.element)
                .text_size(px(12.))
                .text_color(theme.text_muted)
                .child(icon(icon_name, 12., theme.text_placeholder))
                .child(div().flex_1().min_w(px(0.)).child(text))
        };
        let loaded = self.doc.as_ref().filter(|d| self.opening.as_ref().is_none_or(|o| *o == d.path));
        let body = match loaded {
            Some(doc) if !doc.blocks.is_empty() => {
                let blocks = doc.blocks.clone();
                let me = cx.weak_entity();
                let on_link: OnLink = Rc::new(move |link, _, cx| {
                    let _ = me.update(cx, |this, cx| this.follow_link(link, cx));
                });
                list(self.scroll.clone(), move |ix, window, cx| match blocks.get(ix) {
                    Some(b) => markdown::block(ix, b, &on_link, window, cx),
                    None => div().into_any_element(),
                })
                .size_full()
                .py(px(16.))
                .into_any_element()
            }
            Some(doc) => kit::empty_state(&theme, "file", if doc.error.is_some() { "" } else { "This file is empty." }).into_any_element(),
            None if self.opening.is_some() => div().size_full().flex().items_center().justify_center().child(spinner("file-loading", 14., theme.accent)).into_any_element(),
            None => kit::empty_state(&theme, "file", "Click a file's name in the terminal, or drag it here.").into_any_element(),
        };
        let newer = self.newer.clone().map(|path| {
            banner("file-newer", "file", format!("{} is newer.", name_of(&path)))
                .child(Button::new("file-newer-open", "Open").on_click(cx.listener(move |this, _, _, cx| this.show(path.clone(), cx))))
        });
        let error = loaded.and_then(|d| d.error.clone()).map(|e| {
            banner("file-error", "circle-alert", e).child(Button::new("file-error-again", "Try again").on_click(cx.listener(|this, _, _, cx| this.read_again(cx))))
        });
        let cut = loaded.filter(|d| d.file.cut).map(|_| banner("file-cut", "info", "This file is long: only its end is shown.".into()));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .child(self.render_header(&theme, cx))
            .children(newer)
            .children(error)
            .children(cut)
            .child(div().relative().flex_1().min_h(px(0.)).child(body).when(self.choosing, |d| d.child(self.render_choices(&theme, cx))))
    }
}

impl Root {
    /// The session's panel, made with its terminal. None: its files can't be
    /// read (a box's are in its container, Windows names them its own way).
    pub(super) fn file_panel(&mut self, session_id: &str, cx: &mut Context<Self>) -> Option<Entity<FilePanel>> {
        if let Some(panel) = self.file_panels.get(session_id) {
            return Some(panel.clone());
        }
        let info = self.snapshot.sessions.iter().find(|s| s.id == session_id).filter(|s| s.persistent && s.box_id.is_none()).cloned()?;
        if self.snapshot.machines.iter().any(|m| m.id == info.machine_id && m.platform.starts_with("windows")) {
            return None;
        }
        let engine = self.engine.clone();
        let panel = cx.new(|cx| FilePanel::new(engine, &info, cx));
        cx.observe(&panel, |_, _, cx| cx.notify()).detach();
        let sid = info.id.clone();
        cx.subscribe(&panel, move |this, _, url: &LocalUrl, cx| this.open_local(&sid, url.clone(), cx)).detach();
        self.file_panels.insert(info.id, panel.clone());
        Some(panel)
    }

    /// Sessions as they are now: panels follow theirs, or go with it.
    pub(super) fn follow_files(&mut self, cx: &mut Context<Self>) {
        let sessions = self.snapshot.clone();
        self.file_panels.retain(|id, panel| match sessions.sessions.iter().find(|s| s.id == *id) {
            Some(info) => {
                panel.update(cx, |p, cx| p.follow(info, cx));
                true
            }
            None => false,
        });
    }

    /// The sessions on a session's page: its own, and its split's.
    fn page_sessions(&self, session_id: &str) -> Vec<String> {
        self.pane_layout(session_id).map_or_else(|| vec![session_id.to_string()], |p| p.ids().into_iter().map(str::to_string).collect())
    }

    /// The panel shown on a session's page.
    pub(super) fn files_beside(&self, session_id: &str, cx: &App) -> Option<Entity<FilePanel>> {
        self.page_sessions(session_id).iter().filter_map(|id| self.file_panels.get(id)).find(|p| p.read(cx).open).cloned()
    }

    pub(super) fn close_files(&mut self, session_id: &str, cx: &mut Context<Self>) {
        while let Some(panel) = self.files_beside(session_id, cx) {
            panel.update(cx, |p, cx| p.toggle(cx));
        }
    }

    /// The header's Files button.
    pub(super) fn toggle_files(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.files_beside(session_id, cx).is_some() {
            self.close_files(session_id, cx);
        } else if let Some(panel) = self.file_panel(session_id, cx) {
            self.make_room(session_id, window, cx);
            panel.update(cx, |p, cx| p.toggle(cx));
        }
    }

    /// Opens a file named in a session's terminal.
    pub(super) fn open_file(&mut self, session_id: &str, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.file_panel(session_id, cx) else { return };
        if !panel.read(cx).open {
            self.close_files(session_id, cx);
            self.make_room(session_id, window, cx);
        }
        panel.update(cx, |p, cx| p.show(path, cx));
    }

    /// The desktop beside the terminal gives its place.
    fn make_room(&mut self, session_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.page_split(session_id).is_some() {
            self.toggle_split(session_id, window, cx);
        }
    }

    fn drop_file(&mut self, file: &DraggedFile, window: &mut Window, cx: &mut Context<Self>) {
        let from = self.terminals.iter().find(|(_, t)| t.entity_id() == file.from).map(|(id, _)| id.clone());
        if let Some(session) = from {
            self.open_file(&session, file.path.clone(), window, cx);
        }
    }

    pub(super) fn files_button(&self, session_id: &str, narrow: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let news = self.file_panels.get(session_id)?.read(cx).newer.is_some();
        let open = self.files_beside(session_id, cx).is_some();
        let theme = cx.theme();
        let sid = session_id.to_string();
        let button = if narrow { Button::icon_only("session-files", "file") } else { Button::new("session-files", "Files").icon("file") };
        let button = button
            .style(if open { ButtonStyle::Outlined } else { ButtonStyle::Ghost })
            .tooltip(if open { "Hide the files" } else if news { "A new file was written: show it beside the terminal" } else { "Show the files the agent writes beside the terminal" })
            .on_click(cx.listener(move |this, _, window, cx| this.toggle_files(&sid, window, cx)));
        Some(div().relative().child(button).when(news && !open, |d| d.child(div().absolute().top(px(2.)).right(px(2.)).child(kit::dot(theme.accent, 7.)))).into_any_element())
    }

    /// The panel beside a page's terminal, which takes a file dropped on it.
    pub(super) fn files_side(&self, session_id: &str, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let panel = self.files_beside(session_id, cx)?;
        let zone = self.drop_zone(session_id, true, cx);
        Some(div().relative().flex_1().min_w(px(0.)).h_full().child(panel).children(zone))
    }

    /// Where a file dragged from a terminal can be dropped, while it's dragged:
    /// over the panel (`open`), or where it would be.
    pub(super) fn drop_zone(&self, session_id: &str, open: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dragged = cx.has_active_drag() && self.page_sessions(session_id).iter().filter_map(|id| self.terminals.get(id)).any(|t| t.read(cx).file_dragged());
        if !dragged || open != self.files_beside(session_id, cx).is_some() {
            return None;
        }
        let theme = cx.theme();
        let over = theme.accent.opacity(0.26);
        Some(
            div()
                .id("file-drop")
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .map(|d| if open { d.left_0() } else { d.w(gpui::relative(0.4)) })
                .p(px(10.))
                .child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(7.))
                        .rounded(corner(10.))
                        .border_2()
                        .border_dashed()
                        .border_color(theme.accent)
                        .bg(theme.elevated.opacity(0.85))
                        .text_size(px(13.))
                        .text_color(theme.text)
                        .child(icon("file", 14., theme.accent))
                        .child("Open here"),
                )
                .drag_over::<DraggedFile>(move |st, _, _, _| st.bg(over))
                .on_drop(cx.listener(|this, file: &DraggedFile, window, cx| this.drop_file(file, window, cx)))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_links_between_files() {
        let l = |link| linked("/a/docs/x.md", link);
        assert_eq!(l("notes.md").as_deref(), Some("/a/docs/notes.md"));
        assert_eq!(l("../b/my%20notes.md#top").as_deref(), Some("/a/b/my notes.md"));
        assert_eq!(l("/etc/x.md").as_deref(), Some("/etc/x.md"));
        assert_eq!(l("100%.md").as_deref(), Some("/a/docs/100%.md"));
        for other in ["#top", "", "mailto:a@b.c", "javascript:x", "file:///etc/x"] {
            assert_eq!(l(other), None, "{other}");
        }
    }
}
