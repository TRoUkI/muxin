//! Markdown as the files panel shows it: parsed once into a flat list of
//! blocks (so a long file is drawn only where it's looked at), each drawn on
//! its own. Pictures are named, not loaded; HTML is shown as it's written.

use std::ops::Range;
use std::rc::Rc;

use gpui::{AnyElement, App, FontStyle, FontWeight, Hsla, InteractiveText, SharedString, StrikethroughStyle, StyledText, TextRun, UnderlineStyle, Window, div, prelude::*, px};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::kit::{Tooltip, corner};
use super::theme::{ActiveTheme, mono_font};

/// What's drawn as one block, at most: longer code, tables and texts are
/// several, joined. Bytes are of code and of a text.
const CODE_LINES: usize = 80;
const CODE_BYTES: usize = 8000;
const TABLE_ROWS: usize = 40;
const TEXT_BYTES: usize = 4000;
/// A longer line of code goes on in the next.
const LINE: usize = 500;
/// The most drawn of a table's cell, in bytes, and of its columns.
const CELL: usize = 1000;
const COLUMNS: usize = 100;
/// The most levels of quotes and lists drawn. (Each quote is a box in the
/// one around it: thousands are more than the stack holds.)
const QUOTES: usize = 8;
const DEPTH: usize = 10;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    muted: bool,
}

/// Text with its styles and links, by byte range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rich {
    pub text: String,
    styles: Vec<(Range<usize>, Style)>,
    pub links: Vec<(Range<usize>, String)>,
}

impl Rich {
    fn push(&mut self, text: &str, style: Style, link: Option<&String>) {
        if text.is_empty() {
            return;
        }
        let from = self.text.len();
        self.text.push_str(text);
        let to = self.text.len();
        match self.styles.last_mut() {
            Some((r, s)) if *s == style && r.end == from => r.end = to,
            _ => self.styles.push((from..to, style)),
        }
        if let Some(link) = link {
            match self.links.last_mut() {
                Some((r, l)) if l == link && r.end == from => r.end = to,
                _ => self.links.push((from..to, link.clone())),
            }
        }
    }

    /// The links whose text isn't their address, which a tooltip says.
    fn hidden(&self) -> Vec<(Range<usize>, SharedString)> {
        self.links.iter().filter(|(l, to)| self.text[l.clone()] != **to).map(|(l, to)| (l.clone(), to.clone().into())).collect()
    }

    /// Where a piece from `from`, of at most `max` bytes, ends: after a space, if it has any.
    fn break_at(&self, from: usize, max: usize) -> usize {
        let rest = &self.text[from..];
        if rest.len() <= max {
            return self.text.len();
        }
        let end = floor(rest, max);
        from + rest[..end].rfind(' ').map_or(end, |i| i + 1)
    }

    fn slice(&self, part: Range<usize>) -> Rich {
        fn within<T: Clone>(all: &[(Range<usize>, T)], part: &Range<usize>) -> Vec<(Range<usize>, T)> {
            let from = all.partition_point(|(r, _)| r.end <= part.start);
            all[from..].iter().take_while(|(r, _)| r.start < part.end).map(|(r, v)| (r.start.max(part.start) - part.start..r.end.min(part.end) - part.start, v.clone())).collect()
        }
        Rich { text: self.text[part.clone()].to_string(), styles: within(&self.styles, &part), links: within(&self.links, &part) }
    }

    /// In pieces short enough to draw.
    fn pieces(self) -> Vec<Rich> {
        if self.text.len() <= TEXT_BYTES {
            return vec![self];
        }
        let mut out = Vec::new();
        let mut from = 0;
        while from < self.text.len() {
            let to = self.break_at(from, TEXT_BYTES);
            out.push(self.slice(from..to));
            from = to;
        }
        out
    }
}

/// The last place at or before `at` where `text` can be cut.
fn floor(text: &str, at: usize) -> usize {
    (0..=at.min(text.len())).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Heading(u8, Rich),
    Text(Rich),
    /// Some lines of code; whether they're its first and its last.
    Code(String, bool, bool),
    Table(Rows),
    Rule,
}

