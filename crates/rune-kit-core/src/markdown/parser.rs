//! Markdown source to blocks: the pulldown-cmark event walk, code spans, GFM tables, and the
//! maps from source bytes to rendered text.

use super::*;

mod builder;
mod map;
#[cfg(feature = "math")]
mod math;
mod table;
mod text;

use builder::{
    Builder, Container, Fence, InlineKind, ListSlot, MAX_ELEMENT_DEPTH, MAX_FLATTENED_TAIL_ITEMS, QuoteSlot,
    TableContainer, close, open,
};
use map::{code_span_content_range, map_code_span};
use table::pending_table;
use text::{push_html_text, push_inline_html, push_plain_inline_text, should_break_before_code};

pub(super) use builder::{MAX_TABLE_COLUMNS, build_deep_tail, line_indent_cols};
pub(super) use map::{BlockMap, SpanMap};
#[cfg(test)]
pub(super) use map::SpanMapEntry;
#[cfg(test)]
pub(in crate::markdown) use text::{backward_scan_steps, reset_backward_scan_steps};

/// What the source ends inside, from the last block-level start the walk met.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tail {
    None,
    /// A code or HTML block: its text is literal.
    Code,
    /// Inline text from this source byte on (a paragraph, a tight list item, a heading or a
    /// table cell).
    Inline(usize, Scope),
}

/// How far an inline run can reach.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Scope {
    /// Across lines, until a blank one.
    Para,
    /// To the end of its line (a heading).
    Line,
    /// To the next `|` or the end of its line.
    Cell,
}

pub(super) type ParsedDoc = (Vec<Block>, Vec<Source>, Vec<Option<(TaskState, usize)>>, Vec<Cut>, Vec<usize>, Vec<BlockMap>);

/// Where a top-level block starts: the start of its first line, and how many top-level blocks,
/// [`Source`]s and list items come before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cut {
    pub(super) at: usize,
    pub(super) blocks: usize,
    pub(super) sources: usize,
    pub(super) tasks: usize,
}

/// What colours a [`Block::Code`] and which lines of a [`Block::Mermaid`] draw, one per block in
/// document order (the order the renderer meets them). Kept beside the blocks so `Block` keeps
/// its shape.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Source {
    /// The fence's language as written (its info string's first word), if it names one.
    pub(super) lang: Option<Rc<str>>,
    /// The code's length, to check this belongs to the block it is matched with.
    pub(super) len: usize,
    /// How many leading bytes get colour: all of them, or while an unclosed fence streams in,
    /// the complete lines (the line still arriving draws plain until its newline). A diagram
    /// draws from these lines alone.
    pub(super) coloured: usize,
    /// The fence's closing line hasn't arrived.
    pub(super) open: bool,
}

pub(super) const PAD: &str = "\u{202f}\u{202f}";
/// Inline code's padding before it, ending in a left-to-right isolate (LRI), and after it,
/// starting with its end (PDI): `markdown.css` sets `:not(pre) > code { direction: ltr;
/// unicode-bidi: isolate }`, so code reads left to right and moves as one inside Arabic text.
pub(super) const OPEN: &str = "\u{202f}\u{202f}\u{2066}";
pub(super) const CLOSE: &str = "\u{2069}\u{202f}\u{202f}";
/// `OPEN`/`CLOSE` with a leading or trailing zero-width break opportunity (`U+200B`) when the
/// adjacent character allows a line break that `U+202F` (`GL`) would otherwise suppress.
pub(super) const BREAK_OPEN: &str = "\u{200b}\u{202f}\u{202f}\u{2066}";
pub(super) const BREAK_CLOSE: &str = "\u{2069}\u{202f}\u{202f}\u{200b}";
/// Inside a link, inline code keeps its directional isolate without pill padding (`a code { padding: 0 }`).
pub(super) const LINK_OPEN: &str = "\u{2066}";
pub(super) const LINK_CLOSE: &str = "\u{2069}";

