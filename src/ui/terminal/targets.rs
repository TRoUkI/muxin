//! What a click in a terminal opens: the web links in its text, and the names
//! of files (see paths.rs). The one under the pointer is underlined; a click
//! opens it, even where the program takes the mouse. A drag that starts on a
//! link selects text, one on a file takes the file along. Shift leaves the
//! text to select, as for the rest of the mouse.

use std::ops::Range;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::Flags;
use gpui::{Context, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, SharedString, StatefulInteractiveElement, WeakEntity, prelude::*};

use super::paths::file_at;
use super::{TerminalEvent, TerminalView};
use crate::ui::file_panel::DraggedFile;

/// Rows looked at above and below the pointer's, for a link over several.
const AROUND: usize = 12;

/// A link to a server on the machine itself (`http://localhost:5173/x`),
/// which isn't this computer's localhost.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalUrl {
    pub port: u16,
    /// Where the machine's agent connects for it.
    pub connect: String,
    https: bool,
    /// The name the browser asks for.
    name: String,
    /// The path and what follows.
    rest: String,
}

impl LocalUrl {
    /// None for a link to anywhere else.
    pub fn parse(url: &str) -> Option<LocalUrl> {
        let https = scheme(url)? == "https://";
        let after = &url[if https { 8 } else { 7 }..];
        let rest = &after[after.find(['/', '\\', '?', '#']).unwrap_or(after.len())..];
        // Read as a browser does, which knows more ways to write it: 127.1, 0, a@localhost.
        let parsed = reqwest::Url::parse(url).ok()?;
        let port = parsed.port_or_known_default().filter(|p| *p > 0)?;
        let host = parsed.host_str()?.trim_end_matches('.').to_string();
        let ip = host.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok().map(|ip| ip.to_canonical());
        // The agent tries ::1 too when nothing answers at 127.0.0.1.
        let connect = match ip {
            Some(ip) if ip.is_loopback() => ip.to_string(),
            Some(ip) if ip.is_unspecified() => if ip.is_ipv4() { "127.0.0.1" } else { "::1" }.into(),
            None if host == "localhost" || host.ends_with(".localhost") => "127.0.0.1".into(),
            _ => return None,
        };
        // The forward listens on this computer's 127.0.0.1 only.
        let name = if host == "127.0.0.1" || host.ends_with(".localhost") { host } else { "localhost".into() };
        Some(LocalUrl { port, connect, https, name, rest: rest.to_string() })
    }

    /// The same page at this computer's `port`.
    pub fn at(&self, port: u16) -> String {
        format!("{}://{}:{port}{}", if self.https { "https" } else { "http" }, self.name, self.rest)
    }
}

/// "http://" or "https://", when `text` starts with one.
fn scheme(text: &str) -> Option<&'static str> {
    ["https://", "http://"].into_iter().find(|s| text.get(..s.len()).is_some_and(|t| t.eq_ignore_ascii_case(s)))
}

/// A web address as the browser is given it: a name to go to, and only
/// characters a link has (others as %XX). None: not one to open.
pub fn openable(url: &str) -> Option<String> {
    let s = scheme(url)?;
    let after = &url[s.len()..];
    let host = &after[..after.find(['/', '?', '#']).unwrap_or(after.len())];
    if !host.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '[') || !host.chars().all(|c| c.is_ascii_graphic()) || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            out.extend(c.encode_utf8(&mut [0; 4]).bytes().map(|b| format!("%{b:02X}")));
        }
    }
    Some(out)
}

/// A row of a terminal's text.
#[derive(Default)]
pub(super) struct Row {
    pub chars: Vec<char>,
    /// The address a program gave a cell's text (OSC 8), if any.
    links: Vec<Option<String>>,
    /// The terminal broke the line here: it goes on in the next row.
    wraps: bool,
}

/// Something to open, and where its text is.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hit {
    pub url: String,
    /// `url` is a file's path on the session's machine.
    pub file: bool,
    /// Columns, by row (from the first one looked at).
    pub spans: Vec<(usize, Range<usize>)>,
    /// Its text doesn't show the whole address in one piece: said in a tooltip.
    pub say: bool,
}