/// Some rows of a table.
#[derive(Clone, Debug, PartialEq)]
pub struct Rows {
    /// The first of them is the table's head, when they're its `first`.
    rows: Vec<Vec<Rich>>,
    /// Each column's longest text, in the whole table.
    widths: Rc<Vec<f32>>,
    first: bool,
    last: bool,
}

/// A piece of a document, top to bottom.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Lists it's in, and the bullet or number it starts with.
    depth: usize,
    marker: Option<String>,
    quotes: usize,
    pub kind: Kind,
}

/// A plain text file: lines in the monospace font.
pub fn plain(text: &str) -> Vec<Block> {
    let mut out = Vec::new();
    code(text, &mut out, 0, 0);
    out
}

fn code(text: &str, out: &mut Vec<Block>, depth: usize, quotes: usize) {
    let mut parts = vec![String::new()];
    let mut lines = 0;
    for line in text.trim_end_matches('\n').split('\n') {
        let mut line = line;
        loop {
            let (piece, rest) = line.split_at(floor(line, LINE));
            let part = parts.last_mut().unwrap();
            if lines == CODE_LINES || lines > 0 && part.len() + piece.len() > CODE_BYTES {
                parts.push(piece.to_string());
                lines = 1;
            } else {
                if lines > 0 {
                    part.push('\n');
                }
                part.push_str(piece);
                lines += 1;
            }
            line = rest;
            if line.is_empty() {
                break;
            }
        }
    }
    let count = parts.len();
    for (i, part) in parts.into_iter().enumerate() {
        out.push(Block { depth, marker: None, quotes, kind: Kind::Code(part, i == 0, i + 1 == count) });
    }
}