/// `text` without inline code's padding, isolates, and outer break opportunities, borrowing
/// directly when no inline-code isolate markers are present.
pub(super) fn unpadded_cow(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii() || (!text.contains('\u{2066}') && !text.contains('\u{2069}')) {
        return std::borrow::Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copy_start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let Some(rel) = bytes[i..].iter().position(|&b| b == 0xE2) else {
            break;
        };
        i += rel;
        let rest = &text[i..];
        let skip = if rest.starts_with(BREAK_OPEN) {
            BREAK_OPEN.len()
        } else if rest.starts_with(BREAK_CLOSE) {
            BREAK_CLOSE.len()
        } else if rest.starts_with(OPEN) {
            OPEN.len()
        } else if rest.starts_with(CLOSE) {
            CLOSE.len()
        } else if rest.starts_with(LINK_OPEN) {
            LINK_OPEN.len()
        } else if rest.starts_with(LINK_CLOSE) {
            LINK_CLOSE.len()
        } else {
            i += 1;
            continue;
        };
        out.push_str(&text[copy_start..i]);
        i += skip;
        copy_start = i;
    }
    out.push_str(&text[copy_start..]);
    std::borrow::Cow::Owned(out)
}

/// `text` without inline code's padding, isolates, and outer break opportunities.
#[cfg(test)]
pub(super) fn unpadded(text: &str) -> String {
    unpadded_cow(text).into_owned()
}

/// Parses `src` into blocks. Unclosed constructs are closed at the end of input.
pub fn parse(src: &str) -> Vec<Block> {
    parse_doc(src, true).0
}

/// Parses `src` into blocks under `dialect` (see [`Dialect`]).
pub fn parse_with(src: &str, dialect: Dialect) -> Vec<Block> {
    parse_doc_with(src, dialect).0
}

pub(super) fn parse_doc(src: &str, autolink: bool) -> ParsedDoc {
    parse_doc_with(src, Dialect { autolink, ..Dialect::default() })
}

pub(super) fn parse_doc_with(src: &str, dialect: Dialect) -> ParsedDoc {
    parse_doc_tail(src, dialect).0
}

/// [`parse_doc_with`], plus whether `pulldown-cmark` registered any link reference definition
/// and a `None` streaming patch offset (non-streaming parses never patch the tail).
pub(super) fn parse_doc_with_refs(src: &str, dialect: Dialect) -> (ParsedDoc, bool, Option<usize>) {
    let (doc, _, has_ref_def) = parse_doc_tail(src, dialect);
    (doc, has_ref_def, None)
}

enum SkipMode {
    SiblingLists { start: usize, open: usize },
    ExtraQuotes { start: usize, open: usize },
}

impl SkipMode {
    /// The source offset the skipped region began at.
    fn start(&self) -> usize {
        match self {
            SkipMode::SiblingLists { start, .. } | SkipMode::ExtraQuotes { start, .. } => *start,
        }
    }

    /// Counts a matching open or close; true once the region's outermost container closed.
    fn advance(&mut self, event: &Event) -> bool {
        match (self, event) {
            (SkipMode::SiblingLists { open, .. }, Event::Start(Tag::List(_)))
            | (SkipMode::ExtraQuotes { open, .. }, Event::Start(Tag::BlockQuote(_))) => {
                *open += 1;
                false
            }
            (SkipMode::SiblingLists { open, .. }, Event::End(TagEnd::List(_)))
            | (SkipMode::ExtraQuotes { open, .. }, Event::End(TagEnd::BlockQuote(_))) => {
                *open = open.saturating_sub(1);
                *open == 0
            }
            _ => false,
        }
    }
}

/// [`parse_doc_with`], what the source ends inside, and whether `pulldown-cmark` registered any
/// link reference definition.
pub(super) fn parse_doc_tail(src: &str, dialect: Dialect) -> (ParsedDoc, Tail, bool) {
    #[cfg(test)]
    PARSED_BYTES.with(|n| n.set(n.get() + src.len()));
    parse_doc_tail_inner(src, dialect)
}

