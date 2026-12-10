//! Identify a streaming document's tail without building its blocks.

use super::super::{Block, Dialect, Event, Options, Parser, Tag, TagEnd, interrupt, stream};
use super::{MAX_TABLE_COLUMNS, ParsedDoc, Scope, Tail, parse_doc_tail};

/// Nesting ceiling below `MAX_ELEMENT_DEPTH` (511) and `MAX_UNGUARDED_LAYOUT_DEPTH` (770) where
/// [`probe_doc_tail`] cannot hit quote/list flattening; deeper inputs fall back to [`parse_doc_tail`].
const PROBE_FAST_DEPTH_CAP: usize = 250;

#[derive(Clone, Copy)]
enum ProbeFrame { Other, Item, Table(u16, u16, u16) }
#[derive(Clone, Copy)]
enum ProbeInline { Para, Heading, Cell }
#[derive(Clone, Copy)]
enum RootLast { Other, Para, Table(usize) }

struct Probe {
    stack: Vec<ProbeFrame>,
    inline: Option<(ProbeInline, bool, u32)>,
    image_dests: Vec<bool>,
    root_last: RootLast,
    in_code: bool,
}

impl Probe {
    fn flush(&mut self) {
        let Some((kind, non_ws, _)) = self.inline.take() else { return };
        self.image_dests.clear();
        match kind {
            ProbeInline::Cell => {
                if let Some(ProbeFrame::Table(_, _, c)) = self.stack.last_mut()
                    && (*c as usize) < MAX_TABLE_COLUMNS
                {
                    *c += 1;
                }
            }
            ProbeInline::Para if non_ws && self.stack.is_empty() => self.root_last = RootLast::Para,
            ProbeInline::Heading if non_ws && self.stack.is_empty() => self.root_last = RootLast::Other,
            _ => {}
        }
    }
    fn begin(&mut self, kind: ProbeInline) { self.flush(); self.inline = Some((kind, false, 0)); }
    fn pop(&mut self) {
        self.flush();
        if let Some(frame) = self.stack.pop() && self.stack.is_empty() {
            match frame {
                ProbeFrame::Table(a, h, _) => self.root_last = RootLast::Table(a.max(h) as usize),
                ProbeFrame::Other => self.root_last = RootLast::Other,
                ProbeFrame::Item => {}
            }
        }
    }
    fn pop_item(&mut self) { if matches!(self.stack.last(), Some(ProbeFrame::Item)) { self.pop(); } }
    fn push_frame(&mut self, frame: ProbeFrame) { self.flush(); self.stack.push(frame); }
    fn ensure_inline(&mut self) -> &mut (ProbeInline, bool, u32) {
        self.inline.get_or_insert((ProbeInline::Para, false, 0))
    }
    fn mark_non_ws(&mut self, s: &str) {
        if !self.in_code && self.stack.is_empty() {
            let inl = self.ensure_inline();
            if !inl.1 && s.chars().any(|c| !c.is_whitespace()) { inl.1 = true; }
        }
    }
    fn cell_full(&self) -> bool {
        matches!(self.stack.last(), Some(ProbeFrame::Table(_, _, c)) if *c as usize >= MAX_TABLE_COLUMNS)
    }
}

fn fallback_probe_doc_tail(src: &str, dialect: Dialect) -> (Tail, bool, usize, Option<ParsedDoc>) {
    let (doc, tail, has_ref_def) = parse_doc_tail(src, dialect);
    let cols = match doc.0.last() { Some(Block::Table(t)) => t.align.len().max(t.head.len()), _ => 0 };
    (tail, has_ref_def, cols, Some(doc))
}