fn table_done(mut rows: Vec<Vec<Rich>>, out: &mut Vec<Block>, depth: usize, quotes: usize) {
    for cell in rows.iter_mut().flatten().filter(|c| c.text.len() > CELL) {
        *cell = cell.slice(0..cell.break_at(0, CELL));
        cell.push("…", Style { muted: true, ..Default::default() }, None);
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    // Short columns whole; the rest of the room to the long ones, by their longest text.
    let widths: Vec<f32> = (0..columns).map(|c| rows.iter().filter_map(|r| r.get(c)).map(|r| r.text.chars().count()).max().unwrap_or(0).clamp(2, 60) as f32).collect();
    let widths = Rc::new(widths);
    let count = rows.len().div_ceil(TABLE_ROWS);
    let mut rows = rows.into_iter();
    for i in 0..count {
        let part = Rows { rows: rows.by_ref().take(TABLE_ROWS).collect(), widths: widths.clone(), first: i == 0, last: i + 1 == count };
        out.push(Block { depth, marker: None, quotes, kind: Kind::Table(part) });
    }
}

pub fn parse(text: &str) -> Vec<Block> {
    let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS;
    let mut out: Vec<Block> = Vec::new();
    let mut rich = Rich::default();
    let mut style = Style::default();
    let mut link: Option<String> = None;
    // Lists: the next number, or None for bullets.
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut marker: Option<String> = None;
    let mut quotes = 0;
    // Text that isn't Markdown: code, HTML, the lines on top of a file.
    let mut raw: Option<String> = None;
    let mut table: Option<Vec<Vec<Rich>>> = None;

    fn text_done(rich: &mut Rich, marker: &mut Option<String>, depth: usize, quotes: usize, out: &mut Vec<Block>) {
        let mut done = std::mem::take(rich);
        // An item with no text still has its bullet.
        if done.text.trim().is_empty() && marker.is_none() {
            return;
        }
        if done.text.is_empty() {
            done.push(" ", Style::default(), None);
        }
        for piece in done.pieces() {
            out.push(Block { depth, marker: marker.take(), quotes, kind: Kind::Text(piece) });
        }
    }

    for event in Parser::new_ext(text, options) {
        match event {
            Event::Text(t) | Event::Html(t) if raw.is_some() => raw.as_mut().unwrap().push_str(&t),
            Event::Text(t) => rich.push(&t, style, link.as_ref()),
            Event::Code(t) => rich.push(&t, Style { code: true, ..style }, link.as_ref()),
            Event::InlineHtml(t) | Event::Html(t) => match t.trim() {
                "<br>" | "<br/>" | "<br />" => rich.push("\n", style, None),
                t if t.starts_with("<!--") => {}
                _ => rich.push(&t, Style { muted: true, ..style }, None),
            },
            Event::InlineMath(t) | Event::DisplayMath(t) => rich.push(&t, Style { code: true, ..style }, None),
            Event::FootnoteReference(t) => rich.push(&format!("[{t}]"), style, None),
            Event::SoftBreak => rich.push(" ", style, link.as_ref()),
            Event::HardBreak => rich.push("\n", style, None),
            Event::Rule => out.push(Block { depth: lists.len(), marker: None, quotes, kind: Kind::Rule }),
            Event::TaskListMarker(done) => marker = Some(if done { "☑" } else { "☐" }.into()),
            Event::Start(tag) => match tag {
                Tag::Strong => style.bold = true,
                Tag::Emphasis => style.italic = true,
                Tag::Strikethrough => style.strike = true,
                Tag::Link { dest_url, .. } => link = Some(dest_url.to_string()),
                Tag::Image { .. } => {
                    rich.push("[Picture: ", Style { muted: true, ..style }, None);
                    style.muted = true;
                }
                Tag::List(first) => {
                    // A list inside an item: the item's own text comes first.
                    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
                    lists.push(first);
                }
                Tag::Item => {
                    marker = Some(match lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".into(),
                    });
                }
                Tag::BlockQuote(_) => {
                    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
                    quotes += 1;
                }
                Tag::CodeBlock(_) => {
                    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
                    raw = Some(String::new());
                }
                Tag::HtmlBlock | Tag::MetadataBlock(_) => raw = Some(String::new()),
                Tag::Table(_) => {
                    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
                    table = Some(Vec::new());
                }
                Tag::TableHead | Tag::TableRow => {
                    if let Some(t) = table.as_mut() {
                        t.push(Vec::new());
                    }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Strong => style.bold = false,
                TagEnd::Emphasis => style.italic = false,
                TagEnd::Strikethrough => style.strike = false,
                TagEnd::Link => link = None,
                TagEnd::Image => {
                    style.muted = false;
                    rich.push("]", Style { muted: true, ..style }, None);
                }
                TagEnd::Heading(level) => {
                    let level = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        _ => 4,
                    };
                    for piece in std::mem::take(&mut rich).pieces() {
                        out.push(Block { depth: lists.len(), marker: marker.take(), quotes, kind: Kind::Heading(level, piece) });
                    }
                }
                TagEnd::Paragraph | TagEnd::Item => text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out),
                TagEnd::List(_) => {
                    lists.pop();
                }
                TagEnd::BlockQuote(_) => quotes -= 1,
                TagEnd::CodeBlock | TagEnd::MetadataBlock(_) => code(&raw.take().unwrap_or_default(), &mut out, lists.len(), quotes),
                TagEnd::HtmlBlock => {
                    let html = raw.take().unwrap_or_default();
                    let html = html.trim();
                    if !(html.starts_with("<!--") && html.ends_with("-->")) {
                        rich.push(html, Style { muted: true, ..Default::default() }, None);
                        text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
                    }
                }
                TagEnd::TableCell => {
                    let cell = std::mem::take(&mut rich);
                    if let Some(row) = table.as_mut().and_then(|t| t.last_mut()).filter(|r| r.len() < COLUMNS) {
                        row.push(cell);
                    }
                }
                TagEnd::Table => {
                    if let Some(rows) = table.take() {
                        table_done(rows, &mut out, lists.len(), quotes);
                    }
                }
                _ => {}
            },
        }
    }
    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
    for b in &mut out {
        b.quotes = b.quotes.min(QUOTES);
        b.depth = b.depth.min(DEPTH);
    }
    out
}