fn parse_doc_tail_inner(src: &str, dialect: Dialect) -> (ParsedDoc, Tail, bool) {
    let mut b = Builder::new(dialect.autolink);
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    #[cfg(feature = "math")]
    let (parse_src, mut math) = math::Math::prepare(src, opts, dialect.math_allow_suffix);
    #[cfg(feature = "math")]
    let parse_src: &str = &parse_src;
    #[cfg(not(feature = "math"))]
    let parse_src = src;
    let parser = Parser::new_ext(parse_src, opts);
    let has_ref_def = parser.reference_definitions().iter().next().is_some();
    let mut events = super::interrupt::list_interrupts(parse_src, parser.into_offset_iter());
    let mut skip: Option<SkipMode> = None;
    while let Some((ev, range)) = events.next() {
        if let Some(mode) = &mut skip {
            if mode.advance(&ev) {
                let cs = mode.start();
                skip = None;
                b.past_bound_items = 0;
                b.tail = Tail::None;
                b.emit_deep_tail(src, cs..range.end);
            }
            continue;
        }
        if b.skip_cell {
            match ev {
                Event::End(TagEnd::TableCell) => {
                    b.skip_cell = false;
                    continue;
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow | TagEnd::Table) => {
                    b.skip_cell = false;
                }
                _ => continue,
            }
        }
        let starts_block = matches!(
            ev,
            Event::Start(
                Tag::Paragraph | Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::BlockQuote(_) | Tag::List(_) | Tag::Table(_) | Tag::HtmlBlock
            ) | Event::Rule
        );
        if starts_block && b.stack.len() == 1 && b.code.is_none() {
            b.past_bound_items = 0;
            b.flush_inline();
            let at = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
            b.root_start = at;
            #[cfg(feature = "math")]
            let hold_cut = math.holds_cut(at);
            #[cfg(not(feature = "math"))]
            let hold_cut = false;
            if !events.made() && !hold_cut {
                b.cuts.push(Cut { at, blocks: b.stack[0].1.len(), sources: b.sources.len(), tasks: b.tasks.len() });
            }
        }
        if (matches!(
            &ev,
            Event::Start(Tag::Paragraph | Tag::Heading { .. } | Tag::CodeBlock(_) | Tag::Table(_))
        ) || (dialect.html_as_text && matches!(&ev, Event::Start(Tag::HtmlBlock))))
            && b.code.is_none()
            && let Some((q_idx, stack_len, list_slots_len)) = b.first_merged_quote()
        {
            let in_fresh_item = matches!(b.stack.last(), Some((Container::Item(_), blocks, _)) if blocks.is_empty())
                && b.inline.is_none();
            if !in_fresh_item {
                b.past_bound_items += 1;
                if b.past_bound_items > MAX_FLATTENED_TAIL_ITEMS {
                    let open = b.unwind_merged_quote(q_idx, stack_len, list_slots_len);
                    let cs = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
                    skip = Some(SkipMode::ExtraQuotes { start: cs, open });
                    b.tail = Tail::None;
                    continue;
                }
            }
        }
        b.tail = match &ev {
            Event::Start(Tag::Paragraph | Tag::Item) => Tail::Inline(range.start, Scope::Para),
            Event::Start(Tag::Heading { .. }) => Tail::Inline(range.start, Scope::Line),
            // A row short of cells is padded with empty ones after its last.
            Event::Start(Tag::TableCell)
                if !range.is_empty() && b.table().is_none_or(|(_, cells, ..)| cells.len() < MAX_TABLE_COLUMNS) =>
            {
                Tail::Inline(range.start, Scope::Cell)
            }
            Event::Start(Tag::CodeBlock(_) | Tag::HtmlBlock) => Tail::Code,
            Event::Start(Tag::Table(_)) | Event::Rule => Tail::None,
            _ => b.tail,
        };
        #[cfg(feature = "math")]
        if b.code.is_none() && math.claim(&mut b, src, &ev, &range) {
            continue;
        }
        match ev {
            Event::Start(tag) => match tag {
                Tag::Paragraph => {
                    b.flush_inline();
                    if b.stack.len() == 1 {
                        b.last_root_para = Some(range);
                    }
                    b.inline = Some((InlineKind::Para, Inline::default(), Vec::new(), SpanMap::default()));
                }
                Tag::Heading { level, .. } => {
                    b.flush_inline();
                    let l = match level {
                        HeadingLevel::H1 => 1,
                        HeadingLevel::H2 => 2,
                        HeadingLevel::H3 => 3,
                        HeadingLevel::H4 => 4,
                        HeadingLevel::H5 => 5,
                        HeadingLevel::H6 => 6,
                    };
                    b.inline = Some((InlineKind::Heading(l), Inline::default(), Vec::new(), SpanMap::default()));
                }
                Tag::CodeBlock(kind) => {
                    b.flush_inline();
                    let fence = match &kind {
                        CodeBlockKind::Fenced(info) => {
                            // `rust,ignore` and `ts title="a.ts"` name their language first.
                            let word = info.split(|c: char| c.is_whitespace() || c == ',').next().unwrap_or("");
                            let closed = fence_closed(&src[range]);
                            if word.eq_ignore_ascii_case("diff") || word.eq_ignore_ascii_case("patch") {
                                Fence::Diff(closed)
                            } else if word.eq_ignore_ascii_case("mermaid") {
                                Fence::Mermaid(closed)
                            } else {
                                Fence::Plain((!word.is_empty()).then(|| word.into()), closed)
                            }
                        }
                        CodeBlockKind::Indented => Fence::Plain(None, true),
                    };
                    b.code = Some((String::new(), fence, SpanMap::default()));
                }
                Tag::BlockQuote(_) => {
                    b.flush_inline();
                    if b.depth() + 2 <= MAX_ELEMENT_DEPTH && b.layout_fits(2) {
                        b.quote_slots.push(QuoteSlot::Nested);
                        b.stack.push((Container::Quote, Vec::new(), Vec::new()));
                    } else {
                        b.quote_slots.push(QuoteSlot::Merged { stack_len: b.stack.len(), list_slots_len: b.list_slots.len() });
                    }
                }
                Tag::List(start) => {
                    b.flush_inline();
                    if (b.depth() + 2 <= MAX_ELEMENT_DEPTH && b.layout_fits(3))
                        || !matches!(b.stack.last(), Some((Container::List { .. } | Container::Item(_), _, _)))
                    {
                        b.list_slots.push(ListSlot::Nested);
                        b.stack.push((
                            Container::List {
                                ordered: start.is_some(),
                                start: start.unwrap_or(0),
                                items: Vec::new(),
                                item_maps: Vec::new(),
                            },
                            Vec::new(),
                            Vec::new(),
                        ));
                    } else {
                        b.list_slots.push(ListSlot::SiblingItems);
                    }
                }
                Tag::Item => {
                    b.flush_inline();
                    if matches!(b.stack.last(), Some((Container::Item(_), _, _))) {
                        b.pop_container();
                    }
                    let merged_quote = b.first_merged_quote();
                    if merged_quote.is_some() || b.list_slots.contains(&ListSlot::SiblingItems) {
                        b.past_bound_items += 1;
                        if b.past_bound_items > MAX_FLATTENED_TAIL_ITEMS {
                            let cs = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
                            skip = Some(if let Some((q_idx, stack_len, list_slots_len)) = merged_quote {
                                let open = b.unwind_merged_quote(q_idx, stack_len, list_slots_len);
                                SkipMode::ExtraQuotes { start: cs, open }
                            } else {
                                let first_sib = b.list_slots.iter().position(|s| *s == ListSlot::SiblingItems).unwrap();
                                let open = b.list_slots.len() - first_sib;
                                b.list_slots.truncate(first_sib);
                                SkipMode::SiblingLists { start: cs, open }
                            });
                            b.tail = Tail::None;
                            continue;
                        }
                    }
                    let idx = b.tasks.len();
                    b.active = active_box(src, range.start).map(|(at, text_at)| (idx, at, text_at));
                    b.tasks.push(b.active.map(|(_, at, _)| (TaskState::Active, at)));
                    b.stack.push((Container::Item(idx), Vec::new(), Vec::new()));
                }
                Tag::Table(aligns) => {
                    b.flush_inline();
                    let align = aligns
                        .iter()
                        .take(MAX_TABLE_COLUMNS)
                        .map(|a| match a {
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::End,
                            Alignment::None | Alignment::Left => Align::Start,
                        })
                        .collect();
                    b.stack.push((
                        Container::Table(Box::new(TableContainer {
                            table: Table { align, ..Table::default() },
                            cells: Vec::new(),
                            head: Vec::new(),
                            rows: Vec::new(),
                            cell_maps: Vec::new(),
                        })),
                        Vec::new(),
                        Vec::new(),
                    ));
                }
                Tag::TableHead | Tag::TableRow => {
                    // A row is still arriving while its line has no newline yet.
                    let open = !src[range.start..].contains('\n');
                    if let Some((t, _, _, _, _)) = b.table() {
                        t.open = open;
                    }
                }
                Tag::TableCell => {
                    b.flush_inline();
                    if b.table().is_some_and(|(_, cells, ..)| cells.len() >= MAX_TABLE_COLUMNS) {
                        b.skip_cell = true;
                    } else {
                        b.inline = Some((InlineKind::Cell, Inline::default(), Vec::new(), SpanMap::default()));
                    }
                }
                Tag::Strong => open(&mut b, Style::Strong, None),
                Tag::Emphasis => open(&mut b, Style::Em, None),
                Tag::Strikethrough if b.active.is_some_and(|(_, at, end)| (at..end).contains(&range.start)) => b.skip_strike_end = true,
                Tag::Strikethrough => open(&mut b, Style::Strike, None),
                Tag::Link { dest_url, .. } => open(&mut b, Style::Link, Some(dest_url.into_string())),
                Tag::Image { dest_url, title, .. } => {
                    let start = b.inline().1.text.len();
                    b.image_starts.push(start);
                    b.image_dests.push((dest_url.into_string(), title.into_string()));
                }
                Tag::HtmlBlock if dialect.html_as_text => {
                    b.drop_active();
                    b.flush_inline();
                    b.inline = Some((InlineKind::Para, Inline::default(), Vec::new(), SpanMap::default()));
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell => b.flush_inline(),
                TagEnd::HtmlBlock if dialect.html_as_text => b.flush_inline(),
                TagEnd::CodeBlock => {
                    if let Some((text, fence, map)) = b.code.take() {
                        b.push_code(text, fence, map, false);
                    }
                }
                TagEnd::TableHead => {
                    b.flush_inline();
                    if let Some((t, cells, head, _, cell_maps)) = b.table() {
                        t.head = std::mem::take(cells);
                        *head = std::mem::take(cell_maps);
                    }
                }
                TagEnd::TableRow => {
                    b.flush_inline();
                    if let Some((t, cells, _, rows, cell_maps)) = b.table() {
                        t.rows.push(std::mem::take(cells));
                        rows.push(std::mem::take(cell_maps));
                    }
                }
                TagEnd::BlockQuote(_) => {
                    if matches!(b.quote_slots.pop(), Some(QuoteSlot::Nested)) {
                        b.pop_container();
                    } else {
                        b.flush_inline();
                        if b.first_merged_quote().is_none() && !b.list_slots.contains(&ListSlot::SiblingItems) {
                            b.past_bound_items = 0;
                        }
                    }
                }
                TagEnd::Item => {
                    b.drop_active();
                    b.flush_inline();
                    if matches!(b.stack.last(), Some((Container::Item(_), _, _))) {
                        b.pop_container();
                    }
                }
                TagEnd::List(_) => match b.list_slots.pop().unwrap_or(ListSlot::Nested) {
                    ListSlot::Nested => {
                        if matches!(b.stack.last(), Some((Container::Item(_), _, _))) {
                            b.pop_container();
                        }
                        b.pop_container();
                    }
                    ListSlot::SiblingItems => {
                        b.flush_inline();
                        if !b.list_slots.contains(&ListSlot::SiblingItems) && b.first_merged_quote().is_none() {
                            b.past_bound_items = 0;
                        }
                    }
                },
                TagEnd::Table => b.pop_container(),
                TagEnd::Strikethrough if b.skip_strike_end => b.skip_strike_end = false,
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link => close(&mut b),
                TagEnd::Image => {
                    if let Some(start) = b.image_starts.pop() {
                        let end = b.inline().1.text.len();
                        let (src, title) = b.image_dests.pop().unwrap_or_default();
                        if !b.lift_image(start, end, src, title) {
                            b.image_ranges.push((start, end));
                        }
                    }
                }
                _ => {}
            },
            Event::Text(t) => {
                // The `[~]` box is the item's marker, not its text.
                let (range, t) = match b.past_active(&range) {
                    None => continue,
                    Some(0) => (range, &*t),
                    Some(cut) => (range.start + cut..range.end, &t[cut..]),
                };
                if let Some((code, _, map)) = &mut b.code {
                    let start = code.len();
                    code.push_str(t);
                    map.push(range, start..code.len());
                } else {
                    push_plain_inline_text(&mut b, t, range);
                }
            }
            Event::InlineHtml(t) if dialect.html_as_text => {
                let (range, t) = match b.past_active(&range) {
                    None => continue,
                    Some(0) => (range, &*t),
                    Some(cut) => (range.start + cut..range.end, &t[cut..]),
                };
                if b.code.is_none() {
                    push_inline_html(&mut b, t, range, dialect.hard_breaks);
                }
            }
            Event::Html(t) if dialect.html_as_text => {
                if b.code.is_none() {
                    let inl = b.inline();
                    push_html_text(&mut inl.1.text, &mut inl.3, &t, range, '\n');
                }
            }
            Event::Code(t) => {
                let code_src = code_span_content_range(src, range, &t);
                let in_link = b.in_link();
                let (open, close) = if in_link { (LINK_OPEN, LINK_CLOSE) } else { (OPEN, CLOSE) };
                let inl = b.inline();
                let a = inl.1.text.len();
                if !in_link && inl.1.text.chars().next_back().is_some_and(|prev| should_break_before_code(prev, &t)) {
                    inl.1.text.push('\u{200b}');
                }
                inl.1.text.push_str(open);
                let start = inl.1.text.len();
                inl.1.text.push_str(&t);
                let end = inl.1.text.len();
                inl.1.text.push_str(close);
                push_span(&mut inl.1.spans, a, start, Style::CodePad);
                push_span(&mut inl.1.spans, start, end, Style::Code);
                push_span(&mut inl.1.spans, end, inl.1.text.len(), Style::CodePad);
                map_code_span(src, code_src, &t, start, &mut inl.3);
            }
            Event::SoftBreak if !dialect.hard_breaks => {
                let inl = b.inline();
                // The line after an image starts the paragraph that follows it.
                if inl.1.text.is_empty() {
                    continue;
                }
                let start = inl.1.text.len();
                inl.1.text.push(' ');
                inl.3.push(range, start..inl.1.text.len());
            }
            Event::HardBreak | Event::SoftBreak => {
                let inl = b.inline();
                // The line after an image starts the paragraph that follows it.
                if matches!(ev, Event::SoftBreak) && inl.1.text.is_empty() {
                    continue;
                }
                let start = inl.1.text.len();
                inl.1.text.push('\n');
                inl.3.push(range, start..inl.1.text.len());
            }
            Event::TaskListMarker(checked) => {
                if let Some((Container::Item(idx), _, _)) = b.stack.last() {
                    b.tasks[*idx] = Some((TaskState::from_checked(checked), range.start));
                }
            }
            Event::Rule => {
                b.flush_inline();
                b.push(Block::Rule, BlockMap::None);
            }
            _ => {}
        }
    }
    if let Some(SkipMode::SiblingLists { start, .. } | SkipMode::ExtraQuotes { start, .. }) = skip.take() {
        b.emit_deep_tail(src, start..src.len());
    }
    b.flush_inline();
    if let Some((text, fence, map)) = b.code.take() {
        b.push_code(text, fence, map, true);
    }
    // Unwind containers left open by a partial stream.
    while b.stack.len() > 1 {
        b.pop_container();
    }
    let last_para = b.last_root_para.take();
    let (_, mut blocks, mut maps) = b.stack.pop().unwrap();
    if let (Some(Block::Para(_)), Some(range)) = (blocks.last(), last_para)
        && let Some((t, map)) = pending_table(&src[range.start..], range.start, dialect)
    {
        *blocks.last_mut().unwrap() = Block::Table(t);
        *maps.last_mut().unwrap() = map;
    }
    ((blocks, b.sources, b.tasks, b.cuts, b.block_starts, maps), b.tail, has_ref_def)
}

/// Nesting ceiling below `MAX_ELEMENT_DEPTH` (511) and `MAX_UNGUARDED_LAYOUT_DEPTH` (770) where
/// [`probe_doc_tail`] cannot hit quote/list flattening; deeper inputs use [`parse_doc_tail_inner`].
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
            ProbeInline::Cell => if let Some(ProbeFrame::Table(_, _, c)) = self.stack.last_mut() && (*c as usize) < MAX_TABLE_COLUMNS { *c += 1; },
            ProbeInline::Para if non_ws && self.stack.is_empty() => self.root_last = RootLast::Para,
            ProbeInline::Heading if non_ws && self.stack.is_empty() => self.root_last = RootLast::Other,
            _ => {}
        }
    }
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
    fn push_frame(&mut self, frame: ProbeFrame) -> bool { self.flush(); self.stack.push(frame); self.stack.len() >= PROBE_FAST_DEPTH_CAP }
    fn mark_non_ws(&mut self, s: &str) {
        if !self.in_code && self.stack.is_empty() {
            let inl = self.inline.get_or_insert((ProbeInline::Para, false, 0));
            if !inl.1 && s.chars().any(|c| !c.is_whitespace()) { inl.1 = true; }
        }
    }
    fn cell_full(&self) -> bool { matches!(self.stack.last(), Some(ProbeFrame::Table(_, _, c)) if *c as usize >= MAX_TABLE_COLUMNS) }
}