/// Characters a link's text has.
fn in_link(c: char) -> bool {
    !(c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '`' | '|' | '\\' | '^' | '{' | '}' | '“' | '”' | '‘' | '’' | '«' | '»' | '…' | '\u{2500}'..='\u{259f}'))
}

/// A link's length without what the sentence around it added: "(see
/// https://x.dev/a_(b))." ends at "a_(b)".
fn trimmed(link: &[char]) -> usize {
    let mut n = link.len();
    while n > 0 {
        let count = |c: char| link[..n].iter().filter(|x| **x == c).count();
        let drop = match link[n - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' | '*' => true,
            ')' => count(')') > count('('),
            ']' => count(']') > count('['),
            _ => false,
        };
        if !drop {
            break;
        }
        n -= 1;
    }
    n
}

/// Whether the program itself broke a link at the end of `row`, to go on in
/// `next` (Claude Code wraps its own text): a link runs to the very edge, and
/// what comes next reads like the rest of one, not like the next word.
fn broken_link(row: &Row, next: &Row, inside: bool) -> bool {
    if !row.chars.last().is_some_and(|c| in_link(*c)) {
        return false;
    }
    let from = row.chars.iter().rposition(|c| !in_link(*c)).map_or(0, |i| i + 1);
    let end: String = row.chars[from..].iter().collect();
    if !(inside && from <= indent(row) || end.contains("://")) {
        return false;
    }
    let start = indent(next);
    let word: Vec<char> = next.chars[start..].iter().copied().take_while(|c| in_link(*c)).collect();
    let word: String = word[..trimmed(&word)].iter().collect();
    !word.contains("://") && word.contains(|c: char| c.is_ascii_digit() || "/?=&%#_-.~+".contains(c))
}

pub(super) fn indent(row: &Row) -> usize {
    row.chars.iter().position(|c| *c != ' ').unwrap_or(row.chars.len())
}

/// The link at (`row`, `col`).
fn link_at(rows: &[Row], row: usize, col: usize) -> Option<Hit> {
    let here = rows.get(row)?;
    // The program's own (OSC 8): its text can be anything.
    if let Some(url) = here.links.get(col)?.as_ref() {
        let url = openable(url)?;
        return Some(program_link(rows, row, col, url));
    }
    // The lines the row is part of, as one text, each character with its place.
    let mut first = row;
    while first > 0 && rows[first - 1].wraps {
        first -= 1;
    }
    // Breaks the program made: from as far up as a link could have started.
    let mut start = first;
    while start > 0 && (rows[start - 1].wraps || rows[start - 1].chars.last().is_some_and(|c| in_link(*c))) {
        start -= 1;
    }
    let mut text: Vec<(char, usize, usize)> = Vec::new();
    let (mut from, mut inside) = (0, false);
    for r in start..rows.len() {
        text.extend(rows[r].chars.iter().enumerate().skip(from).map(|(c, ch)| (*ch, r, c)));
        let next = rows.get(r + 1);
        if rows[r].wraps && next.is_some() {
            from = 0;
        } else if let Some(next) = next.filter(|n| broken_link(&rows[r], n, inside)) {
            from = indent(next);
            inside = true;
        } else if r >= row {
            break;
        } else {
            // Another line: this one wasn't part of it.
            text.clear();
            (from, inside) = (0, false);
        }
    }
    let at = text.iter().position(|(_, r, c)| (*r, *c) == (row, col))?;
    let chars: Vec<char> = text.iter().map(|(c, ..)| *c).collect();
    let mut i = 0;
    while i < chars.len() && i <= at {
        let head: String = chars[i..chars.len().min(i + 8)].iter().collect();
        if scheme(&head).is_none() || i > 0 && chars[i - 1].is_alphanumeric() {
            i += 1;
            continue;
        }
        let whole = chars[i..].iter().take_while(|c| in_link(**c)).count();
        let end = i + trimmed(&chars[i..i + whole]);
        // Cut short by the program ("https://x.dev/a…"): it leads nowhere.
        let cut = chars.get(i + whole) == Some(&'…');
        if at < end && !cut {
            let url: String = chars[i..end].iter().collect();
            let mut spans: Vec<(usize, Range<usize>)> = Vec::new();
            for (_, r, c) in &text[i..end] {
                match spans.last_mut() {
                    Some((row, cols)) if row == r => cols.end = c + 1,
                    _ => spans.push((*r, *c..c + 1)),
                }
            }
            return Some(Hit { url: openable(&url)?, file: false, say: spans.len() > 1, spans });
        }
        i += whole.max(1);
    }
    None
}