/// Called with a link's address when it's clicked.
pub type OnLink = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// `r` in the page's font, bold all through or not, in `color`.
fn rich(id: (&'static str, usize), r: &Rich, bold: bool, color: Hsla, on_link: &OnLink, window: &Window, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let base = window.text_style();
    let mut runs: Vec<TextRun> = Vec::new();
    for (range, style) in &r.styles {
        // A style can run on past a link's start or end.
        let mut at = range.start;
        while at < range.end {
            let link = r.links.iter().find(|(l, _)| l.contains(&at));
            let end = match link {
                Some((l, _)) => l.end,
                None => r.links.iter().map(|(l, _)| l.start).find(|s| *s > at).unwrap_or(range.end),
            }
            .min(range.end);
            let mut run = base.to_run(end - at);
            run.color = color;
            if style.code {
                run.font.family = mono_font().into();
                run.background_color = Some(theme.element);
            }
            if bold || style.bold {
                run.font.weight = FontWeight::SEMIBOLD;
            }
            if style.italic {
                run.font.style = FontStyle::Italic;
            }
            if style.muted {
                run.color = theme.text_placeholder;
            }
            if style.strike {
                run.strikethrough = Some(StrikethroughStyle { thickness: px(1.), color: None });
            }
            if link.is_some() {
                run.color = theme.text_accent;
                run.underline = Some(UnderlineStyle { thickness: px(1.), color: Some(theme.text_accent.opacity(0.4)), wavy: false });
            }
            runs.push(run);
            at = end;
        }
    }
    let text = StyledText::new(r.text.clone()).with_runs(runs);
    if r.links.is_empty() {
        return text.into_any_element();
    }
    let (ranges, addresses): (Vec<_>, Vec<String>) = r.links.iter().cloned().unzip();
    let on_link = on_link.clone();
    let hidden = r.hidden();
    InteractiveText::new(id, text)
        .on_click(ranges, move |i, window, cx| on_link(&addresses[i], window, cx))
        .tooltip(move |at, window, cx| hidden.iter().find(|(l, _)| l.contains(&at)).map(|(_, to)| Tooltip::view(to.clone(), window, cx)))
        .into_any_element()
}

/// Draws block `ix` of a document.
pub fn block(ix: usize, b: &Block, on_link: &OnLink, window: &mut Window, cx: &mut App) -> AnyElement {
    let theme = cx.theme();
    let body = match &b.kind {
        Kind::Heading(level, r) => {
            let size = [20., 16.5, 14.5, 13.5][(*level as usize - 1).min(3)];
            div()
                .pt(px(if ix == 0 { 0. } else { 10. }))
                .pb(px(2.))
                .text_size(px(size))
                .when(*level <= 2, |d| d.pb(px(5.)).border_b_1().border_color(theme.border_variant))
                .child(rich(("md-heading", ix), r, true, theme.text, on_link, window, cx))
                .into_any_element()
        }
        Kind::Text(r) => rich(("md-text", ix), r, false, if b.quotes > 0 { theme.text_muted } else { theme.text }, on_link, window, cx),
        Kind::Rule => div().my(px(6.)).h(px(1.)).w_full().bg(theme.border).into_any_element(),
        Kind::Code(text, first, last) => {
            let mut d = div()
                .id(("md-code", ix))
                .w_full()
                .px(px(12.))
                .bg(theme.element)
                .when(*first, |d| d.pt(px(9.)).rounded_t(corner(6.)))
                .when(*last, |d| d.pb(px(9.)).rounded_b(corner(6.)))
                .overflow_x_scroll()
                .font_family(mono_font())
                .text_size(px(12.))
                .line_height(px(18.))
                .children(text.split('\n').map(|l| div().whitespace_nowrap().child(SharedString::from(if l.is_empty() { " ".to_string() } else { l.replace('\t', "    ") }))));
            // The wheel scrolls the page over it; only sideways moves it.
            d.style().restrict_scroll_to_axis = Some(true);
            d.into_any_element()
        }
        Kind::Table(Rows { rows, widths, first, last }) => {
            div()
                .w_full()
                .flex()
                .flex_col()
                .border_x_1()
                .border_color(theme.border)
                .when(*first, |d| d.border_t_1().rounded_t(corner(6.)))
                .when(*last, |d| d.border_b_1().rounded_b(corner(6.)))
                .overflow_hidden()
                .text_size(px(12.5))
                .children(rows.iter().enumerate().map(|(n, row)| {
                    let head = *first && n == 0;
                    div()
                        .flex()
                        .w_full()
                        .when(head, |d| d.bg(theme.element))
                        .when(!head, |d| d.border_t_1().border_color(theme.border_variant))
                        .children(widths.iter().enumerate().map(|(c, w)| {
                            let mut d = div().flex_basis(px(w.min(14.) * 7.8 + 20.)).flex_shrink().min_w(px(0.));
                            d.style().flex_grow = Some((w - 14.).max(0.01));
                            d
                                .px(px(9.))
                                .py(px(5.))
                                .when(c > 0, |d| d.border_l_1().border_color(theme.border_variant))
                                .children(row.get(c).map(|r| rich(("md-cell", ix * 1_000_000 + n * 100 + c), r, head, theme.text, on_link, window, cx)))
                        }))
                }))
                .into_any_element()
        }
    };
    let joined = matches!(&b.kind, Kind::Code(_, false, _) | Kind::Table(Rows { first: false, .. }));
    let body = div()
        .flex()
        .w_full()
        .pl(px(18. * (b.depth.saturating_sub(1)) as f32))
        .when(b.depth > 0, |d| {
            d.child(div().flex_none().w(px(22.)).pr(px(6.)).text_color(theme.text_placeholder).child(b.marker.clone().unwrap_or_default()))
        })
        .child(div().flex_1().min_w(px(0.)).child(body));
    let quoted = (0..b.quotes).fold(body, |inner, _| div().flex().w_full().pl(px(12.)).border_l_2().border_color(theme.border).child(inner));
    div()
        .w_full()
        .px(px(20.))
        .when(!joined && ix > 0, |d| d.pt(px(if b.marker.is_some() { 4. } else { 9. })))
        .text_size(px(13.5))
        .line_height(gpui::relative(1.5))
        .text_color(theme.text)
        .child(quoted)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document as text: one line per block.
    fn show(text: &str) -> Vec<String> {
        parse(text)
            .iter()
            .map(|b| {
                let what = match &b.kind {
                    Kind::Heading(n, r) => format!("h{n} {}", r.text),
                    Kind::Text(r) => r.text.clone(),
                    Kind::Code(t, first, last) => format!("code {first} {last} {t:?}"),
                    Kind::Table(t) => t.rows.iter().map(|r| r.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(";"),
                    Kind::Rule => "---".into(),
                };
                format!("{}{}{}{what}", ">".repeat(b.quotes), "  ".repeat(b.depth), b.marker.as_ref().map(|m| format!("{m} ")).unwrap_or_default())
            })
            .collect()
    }

    #[test]
    fn reads_the_parts_of_a_document() {
        assert_eq!(show("# A `b`\n\none\ntwo\n\n---\n\n> q\n>> r\n"), ["h1 A b", "one two", "---", ">q", ">>r"]);
        assert_eq!(show("|a|b|\n|-|-|\n|1||\n"), ["a,b;1,"]);
        assert_eq!(show("---\ntitle: x\n---\nhi"), ["code true true \"title: x\"", "hi"]);
        assert_eq!(show("```rs\nlet a;\n\nb\n```"), ["code true true \"let a;\\n\\nb\""]);
        assert_eq!(show("a<!-- no --> b\n\n<!-- no -->\n\n<p>x</p>\n\n![me](a.png)"), ["a b", "<p>x</p>", "[Picture: me]"]);
        assert!(show("").is_empty());
    }

    #[test]
    fn keeps_lists_in_order() {
        assert_eq!(show("3. a\n4. b\n   - c\n\n     more\n5. d"), ["  3. a", "  4. b", "    • c", "    more", "  5. d"]);
        assert_eq!(show("- [x] done\n- [ ] not\n-\n- `x`"), ["  ☑ done", "  ☐ not", "  •  ", "  • x"]);
        assert_eq!(show("- a\n\n  ```\n  c\n  ```"), ["  • a", "  code true true \"c\""]);
    }

    #[test]
    fn styles_cover_the_text_exactly() {
        for text in ["a **b *c* `d`** ~~e~~ [f **g**](h.md) é", "[a](b) [c](d)", "**x**", "# [`a`](b) c"] {
            for b in parse(text) {
                let (Kind::Text(r) | Kind::Heading(_, r)) = b.kind else { panic!() };
                let mut at = 0;
                for (range, _) in &r.styles {
                    assert_eq!(range.start, at, "{text}");
                    at = range.end;
                }
                assert_eq!(at, r.text.len(), "{text}");
                assert!(r.links.iter().all(|(l, _)| r.text.get(l.clone()).is_some()), "{text}");
            }
        }
        let Kind::Text(r) = &parse("see [f **g**](h.md)!")[0].kind else { panic!() };
        assert_eq!(r.links, vec![(4..7, "h.md".to_string())]);
    }

    #[test]
    fn draws_only_so_many_levels() {
        let deepest = |text: String| parse(&text).iter().map(|b| (b.quotes, b.depth)).max().unwrap();
        assert_eq!(deepest(format!("{} x", ">".repeat(3000))), (QUOTES, 0));
        assert_eq!(deepest((0..60).map(|n| format!("{}- x\n", "  ".repeat(n))).collect()), (0, DEPTH));
    }

    #[test]
    fn long_lines_and_tables_are_many_blocks() {
        // No block is more than a screen or so, and nothing is lost.
        let line = "é".repeat(100_000);
        let mut all = String::new();
        for b in plain(&line) {
            let Kind::Code(t, ..) = b.kind else { panic!() };
            assert!(t.len() <= CODE_BYTES + CODE_LINES && t.lines().all(|l| l.len() <= LINE), "{}", t.len());
            all.push_str(&t.replace('\n', ""));
        }
        assert_eq!(all, line);

        let text = "some **bold** and [a link](x.md) ".repeat(3000);
        let blocks = parse(&text);
        let mut all = String::new();
        let mut links = 0;
        for b in &blocks {
            let Kind::Text(r) = &b.kind else { panic!() };
            assert!(r.text.len() <= TEXT_BYTES);
            assert_eq!(r.styles.iter().fold(0, |at, (s, _)| if s.start == at { s.end } else { panic!("{s:?} after {at}") }), r.text.len());
            assert!(r.links.iter().all(|(l, _)| "a link".contains(&r.text[l.clone()])));
            links += r.links.iter().map(|(l, _)| l.len()).sum::<usize>();
            all.push_str(&r.text);
        }
        assert_eq!((all.trim_end(), links), ("some bold and a link ".repeat(3000).trim_end(), 3000 * "a link".len()));
        assert_eq!(parse(&format!("- {}", "x ".repeat(5000))).iter().filter(|b| b.marker.is_some()).count(), 1);

        let table = parse(&format!("|a|b|\n|-|-|\n{}|{}|y|\n", "|1|2|\n".repeat(100), "x".repeat(5000)));
        let parts: Vec<&Rows> = table.iter().map(|b| if let Kind::Table(t) = &b.kind { t } else { panic!() }).collect();
        assert_eq!(parts.iter().map(|t| (t.rows.len(), t.first, t.last)).collect::<Vec<_>>(), [(40, true, false), (40, false, false), (22, false, true)]);
        assert!(parts.iter().all(|t| t.widths == parts[0].widths));
        assert_eq!(parts[2].rows[21][0].text, format!("{}…", "x".repeat(CELL)));
        let wide = parse(&format!("|{}\n|{}\n", "a|".repeat(300), "-|".repeat(300)));
        assert!(matches!(&wide[0].kind, Kind::Table(t) if t.rows[0].len() == COLUMNS));
    }

    #[test]
    fn a_link_says_where_it_goes() {
        let hidden = |text: &str| {
            let Kind::Text(r) = &parse(text)[0].kind else { panic!() };
            r.hidden()
        };
        assert_eq!(hidden("see [https://bank.com](https://evil.com)"), [(4..20, "https://evil.com".into())]);
        assert_eq!(hidden("[https://x.dev](https://x.dev) <https://x.dev>"), []);
    }

    #[test]
    fn a_long_file_is_many_blocks() {
        let blocks = plain(&"x\n".repeat(CODE_LINES * 2 + 1));
        let ends: Vec<_> = blocks.iter().map(|b| if let Kind::Code(t, first, last) = &b.kind { (t.lines().count(), *first, *last) } else { panic!() }).collect();
        assert_eq!(ends, [(CODE_LINES, true, false), (CODE_LINES, false, false), (1, false, true)]);
        assert_eq!(plain("").len(), 1);
    }
}