/// Counts columns of a pending GFM table header at `src` without allocating cells or parsing
/// inline markup, matching [`pending_table`]'s column count (`0` when `src` is not a pending table).
fn pending_table_cols(src: &str) -> usize {
    let mut lines = src.trim_end().lines();
    let Some(head) = lines.next().map(str::trim) else { return 0 };
    let delim = lines.next().map(str::trim);
    if lines.next().is_some() || !head.starts_with('|')
        || delim.is_some_and(|d| !d.starts_with('|') || !d.bytes().all(|b| matches!(b, b'|' | b':' | b'-' | b' ')))
    { return 0; }
    let (inner, mut count, mut non_ws) = (&head[1..], 1usize, false);
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => { chars.next(); non_ws = true; }
            '|' if count > MAX_TABLE_COLUMNS => break,
            '|' => { count += 1; non_ws = false; }
            c if !c.is_whitespace() => non_ws = true,
            _ => {}
        }
    }
    if !non_ws && inner.trim_end().ends_with('|') { count -= 1; }
    let cols = count.min(MAX_TABLE_COLUMNS);
    if cols < 2 { 0 } else { cols }
}

fn fallback_probe_doc_tail(src: &str, dialect: Dialect) -> (Tail, bool, usize) {
    let (doc, tail, has_ref_def) = parse_doc_tail_inner(src, dialect);
    let cols = match doc.0.last() { Some(Block::Table(t)) => t.align.len().max(t.head.len()), _ => 0 };
    (tail, has_ref_def, cols)
}