/// Zero-AST event walk returning `(tail, has_ref_def, last_table_cols, fallback_doc)` matching
/// [`parse_doc_tail`] without building `Block`s, `String`s, or `SpanMap`s; returns `Some(doc)`
/// only when a fallback full parse ran (math or deep nesting) so callers reuse it without reparsing.
pub(in crate::markdown) fn probe_doc_tail(src: &str, dialect: Dialect) -> (Tail, bool, usize, Option<ParsedDoc>) {
    #[cfg(feature = "math")]
    if crate::math::may_have_inline_math(src) { return fallback_probe_doc_tail(src, dialect); }
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(src, opts);
    let has_ref_def = parser.reference_definitions().iter().next().is_some();
    let mut p = Probe {
        stack: Vec::new(), inline: None, image_dests: Vec::new(), root_last: RootLast::Other, in_code: false,
    };
    let (mut last_root_para_start, mut tail, mut skip_cell) = (None, Tail::None, false);
    for (ev, range) in interrupt::list_interrupts(src, parser.into_offset_iter()) {
        if skip_cell {
            match ev {
                Event::End(TagEnd::TableCell) => { skip_cell = false; continue; }
                Event::End(TagEnd::TableHead | TagEnd::TableRow | TagEnd::Table) => skip_cell = false,
                _ => continue,
            }
        }
        tail = match &ev {
            Event::Start(Tag::Paragraph | Tag::Item) => Tail::Inline(range.start, Scope::Para),
            Event::Start(Tag::Heading { .. }) => Tail::Inline(range.start, Scope::Line),
            Event::Start(Tag::TableCell) if !range.is_empty() && !p.cell_full() => Tail::Inline(range.start, Scope::Cell),
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => Tail::Code,
            Event::Start(Tag::Table(_)) | Event::Rule => Tail::None,
            _ => tail,
        };
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    if p.stack.is_empty() { last_root_para_start = Some(range.start); }
                    p.begin(ProbeInline::Para);
                }
                Tag::Heading { .. } => p.begin(ProbeInline::Heading),
                Tag::CodeBlock(_) => { p.flush(); p.in_code = true; }
                Tag::BlockQuote(_) | Tag::List(_) => p.push_frame(ProbeFrame::Other),
                Tag::Item => { p.pop_item(); p.push_frame(ProbeFrame::Item); }
                Tag::Table(aligns) => p.push_frame(ProbeFrame::Table(aligns.len().min(MAX_TABLE_COLUMNS) as u16, 0, 0)),
                Tag::TableCell if p.cell_full() => { p.flush(); skip_cell = true; }
                Tag::TableCell => p.begin(ProbeInline::Cell),
                Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } if p.stack.is_empty() => {
                    p.ensure_inline().2 += 1;
                }
                Tag::Image { dest_url, .. } if p.stack.is_empty() => {
                    p.ensure_inline();
                    p.image_dests.push(!dest_url.is_empty());
                }
                Tag::HtmlBlock if dialect.html_as_text => p.begin(ProbeInline::Para),
                Tag::HtmlBlock if p.stack.is_empty() && !p.in_code => p.flush(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell => p.flush(),
                TagEnd::HtmlBlock if dialect.html_as_text => p.flush(),
                TagEnd::CodeBlock if p.in_code => { p.in_code = false; if p.stack.is_empty() { p.root_last = RootLast::Other; } }
                TagEnd::TableHead => {
                    p.flush();
                    if let Some(ProbeFrame::Table(_, h, c)) = p.stack.last_mut() { *h = *c; *c = 0; }
                }
                TagEnd::TableRow => {
                    p.flush();
                    if let Some(ProbeFrame::Table(_, _, c)) = p.stack.last_mut() { *c = 0; }
                }
                TagEnd::Item => { p.flush(); p.pop_item(); }
                TagEnd::List(_) => { p.pop_item(); p.pop(); }
                TagEnd::BlockQuote(_) | TagEnd::Table => p.pop(),
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link if p.stack.is_empty() => {
                    let d = &mut p.ensure_inline().2;
                    *d = d.saturating_sub(1);
                }
                TagEnd::Image if p.stack.is_empty() => if let Some(non_empty) = p.image_dests.pop() {
                    p.ensure_inline();
                    if non_empty && matches!(p.inline, Some((ProbeInline::Para, _, 0))) {
                        p.flush();
                        p.root_last = RootLast::Other;
                        p.inline = Some((ProbeInline::Para, false, 0));
                    }
                },
                _ => {}
            },
            Event::Text(t) => p.mark_non_ws(&t),
            Event::InlineHtml(t) | Event::Html(t) if dialect.html_as_text => p.mark_non_ws(&t),
            Event::Code(_) if p.stack.is_empty() => p.ensure_inline().1 = true,
            Event::Rule => { p.flush(); if p.stack.is_empty() { p.root_last = RootLast::Other; } }
            _ => {}
        }
        if p.stack.len() >= PROBE_FAST_DEPTH_CAP {
            return fallback_probe_doc_tail(src, dialect);
        }
    }
    p.flush();
    if p.in_code && p.stack.is_empty() { p.root_last = RootLast::Other; }
    while !p.stack.is_empty() { p.pop(); }
    let cols = match p.root_last {
        RootLast::Table(c) => c,
        RootLast::Para => last_root_para_start.map_or(0, |s| stream::pending_table_cols(&src[s..])),
        RootLast::Other => 0,
    };
    (tail, has_ref_def, cols, None)
}