/// All of a program's own link around a cell: the rows it goes on in too.
fn program_link(rows: &[Row], row: usize, col: usize, url: String) -> Hit {
    let link = &rows[row].links[col];
    let run = |r: usize, near: usize| {
        let l = &rows[r].links;
        let from = (0..=near).rev().take_while(|c| l[*c] == *link).last().unwrap_or(near);
        let to = (near..l.len()).take_while(|c| l[*c] == *link).last().unwrap_or(near);
        from..to + 1
    };
    let mut spans = vec![(row, run(row, col))];
    // Up while it starts its row, down while it ends it.
    while let Some((r, cols)) = spans.first().cloned() {
        let Some(near) = r.checked_sub(1).filter(|_| cols.start <= indent(&rows[r])).and_then(|up| rows[up].links.iter().rposition(Option::is_some).filter(|c| rows[up].links[*c] == *link)) else { break };
        spans.insert(0, (r - 1, run(r - 1, near)));
    }
    while let Some((r, cols)) = spans.last().cloned() {
        let last = rows[r].chars.iter().rposition(|c| *c != ' ').map_or(0, |c| c + 1);
        let Some(near) = rows.get(r + 1).filter(|_| cols.end >= last).and_then(|down| down.links.get(indent(down)).filter(|l| *l == link).map(|_| indent(down))) else { break };
        spans.push((r + 1, run(r + 1, near)));
    }
    let text: String = spans.iter().flat_map(|(r, cols)| rows[*r].chars[cols.clone()].iter()).collect();
    Hit { say: spans.len() > 1 || text != url, url, file: false, spans }
}

/// The pointer in a terminal, and what a click there opens.
#[derive(Default)]
pub(super) struct Aim {
    /// The cell under the pointer, while a click there could open something.
    cell: Option<(usize, usize)>,
    hit: Option<Hit>,
    /// Pressed on it, not let go yet.
    pressed: Option<(MouseDownEvent, Hit)>,
    /// The file dragged off it last: gone once that drag has ended.
    dragged: Option<WeakEntity<DraggedFile>>,
}

impl Aim {
    pub(super) fn on_target(&self) -> bool {
        self.hit.is_some()
    }

    /// Where the target's text is, in rows of the screen.
    pub(super) fn spans(&self) -> &[(usize, Range<usize>)] {
        self.hit.as_ref().map_or(&[], |h| &h.spans)
    }

    /// The whole address, when the text doesn't show it.
    pub(super) fn tip(&self) -> Option<SharedString> {
        self.hit.as_ref().filter(|h| h.say).map(|h| h.url.clone().into())
    }

    /// The file a drag from here takes along.
    pub(super) fn file(&self) -> Option<String> {
        self.hit.as_ref().filter(|h| h.file).map(|h| h.url.clone())
    }
}