/// Zero-AST event walk returning `(tail, has_ref_def, last_table_cols)` matching [`parse_doc_tail`]
/// without building `Block`s, `String`s, `SpanMap`s, or running autolink.
pub(super) fn probe_doc_tail(src: &str, dialect: Dialect) -> (Tail, bool, usize) {
    #[cfg(feature = "math")]
    if crate::math::may_have_inline_math(src) { return fallback_probe_doc_tail(src, dialect); }
    let opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    let parser = Parser::new_ext(src, opts);
    let has_ref_def = parser.reference_definitions().iter().next().is_some();
    let mut p = Probe { stack: Vec::new(), inline: None, image_dests: Vec::new(), root_last: RootLast::Other, in_code: false };
    let (mut last_root_para_start, mut tail, mut skip_cell) = (None, Tail::None, false);
    for (ev, range) in super::interrupt::list_interrupts(src, parser.into_offset_iter()) {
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
                Tag::Paragraph => { p.flush(); if p.stack.is_empty() { last_root_para_start = Some(range.start); } p.inline = Some((ProbeInline::Para, false, 0)); }
                Tag::Heading { .. } => { p.flush(); p.inline = Some((ProbeInline::Heading, false, 0)); }
                Tag::CodeBlock(_) => { p.flush(); p.in_code = true; }
                Tag::BlockQuote(_) | Tag::List(_) => if p.push_frame(ProbeFrame::Other) { return fallback_probe_doc_tail(src, dialect); },
                Tag::Item => {
                    if matches!(p.stack.last(), Some(ProbeFrame::Item)) { p.pop(); }
                    if p.push_frame(ProbeFrame::Item) { return fallback_probe_doc_tail(src, dialect); }
                }
                Tag::Table(aligns) => if p.push_frame(ProbeFrame::Table(aligns.len().min(MAX_TABLE_COLUMNS) as u16, 0, 0)) { return fallback_probe_doc_tail(src, dialect); },
                Tag::TableCell => { p.flush(); if p.cell_full() { skip_cell = true; } else { p.inline = Some((ProbeInline::Cell, false, 0)); } }
                Tag::Strong | Tag::Emphasis | Tag::Strikethrough | Tag::Link { .. } if p.stack.is_empty() => p.inline.get_or_insert((ProbeInline::Para, false, 0)).2 += 1,
                Tag::Image { dest_url, .. } if p.stack.is_empty() => { p.inline.get_or_insert((ProbeInline::Para, false, 0)); p.image_dests.push(!dest_url.is_empty()); }
                Tag::HtmlBlock if dialect.html_as_text => { p.flush(); p.inline = Some((ProbeInline::Para, false, 0)); }
                Tag::HtmlBlock if p.stack.is_empty() && !p.in_code => p.flush(),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell => p.flush(),
                TagEnd::HtmlBlock if dialect.html_as_text => p.flush(),
                TagEnd::CodeBlock if p.in_code => { p.in_code = false; if p.stack.is_empty() { p.root_last = RootLast::Other; } }
                TagEnd::TableHead => { p.flush(); if let Some(ProbeFrame::Table(_, h, c)) = p.stack.last_mut() { *h = *c; *c = 0; } }
                TagEnd::TableRow => { p.flush(); if let Some(ProbeFrame::Table(_, _, c)) = p.stack.last_mut() { *c = 0; } }
                TagEnd::Item => { p.flush(); if matches!(p.stack.last(), Some(ProbeFrame::Item)) { p.pop(); } }
                TagEnd::List(_) => { if matches!(p.stack.last(), Some(ProbeFrame::Item)) { p.pop(); } p.pop(); }
                TagEnd::BlockQuote(_) | TagEnd::Table => p.pop(),
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link if p.stack.is_empty() => {
                    let d = &mut p.inline.get_or_insert((ProbeInline::Para, false, 0)).2;
                    *d = d.saturating_sub(1);
                }
                TagEnd::Image if p.stack.is_empty() => if let Some(non_empty) = p.image_dests.pop() {
                    p.inline.get_or_insert((ProbeInline::Para, false, 0));
                    if non_empty && matches!(p.inline, Some((ProbeInline::Para, _, 0))) { p.flush(); p.root_last = RootLast::Other; p.inline = Some((ProbeInline::Para, false, 0)); }
                },
                _ => {}
            },
            Event::Text(t) => p.mark_non_ws(&t),
            Event::InlineHtml(t) | Event::Html(t) if dialect.html_as_text => p.mark_non_ws(&t),
            Event::Code(_) if p.stack.is_empty() => p.inline.get_or_insert((ProbeInline::Para, false, 0)).1 = true,
            Event::Rule => { p.flush(); if p.stack.is_empty() { p.root_last = RootLast::Other; } }
            _ => {}
        }
    }
    p.flush();
    if p.in_code && p.stack.is_empty() { p.root_last = RootLast::Other; }
    while !p.stack.is_empty() { p.pop(); }
    let cols = match p.root_last {
        RootLast::Table(c) => c,
        RootLast::Para => last_root_para_start.map_or(0, |s| pending_table_cols(&src[s..])),
        RootLast::Other => 0,
    };
    (tail, has_ref_def, cols)
}

#[cfg(test)]
thread_local! {
    pub(in crate::markdown) static PARSED_BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Whether a fenced code block's source (from its opening fence) has its closing fence.
fn fence_closed(block: &str) -> bool {
    fn strip(l: &str) -> &str {
        l.trim_start_matches(|c: char| c == '>' || c.is_whitespace()).trim_end()
    }
    let mut lines = block.lines();
    let Some(first) = lines.next().map(strip) else { return false };
    let Some(ch) = first.chars().next() else { return false };
    let n = first.chars().take_while(|&c| c == ch).count();
    lines.next_back().map(strip).is_some_and(|l| l.len() >= n && l.chars().all(|c| c == ch))
}
