//! Identify a streaming document's tail without building its blocks.

use std::cell::{Cell, RefCell};

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};

use super::super::{Block, Dialect, Event, Options, Tag, TagEnd, interrupt, stream};
use super::{MAX_TABLE_COLUMNS, ParsedDoc, Scope, Tail, parse_doc_tail, parser_ext};

/// Nesting ceiling below `MAX_ELEMENT_DEPTH` (511) and `MAX_UNGUARDED_LAYOUT_DEPTH` (770) where
/// [`probe_doc_tail`] cannot hit quote/list flattening; deeper inputs fall back to [`parse_doc_tail`].
const PROBE_FAST_DEPTH_CAP: usize = 250;
const ACTIVE_TRIM_CAP: usize = 32;
const MAX_RETAINED_CAP: usize = 128;

#[derive(Clone, Copy)]
enum ProbeFrame { Other, Item, Table(u16, u16, u16) }
#[derive(Clone, Copy)]
enum ProbeInline { Para, Heading, Cell }
#[derive(Clone, Copy)]
enum RootLast { Other, Para, Table(usize) }

#[derive(Default)]
struct ProbeScratch { stack: Vec<ProbeFrame>, image_dests: Vec<bool> }

rune_core::tls::thread_local! {
    static PROBE_SCRATCH: RefCell<Option<ProbeScratch>> = const { RefCell::new(None) };
    static PROBE_REST_EPOCH: Cell<u64> = const { Cell::new(0) };
    static PROBE_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn clear_and_cap_scratch(s: &mut ProbeScratch, max_cap: usize) -> bool {
    let ks = stream::clear_and_cap_vec(&mut s.stack, max_cap);
    let ki = stream::clear_and_cap_vec(&mut s.image_dests, max_cap);
    ks || ki
}

#[inline]
fn take_scratch() -> Option<ProbeScratch> {
    PROBE_SCRATCH.try_with(|c| c.try_borrow_mut().ok().and_then(|mut s| s.take())).ok().flatten()
}

#[inline]
fn bump_rest_epoch() -> Option<u64> {
    PROBE_REST_EPOCH.try_with(|e| { let n = e.get().wrapping_add(1); e.set(n); n }).ok()
}

fn park_scratch(scratch: ProbeScratch, expected_epoch: u64) {
    let stale = expected_epoch.wrapping_add(1);
    let mut incoming = Some(scratch);
    PROBE_SCRATCH
        .try_with(|cell| {
            if let Ok(mut slot) = cell.try_borrow_mut()
                && slot.is_none()
                && PROBE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) == expected_epoch
            {
                *slot = incoming.take();
            }
        })
        .ok();
    drop(incoming);
}

fn trim_probe_scratch() {
    let epoch = bump_rest_epoch();
    let Some(mut scratch) = take_scratch() else { return };
    let Some(epoch) = epoch else { drop(scratch); return };
    if clear_and_cap_scratch(&mut scratch, ACTIVE_TRIM_CAP) {
        park_scratch(scratch, epoch);
    }
}

fn release_probe_scratch() {
    bump_rest_epoch();
    let evicted = take_scratch();
    drop(evicted);
}

#[cold]
#[inline(never)]
fn register_hooks() {
    register_thread_trim_hook(trim_probe_scratch);
    register_thread_rest_hook(release_probe_scratch);
}

struct ProbeScratchGuard { scratch: ProbeScratch, rest_epoch: u64 }

impl Drop for ProbeScratchGuard {
    fn drop(&mut self) {
        if std::thread::panicking() { return; }
        let stale = self.rest_epoch.wrapping_add(1);
        if PROBE_REST_EPOCH.try_with(Cell::get).unwrap_or(stale) != self.rest_epoch { return; }
        let mut scratch = std::mem::take(&mut self.scratch);
        if clear_and_cap_scratch(&mut scratch, MAX_RETAINED_CAP) {
            park_scratch(scratch, self.rest_epoch);
        }
    }
}

fn with_probe_scratch<R>(f: impl FnOnce(&mut ProbeScratch) -> R) -> R {
    if !PROBE_HOOKS_REGISTERED.try_with(|flag| flag.replace(true)).unwrap_or(true) {
        register_hooks();
    }
    let rest_epoch = PROBE_REST_EPOCH.try_with(Cell::get).unwrap_or(0);
    let mut scratch = take_scratch().unwrap_or_default();
    scratch.stack.clear();
    scratch.image_dests.clear();
    let mut guard = ProbeScratchGuard { scratch, rest_epoch };
    let out = f(&mut guard.scratch);
    drop(guard);
    out
}

struct Probe<'a> {
    stack: &'a mut Vec<ProbeFrame>,
    inline: Option<(ProbeInline, bool, u32)>,
    image_dests: &'a mut Vec<bool>,
    root_last: RootLast,
    in_code: bool,
}

impl Probe<'_> {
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
    if super::super::renderers::may_have_inline_math(src)
        || (dialect.details && src.contains('<'))
        || (dialect.footnotes && super::footnote::may_have_footnote_def(src))
    {
        return fallback_probe_doc_tail(src, dialect);
    }
    let mut opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    if dialect.alerts { opts |= Options::ENABLE_ALERTS; }
    let parser = parser_ext(src, opts);
    let has_ref_def = parser.reference_definitions().iter().next().is_some();
    let probed = with_probe_scratch(|scratch| {
        let mut p = Probe {
            stack: &mut scratch.stack, inline: None, image_dests: &mut scratch.image_dests, root_last: RootLast::Other, in_code: false,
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
                Event::InlineHtml(ref t) if dialect.html_breaks && super::text::is_html_break(t) => {}
                Event::InlineHtml(t) | Event::Html(t) if dialect.html_as_text => p.mark_non_ws(&t),
                Event::Code(_) if p.stack.is_empty() => p.ensure_inline().1 = true,
                Event::Rule => { p.flush(); if p.stack.is_empty() { p.root_last = RootLast::Other; } }
                _ => {}
            }
            if p.stack.len() >= PROBE_FAST_DEPTH_CAP {
                return None;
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
        Some((tail, cols))
    });
    match probed {
        Some((tail, cols)) => (tail, has_ref_def, cols, None),
        None => fallback_probe_doc_tail(src, dialect),
    }
}