impl TerminalView {
    /// The link at a cell of the screen, its place in rows of the screen.
    fn target_at(&self, (col, row): (usize, usize)) -> Option<Hit> {
        let first = row.saturating_sub(AROUND);
        let rows: Vec<Row> = {
            let term = self.shared.term.lock();
            let (grid, cols) = (term.grid(), term.columns());
            if row >= term.screen_lines() || col >= cols {
                return None;
            }
            (first..(row + AROUND + 1).min(term.screen_lines()))
                .map(|r| {
                    let line = &grid[Line(r as i32 - grid.display_offset() as i32)];
                    let cells = (0..cols).map(|c| &line[Column(c)]);
                    Row {
                        chars: cells.clone().map(|c| c.c).collect(),
                        links: cells.map(|c| c.hyperlink().map(|h| h.uri().to_string())).collect(),
                        wraps: line[Column(cols - 1)].flags.contains(Flags::WRAPLINE),
                    }
                })
                .collect()
        };
        let at = row - first;
        let mut hit = link_at(&rows, at, col).or_else(|| {
            let files = self.files.as_ref()?();
            let (path, spans) = file_at(&rows, at, col, &files)?;
            let shown: String = spans.iter().flat_map(|(r, cols)| rows[*r].chars[cols.clone()].iter()).collect();
            Some(Hit { say: shown != path, url: path, file: true, spans })
        })?;
        hit.spans.iter_mut().for_each(|(r, _)| *r += first);
        // Someone else's session: its localhost is a machine that isn't ours to reach.
        (!self.guest || !hit.file && LocalUrl::parse(&hit.url).is_none()).then_some(hit)
    }

    /// Follows the pointer (None: it left).
    pub(super) fn aim(&mut self, cell: Option<(usize, usize)>, mods: &Modifiers, cx: &mut Context<Self>) {
        self.aim.cell = cell.filter(|_| !mods.shift && !self.selecting && self.pressed.is_none());
        let before = self.aim.hit.take();
        self.look_again();
        if self.aim.hit != before {
            cx.notify();
        }
    }

    /// What's under the pointer now: the text may have changed or scrolled.
    pub(super) fn look_again(&mut self) {
        self.aim.hit = self.aim.cell.and_then(|cell| self.target_at(cell));
    }

    /// A press on a link is kept from the program and from selecting, until
    /// it's let go (a click) or moves on (a selection). False: not on one.
    pub(super) fn press_target(&mut self, button: MouseButton, e: &MouseDownEvent, cell: (usize, usize)) -> bool {
        self.aim.pressed = None;
        if button != MouseButton::Left || e.modifiers.shift || e.click_count > 1 {
            return false;
        }
        self.aim.pressed = self.target_at(cell).map(|hit| (e.clone(), hit));
        self.aim.pressed.is_some()
    }

    /// The press that was on a link, when the pointer has moved off its cell.
    pub(super) fn leave_target(&mut self, cell: (usize, usize)) -> Option<MouseDownEvent> {
        let (down, _) = self.aim.pressed.as_ref().filter(|(_, hit)| !hit.file)?;
        if self.cell(down.position).is_some_and(|(col, row, _)| (col, row) == cell) {
            return None;
        }
        self.aim.pressed.take().map(|(down, _)| down)
    }

    /// Lets go of a press on a link: opens it, if it's still there.
    pub(super) fn release_target(&mut self, e: &MouseUpEvent, cx: &mut Context<Self>) -> bool {
        let Some((_, pressed)) = self.aim.pressed.take() else { return false };
        let now = self.cell(e.position).and_then(|(col, row, _)| self.target_at((col, row)));
        if now.is_some_and(|hit| hit.url == pressed.url) {
            match LocalUrl::parse(&pressed.url) {
                _ if pressed.file => cx.emit(TerminalEvent::File(pressed.url)),
                Some(local) => cx.emit(TerminalEvent::Local(local)),
                None => cx.open_url(&pressed.url),
            }
        }
        true
    }

    /// Whether what's being dragged is a file from here.
    pub fn file_dragged(&self) -> bool {
        self.aim.dragged.as_ref().is_some_and(|d| d.upgrade().is_some())
    }

