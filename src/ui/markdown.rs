//! Markdown as the files panel shows it: parsed once into a flat list of
//! blocks (so a long file is drawn only where it's looked at), each drawn on
//! its own. Pictures are named, not loaded; HTML is shown as it's written.

use std::ops::Range;
use std::rc::Rc;

use gpui::{AnyElement, App, FontStyle, FontWeight, Hsla, InteractiveText, SharedString, StrikethroughStyle, StyledText, TextRun, UnderlineStyle, Window, div, prelude::*, px};
use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};

use super::kit::corner;
use super::theme::{ActiveTheme, mono_font};

/// Lines of code drawn as one block: a longer one is several, joined.
const CODE_LINES: usize = 80;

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
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Heading(u8, Rich),
    Text(Rich),
    /// Some lines of code; whether they're its first and its last.
    Code(String, bool, bool),
    /// The head's cells, then each row's.
    Table(Vec<Vec<Rich>>),
    Rule,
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
    let lines: Vec<&str> = text.trim_end_matches('\n').split('\n').collect();
    let count = lines.len().div_ceil(CODE_LINES);
    for (i, part) in lines.chunks(CODE_LINES).enumerate() {
        out.push(Block { depth, marker: None, quotes, kind: Kind::Code(part.join("\n"), i == 0, i + 1 == count) });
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
        out.push(Block { depth, marker: marker.take(), quotes, kind: Kind::Text(done) });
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
                    out.push(Block { depth: lists.len(), marker: marker.take(), quotes, kind: Kind::Heading(level, std::mem::take(&mut rich)) });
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
                    if let Some(row) = table.as_mut().and_then(|t| t.last_mut()) {
                        row.push(std::mem::take(&mut rich));
                    }
                }
                TagEnd::Table => {
                    if let Some(rows) = table.take() {
                        out.push(Block { depth: lists.len(), marker: None, quotes, kind: Kind::Table(rows) });
                    }
                }
                _ => {}
            },
        }
    }
    text_done(&mut rich, &mut marker, lists.len(), quotes, &mut out);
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
    InteractiveText::new(id, text).on_click(ranges, move |i, window, cx| on_link(&addresses[i], window, cx)).into_any_element()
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
        Kind::Table(rows) => {
            let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
            // Short columns whole; the rest of the room to the long ones, by their longest text.
            let widths: Vec<f32> = (0..columns).map(|c| rows.iter().filter_map(|r| r.get(c)).map(|r| r.text.chars().count()).max().unwrap_or(0).clamp(2, 60) as f32).collect();
            div()
                .w_full()
                .flex()
                .flex_col()
                .border_1()
                .border_color(theme.border)
                .rounded(corner(6.))
                .overflow_hidden()
                .text_size(px(12.5))
                .children(rows.iter().enumerate().map(|(n, row)| {
                    div()
                        .flex()
                        .w_full()
                        .when(n == 0, |d| d.bg(theme.element))
                        .when(n > 0, |d| d.border_t_1().border_color(theme.border_variant))
                        .children(widths.iter().enumerate().map(|(c, w)| {
                            let mut d = div().flex_basis(px(w.min(14.) * 7.8 + 20.)).flex_shrink().min_w(px(0.));
                            d.style().flex_grow = Some((w - 14.).max(0.01));
                            d
                                .px(px(9.))
                                .py(px(5.))
                                .when(c > 0, |d| d.border_l_1().border_color(theme.border_variant))
                                .children(row.get(c).map(|r| rich(("md-cell", ix * 1_000_000 + n * 100 + c), r, n == 0, theme.text, on_link, window, cx)))
                        }))
                }))
                .into_any_element()
        }
    };
    let joined = matches!(&b.kind, Kind::Code(_, false, _));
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
                    Kind::Table(rows) => rows.iter().map(|r| r.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(",")).collect::<Vec<_>>().join(";"),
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
    fn a_long_file_is_many_blocks() {
        let blocks = plain(&"x\n".repeat(CODE_LINES * 2 + 1));
        let ends: Vec<_> = blocks.iter().map(|b| if let Kind::Code(t, first, last) = &b.kind { (t.lines().count(), *first, *last) } else { panic!() }).collect();
        assert_eq!(ends, [(CODE_LINES, true, false), (CODE_LINES, false, false), (1, false, true)]);
        assert_eq!(plain("").len(), 1);
    }
}