    /// Lets the file under the pointer be dragged off.
    pub(super) fn drag_files<E: StatefulInteractiveElement>(&self, el: E, cx: &mut Context<Self>) -> E {
        let Some(path) = self.aim.file() else { return el };
        let me = cx.weak_entity();
        el.on_drag(DraggedFile { path, from: cx.entity_id() }, move |file, _, _, cx| {
            let file = file.clone();
            let shown = cx.new(|_| file);
            let _ = me.update(cx, |this, cx| {
                this.aim.dragged = Some(shown.downgrade());
                this.aim.pressed = None;
                cx.notify();
            });
            shown
        })
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const WIDE: usize = 60;

    /// Rows as wide as the terminal; "↩" at the end: the terminal broke the line there.
    pub fn rows(width: usize, lines: &[&str]) -> Vec<Row> {
        lines
            .iter()
            .map(|l| {
                let (text, wraps) = l.strip_suffix('↩').map_or((*l, false), |t| (t, true));
                let mut chars: Vec<char> = text.chars().collect();
                assert!(chars.len() <= width, "{l:?} is too long");
                chars.resize(width, ' ');
                Row { links: vec![None; width], chars, wraps }
            })
            .collect()
    }

    fn at(rows: &[Row], row: usize, col: usize) -> Option<String> {
        link_at(rows, row, col).map(|h| h.url)
    }

    #[test]
    fn finds_the_link_under_the_pointer() {
        let r = rows(WIDE, &["  see https://muxin.dev/docs and http://x.dev/b, or not"]);
        assert_eq!(at(&r, 0, 6).as_deref(), Some("https://muxin.dev/docs"));
        assert_eq!(at(&r, 0, 27).as_deref(), Some("https://muxin.dev/docs"));
        assert_eq!(at(&r, 0, 28), None);
        assert_eq!(at(&r, 0, 33).as_deref(), Some("http://x.dev/b"));
        assert_eq!(at(&r, 0, 2), None);
        assert_eq!(link_at(&r, 0, 10).unwrap().spans, vec![(0, 6..28)]);
        assert!(!link_at(&r, 0, 10).unwrap().say);
    }

    #[test]
    fn leaves_out_the_sentence_around_it() {
        for (text, url) in [
            ("(https://x.dev/a).", "https://x.dev/a"),
            ("https://x.dev/a_(b)", "https://x.dev/a_(b)"),
            ("(see https://x.dev/a_(b)).", "https://x.dev/a_(b)"),
            ("[docs](https://x.dev/a)", "https://x.dev/a"),
            ("\"https://x.dev/a\",", "https://x.dev/a"),
            ("**https://x.dev/a**", "https://x.dev/a"),
            ("│ https://x.dev/a│", "https://x.dev/a"),
            ("https://x.dev/?q=a&b=c#d!", "https://x.dev/?q=a&b=c#d"),
            ("HTTPS://X.dev/A", "HTTPS://X.dev/A"),
        ] {
            let r = rows(WIDE, &[text]);
            let col = r[0].chars.iter().position(|c| *c == ':').unwrap();
            assert_eq!(at(&r, 0, col).as_deref(), Some(url), "{text}");
        }
    }

    #[test]
    fn opens_only_whole_web_addresses() {
        for text in ["file:///etc/passwd://", "javascript://x", "https://", "http://)", "https://x.dev/very-lo…", "xhttp://x.dev", "https://еxample.com/a", "https:// x.dev"] {
            let r = rows(WIDE, &[text]);
            assert!((0..WIDE).all(|c| at(&r, 0, c).is_none()), "{text}");
        }
        assert_eq!(openable("https://x.dev/é?q=ü").as_deref(), Some("https://x.dev/%C3%A9?q=%C3%BC"));
        assert_eq!(openable("https://x.dev/a\nb"), None);
    }

    #[test]
    fn follows_a_link_the_terminal_broke() {
        let r = rows(20, &["go https://x.dev/aaa↩", "bbbbbbbbbbbbbbbbbbbb↩", "ccc then"]);
        for (row, col) in [(0, 5), (1, 0), (1, 19), (2, 2)] {
            let hit = link_at(&r, row, col).unwrap();
            assert_eq!(hit.url, "https://x.dev/aaabbbbbbbbbbbbbbbbbbbbccc");
            assert_eq!(hit.spans, vec![(0, 3..20), (1, 0..20), (2, 0..3)]);
            assert!(hit.say);
        }
        assert_eq!(at(&r, 2, 5), None);
    }

    #[test]
    fn follows_a_link_the_program_broke() {
        let r = rows(20, &["  intro", "  https://x.dev/aaaa", "  bbb/cccccccccccccc", "  dd?e=1 then", "  more"]);
        for (row, col) in [(1, 2), (2, 2), (3, 3)] {
            assert_eq!(at(&r, row, col).as_deref(), Some("https://x.dev/aaaabbb/ccccccccccccccdd?e=1"), "{row},{col}");
        }
        assert_eq!(at(&r, 3, 0), None);
        assert_eq!(at(&r, 3, 10), None);
    }

    #[test]
    fn a_link_to_the_edge_does_not_take_the_next_word() {
        let r = rows(20, &["  https://x.dev/aaaa", "  and then."]);
        assert_eq!(at(&r, 0, 4).as_deref(), Some("https://x.dev/aaaa"));
        assert_eq!(at(&r, 1, 3), None);
        let r = rows(20, &["  https://x.dev/aaaa", "  https://x.dev/b"]);
        assert_eq!(at(&r, 0, 4).as_deref(), Some("https://x.dev/aaaa"));
        assert_eq!(at(&r, 1, 4).as_deref(), Some("https://x.dev/b"));
        // Text to the edge that isn't a link has nothing to go on.
        let r = rows(20, &["  aaaaaaaaaaaaaaaaaa", "  b/c https://x.dev"]);
        assert_eq!(at(&r, 1, 3), None);
        assert_eq!(at(&r, 1, 8).as_deref(), Some("https://x.dev"));
    }

    #[test]
    fn a_programs_own_link_says_where_it_goes() {
        let mut r = rows(20, &["  see the docs", "  here, now"]);
        let link = Some("https://x.dev/d".to_string());
        (6..14).for_each(|c| r[0].links[c] = link.clone());
        (2..6).for_each(|c| r[1].links[c] = link.clone());
        let hit = link_at(&r, 1, 3).unwrap();
        assert_eq!((hit.url.as_str(), hit.say), ("https://x.dev/d", true));
        assert_eq!(hit.spans, vec![(0, 6..14), (1, 2..6)]);
        assert_eq!(link_at(&r, 0, 7).unwrap().spans, hit.spans);
        // Only the web: no files, no apps.
        r[0].links[0] = Some("file:///etc/passwd".into());
        assert_eq!(at(&r, 0, 0), None);
    }

    #[test]
    fn knows_a_link_to_the_machine_itself() {
        let l = |u| LocalUrl::parse(u);
        let a = l("http://localhost:5173/a?b#c").unwrap();
        assert_eq!((a.port, a.connect.as_str(), a.at(5174).as_str()), (5173, "127.0.0.1", "http://localhost:5174/a?b#c"));
        assert_eq!(l("https://LOCALHOST").unwrap().at(8443), "https://localhost:8443");
        assert_eq!(l("https://localhost").unwrap().port, 443);
        assert_eq!(l("http://0.0.0.0:80?x").unwrap().at(81), "http://localhost:81?x");
        assert_eq!(l("http://127.0.0.1:3000/").unwrap().at(3000), "http://127.0.0.1:3000/");
        assert_eq!(l("http://shop.localhost:3000").unwrap().at(3001), "http://shop.localhost:3001");
        let six = l("http://[::1]:3000/x").unwrap();
        assert_eq!((six.connect.as_str(), six.at(3000).as_str()), ("::1", "http://localhost:3000/x"));
        for (same, connect) in [("a@localhost", "127.0.0.1"), ("localhost.", "127.0.0.1"), ("0", "127.0.0.1"), ("127.1", "127.0.0.1"), ("2130706433", "127.0.0.1"), ("[::ffff:127.0.0.1]", "127.0.0.1"), ("127.0.0.2", "127.0.0.2")] {
            let local = LocalUrl::parse(&format!("http://{same}:3000/x")).unwrap_or_else(|| panic!("{same}"));
            assert_eq!((local.connect.as_str(), local.at(3001).replace("127.0.0.1", "localhost").as_str()), (connect, "http://localhost:3001/x"), "{same}");
        }
        for other in ["http://x.dev:3000", "http://localhost.evil.com", "http://localhost:3000@evil.com/", "http://localhost:0", "http://localhost:99999", "http://192.168.0.2:3000", "ftp://localhost"] {
            assert_eq!(l(other), None, "{other}");
        }
    }
}
