//! Markdown source to blocks: the rune-markdown event walk, code spans, GFM tables, and the
//! maps from source bytes to rendered text.

use super::*;

mod builder;
mod details;
mod footnote;
mod map;
mod math;
mod probe;
mod table;
mod tags;
mod text;

use builder::{Builder, Container, ListSlot, MAX_FLATTENED_TAIL_ITEMS};
use map::{code_span_content_range, map_code_span};
use table::pending_table;
use text::{is_html_break, push_html_text, push_inline_html, push_plain_inline_text, should_break_before_code};

pub(super) use builder::{MAX_TABLE_COLUMNS, MAX_TABLE_PARSED_CELLS, build_deep_tail, line_indent_cols};
pub(super) use map::{BlockMap, DetailsMeta, QuoteMeta, SpanMap};
#[cfg(test)]
pub(super) use map::SpanMapEntry;
pub(super) use probe::probe_doc_tail;
#[cfg(test)]
pub(in crate::markdown) use text::{backward_scan_steps, reset_backward_scan_steps};

/// Block-container depth limit passed to `Parser::new_ext_with_max_block_depth`: covers
/// `builder::MAX_ELEMENT_DEPTH` (`511`) plus the nested-list (`256+` lists = `512+` containers)
/// and blockquote (`515+`) inputs that enter `DeepTail` collapsing, while staying bounded.
const PARSER_MAX_BLOCK_DEPTH: usize = 1024;

#[inline]
pub(super) fn parser_ext(src: &str, opts: Options) -> Parser<'_> {
    // `Table` tracks column count via `align`/`head` and omits absent trailing cells, so skipping
    // synthetic trailing `TableCell` padding avoids `O(rows * cols)` event amplification on sparse
    // wide tables while preserving interior empty cells.
    Parser::new_ext_with_max_block_depth(
        src,
        opts | Options::NO_TABLE_CELL_PADDING
            | Options::TABLES_INTERRUPT_PARAGRAPH
            | Options::STRIKETHROUGH_DOUBLE_TILDE,
        PARSER_MAX_BLOCK_DEPTH,
    )
}

/// True when a top-level table starting at `at` directly follows a non-blank line and its
/// delimiter row has not yet ended with `\n` or `\r`. While the delimiter line is still open at
/// EOF, appending text (for example `x` or an extra `|---`) can turn the table back into lines of
/// the preceding paragraph, so the incremental cache must hold its cut at the preceding block.
fn unclosed_interrupting_table(src: &str, at: usize) -> bool {
    if at == 0 {
        return false;
    }
    let bytes = src.as_bytes();
    let prev_end = if bytes[at - 1] == b'\n' && at >= 2 && bytes[at - 2] == b'\r' {
        at - 2
    } else {
        at - 1
    };
    let prev_start = bytes[..prev_end]
        .iter()
        .rposition(|&b| matches!(b, b'\n' | b'\r'))
        .map_or(0, |i| i + 1);
    if bytes[prev_start..prev_end]
        .iter()
        .all(|&b| matches!(b, b' ' | b'\t'))
    {
        return false;
    }
    let Some(rel_hdr_eol) = bytes[at..].iter().position(|&b| matches!(b, b'\n' | b'\r')) else {
        return true;
    };
    let mut delim_start = at + rel_hdr_eol + 1;
    if bytes[at + rel_hdr_eol] == b'\r' && bytes.get(delim_start) == Some(&b'\n') {
        delim_start += 1;
    }
    !bytes[delim_start..]
        .iter()
        .any(|&b| matches!(b, b'\n' | b'\r'))
}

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

/// Where a top-level block or top-level sibling list item starts: the start of its first line,
/// how many top-level blocks, [`Source`]s and list items come before it, and for an in-list item
/// sub-cut (`Some(n)`), how many settled items precede it inside `blocks[cut.blocks]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Cut {
    pub(super) at: usize,
    pub(super) blocks: usize,
    pub(super) sources: usize,
    pub(super) tasks: usize,
    pub(super) list_items: Option<usize>,
    /// True when this cut belongs to a tight top-level `Block::List` (no `Tag::Paragraph`
    /// emitted directly inside its items); false for loose lists and non-list blocks.
    pub(super) list_tight: bool,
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
    /// Whether every text chunk appended to this block matched `&src[range]` byte-for-byte
    /// (no tab expansion, CRLF/CR normalization, or NUL replacement).
    pub(super) verbatim: bool,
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
pub(in crate::markdown) fn unpadded_cow(text: &str) -> std::borrow::Cow<'_, str> {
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

/// [`parse_doc_with`], plus whether `rune-markdown` registered any link reference definition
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

struct Walk<'a> {
    b: &'a mut Builder,
    math: &'a mut math::Math,
    src: &'a str,
    parse_src: &'a str,
    dialect: Dialect,
    skip: Option<SkipMode>,
    top_list_cut: Option<usize>,
    top_list_loose: bool,
    footnotes: Option<&'a footnote::FootnoteNumbers>,
}

impl<'a> Walk<'a> {
    fn new(
        b: &'a mut Builder,
        math: &'a mut math::Math,
        src: &'a str,
        parse_src: &'a str,
        dialect: Dialect,
        footnotes: Option<&'a footnote::FootnoteNumbers>,
    ) -> Self {
        Self { b, math, src, parse_src, dialect, skip: None, top_list_cut: None, top_list_loose: false, footnotes }
    }

    fn step(&mut self, ev: Event<'_>, range: Range<usize>, made: bool) {
        let Self { b, math, src, parse_src, dialect, skip, top_list_cut, top_list_loose, footnotes } = self;
        let (b, math) = (&mut **b, &mut **math);
        let (src, parse_src, dialect, footnotes) = (*src, *parse_src, *dialect, *footnotes);
        if let Some(mode) = skip.as_mut() {
            if mode.advance(&ev) {
                let cs = mode.start();
                *skip = None;
                b.past_bound_items = 0;
                b.tail = Tail::None;
                b.emit_deep_tail(src, cs..range.end);
            }
            return;
        }
        if b.skip_cell {
            match ev {
                Event::End(TagEnd::TableCell) => {
                    b.skip_cell = false;
                    return;
                }
                Event::End(TagEnd::TableHead | TagEnd::TableRow | TagEnd::Table) => {
                    b.skip_cell = false;
                }
                _ => return,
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
            let at = src[..range.start].rfind(['\n', '\r']).map_or(0, |i| i + 1);
            b.root_start = at;
            let hold_cut = math.holds_cut(at)
                || (matches!(ev, Event::Start(Tag::Table(_)))
                    && unclosed_interrupting_table(src, at));
            *top_list_cut = None;
            *top_list_loose = false;
            if !made && !hold_cut {
                let is_list = matches!(ev, Event::Start(Tag::List(_)));
                if is_list {
                    *top_list_cut = Some(b.cuts.len());
                }
                b.cuts.push(Cut {
                    at,
                    blocks: b.stack[0].1.len(),
                    sources: b.sources.len(),
                    tasks: b.tasks.len(),
                    list_items: None,
                    list_tight: is_list,
                });
            }
        }
        if matches!(ev, Event::Start(Tag::Paragraph))
            && b.stack.len() == 3
            && b.code.is_none()
            && matches!(b.stack[1].0, Container::List { .. })
            && matches!(b.stack[2].0, Container::Item(_))
            && !*top_list_loose
        {
            *top_list_loose = true;
            if let Some(first) = *top_list_cut {
                for c in &mut b.cuts[first..] {
                    c.list_tight = false;
                }
            }
        }
        if matches!(ev, Event::Start(Tag::Item))
            && b.stack.len() == 2
            && b.code.is_none()
            && b.inline.is_none()
            && b.quote_slots.is_empty()
            && b.past_bound_items == 0
            && b.list_slots.as_slice() == [ListSlot::Nested]
            && let Container::List { items, .. } = &b.stack[1].0
            && !items.is_empty()
        {
            let at = src[..range.start].rfind('\n').map_or(0, |i| i + 1);
            let (indent_cols, _, _) = line_indent_cols(&src.as_bytes()[at..range.start]);
            let prev_cut_at = b.cuts.last().map_or(0, |c| c.at);
            if !made && !math.holds_cut(at) && indent_cols <= 3 && at > prev_cut_at {
                b.cuts.push(Cut {
                    at,
                    blocks: b.stack[0].1.len(),
                    sources: b.sources.len(),
                    tasks: b.tasks.len(),
                    list_items: Some(items.len()),
                    list_tight: !*top_list_loose,
                });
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
                    *skip = Some(SkipMode::ExtraQuotes { start: cs, open });
                    b.tail = Tail::None;
                    return;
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
        if b.code.is_none() && math.claim(b, src, parse_src, &ev, &range) {
            return;
        }
        match ev {
            Event::Start(tag) => tags::start(b, tag, range, src, dialect, skip),
            Event::End(tag) => tags::end(b, tag, dialect),
            Event::Text(t) => {
                // The `[~]` box is the item's marker, not its text.
                let (range, t) = match b.past_active(&range) {
                    None => return,
                    Some(0) => (range, &*t),
                    Some(cut) => (range.start + cut..range.end, &t[cut..]),
                };
                if let Some((code, _, map, verbatim)) = &mut b.code {
                    let start = code.len();
                    if *verbatim {
                        *verbatim = src.get(range.clone()).is_some_and(|s| {
                            s.len() == t.len() && (std::ptr::eq(s.as_ptr(), t.as_ptr()) || s == t)
                        });
                    }
                    code.push_str(t);
                    map.push_checked(range, start..code.len(), src.as_bytes(), code.as_bytes());
                } else if let Some(buf) = b.in_summary.as_mut() {
                    buf.push_str(t);
                } else {
                    push_plain_inline_text(b, src, t, range);
                }
            }
            Event::InlineHtml(ref t) if dialect.details && b.code.is_none() && details::handle_html(b, t) => {}
            Event::InlineHtml(ref t) if dialect.html_breaks && b.code.is_none() && is_html_break(t) => {
                let range = match b.past_active(&range) {
                    None => return,
                    Some(0) => range,
                    Some(cut) => range.start + cut..range.end,
                };
                if let Some(buf) = b.in_summary.as_mut() {
                    buf.push('\n');
                } else {
                    let inl = b.inline();
                    let start = inl.1.text.len();
                    inl.1.text.push('\n');
                    inl.3.push_checked(range, start..inl.1.text.len(), src.as_bytes(), inl.1.text.as_bytes());
                }
            }
            Event::InlineHtml(t) if dialect.html_as_text => {
                let (range, t) = match b.past_active(&range) {
                    None => return,
                    Some(0) => (range, &*t),
                    Some(cut) => (range.start + cut..range.end, &t[cut..]),
                };
                if b.code.is_none() {
                    push_inline_html(b, src, t, range, dialect.hard_breaks);
                }
            }
            Event::Html(ref t) if dialect.details && b.code.is_none() && details::handle_html(b, t) => {}
            Event::Html(t) if dialect.html_as_text => {
                if b.code.is_none() {
                    let inl = b.inline();
                    push_html_text(src, &mut inl.1.text, &mut inl.3, &t, range, '\n');
                }
            }
            Event::FootnoteReference(label) if dialect.footnotes && b.code.is_none() => {
                if let Some(num) = footnotes.and_then(|nums| nums.get(&label)) {
                    if let Some(buf) = b.in_summary.as_mut() {
                        footnote::push_superscript(buf, num);
                    } else {
                        let inl = b.inline();
                        let start = inl.1.text.len();
                        footnote::push_superscript(&mut inl.1.text, num);
                        inl.3.push_raw(range, start..inl.1.text.len());
                    }
                } else if let Some(raw) = src.get(range.clone()) {
                    push_plain_inline_text(b, src, raw, range);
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
                    return;
                }
                let start = inl.1.text.len();
                inl.1.text.push(' ');
                inl.3.push_checked(range, start..inl.1.text.len(), src.as_bytes(), inl.1.text.as_bytes());
            }
            Event::HardBreak | Event::SoftBreak => {
                let inl = b.inline();
                // The line after an image starts the paragraph that follows it.
                if matches!(ev, Event::SoftBreak) && inl.1.text.is_empty() {
                    return;
                }
                let start = inl.1.text.len();
                inl.1.text.push('\n');
                inl.3.push_checked(range, start..inl.1.text.len(), src.as_bytes(), inl.1.text.as_bytes());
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

    fn finish_to_depth(&mut self, base_depth: usize, end: usize) {
        if let Some(SkipMode::SiblingLists { start, .. } | SkipMode::ExtraQuotes { start, .. }) = self.skip.take() {
            self.b.emit_deep_tail(self.src, start..end);
        }
        self.b.flush_inline();
        if let Some((text, fence, map, verbatim)) = self.b.code.take() {
            self.b.push_code(text, fence, map, true, verbatim);
        }
        // Unwind containers left open by a partial stream.
        details::finish_summary(self.b);
        while self.b.stack.len() > base_depth {
            if let Some((Container::Quote(QuoteMeta::Details(d)), _, _)) = self.b.stack.last_mut() {
                d.unclosed = true;
            }
            self.b.pop_container();
        }
    }
}

fn append_footnotes(
    b: &mut Builder,
    math: &mut math::Math,
    src: &str,
    parse_src: &str,
    dialect: Dialect,
    plan: footnote::FootnotePlan<'_>,
) {
    let last_body_start = b.block_starts.last().copied().unwrap_or(0);
    let footer_start = plan.footer_start(last_body_start, src.len());
    let footnote::FootnotePlan { ordered, numbers, orig_tail, .. } = plan;
    b.quote_slots.clear();
    b.list_slots.clear();
    b.skip_cell = false;
    b.past_bound_items = 0;
    b.drop_active();
    b.root_start = footer_start;
    b.push(Block::Rule, BlockMap::None);
    b.list_slots.push(ListSlot::Nested);
    b.stack.push((
        Container::List {
            ordered: true,
            start: 1,
            items: Vec::with_capacity(ordered.len()),
            item_maps: Vec::with_capacity(ordered.len()),
        },
        Vec::new(),
        Vec::new(),
    ));
    for def in ordered {
        let idx = b.tasks.len();
        b.tasks.push(None);
        b.stack.push((Container::Item(idx), Vec::new(), Vec::new()));
        let base_depth = b.stack.len();
        {
            let mut walk = Walk::new(b, math, src, parse_src, dialect, Some(&numbers));
            for (ev, range) in def.events {
                walk.step(ev, range, false);
            }
            walk.finish_to_depth(base_depth, def.end);
        }
        b.quote_slots.clear();
        b.list_slots.truncate(1);
        b.skip_cell = false;
        b.past_bound_items = 0;
        b.drop_active();
        if matches!(b.stack.last(), Some((Container::Item(_), _, _))) {
            b.pop_container();
        }
    }
    b.list_slots.pop();
    b.root_start = footer_start;
    b.pop_container();
    b.cuts.clear();
    b.tail = orig_tail;
}

/// [`parse_doc_with`], what the source ends inside, and whether `rune-markdown` registered any
/// link reference definition (or footnote definition, when `dialect.footnotes` is enabled).
pub(super) fn parse_doc_tail(src: &str, dialect: Dialect) -> (ParsedDoc, Tail, bool) {
    #[cfg(test)]
    PARSED_BYTES.with(|n| n.set(n.get() + src.len()));
    let mut b = Builder::new(dialect.autolink, dialect.autolink_code);
    let mut opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    if dialect.alerts { opts |= Options::ENABLE_ALERTS; }
    if dialect.footnotes { opts |= Options::ENABLE_FOOTNOTES; }
    let (parse_src, mut math) = math::Math::prepare(src, opts, dialect.math_allow_suffix);
    let parse_src: &str = &parse_src;
    let parser = parser_ext(parse_src, opts);
    let mut has_ref_def = parser.reference_definitions().iter().next().is_some();
    let mut events = super::interrupt::list_interrupts(parse_src, parser.into_offset_iter());
    let mut footnote_plan = None;
    if dialect.footnotes && footnote::may_have_footnote_def(parse_src) {
        let mut raw = Vec::new();
        while let Some((ev, range)) = events.next() {
            raw.push((ev, range, events.made()));
        }
        match footnote::plan_events(src, raw) {
            footnote::Planned::Plain(raw) => {
                let mut walk = Walk::new(&mut b, &mut math, src, parse_src, dialect, None);
                for (ev, range, made) in raw {
                    walk.step(ev, range, made);
                }
                walk.finish_to_depth(1, src.len());
            }
            footnote::Planned::Footnotes(mut plan) => {
                let body = std::mem::take(&mut plan.body);
                {
                    let mut walk = Walk::new(&mut b, &mut math, src, parse_src, dialect, Some(&plan.numbers));
                    for (ev, range) in body {
                        walk.step(ev, range, false);
                    }
                    walk.finish_to_depth(1, src.len());
                }
                footnote_plan = Some(plan);
            }
        }
    } else {
        let mut walk = Walk::new(&mut b, &mut math, src, parse_src, dialect, None);
        while let Some((ev, range)) = events.next() {
            let made = events.made();
            walk.step(ev, range, made);
        }
        walk.finish_to_depth(1, src.len());
    }
    if dialect.details && b.next_details > 0 {
        b.cuts.clear();
    }
    let last_para = b.last_root_para.take();
    if let Some(range) = last_para
        && let Some((_, root_blocks, root_maps)) = b.stack.first_mut()
        && matches!(root_blocks.last(), Some(Block::Para(_)))
        && let Some((t, map)) = pending_table(&src[range.start..], range.start, dialect)
        && let (Some(last_b), Some(last_m)) = (root_blocks.last_mut(), root_maps.last_mut())
    {
        *last_b = Block::Table(t);
        *last_m = map;
    }
    if let Some(plan) = footnote_plan {
        append_footnotes(&mut b, &mut math, src, parse_src, dialect, plan);
        has_ref_def = true;
    }
    let (_, blocks, maps) = b.stack.pop().unwrap();
    ((blocks, b.sources, b.tasks, b.cuts, b.block_starts, maps), b.tail, has_ref_def)
}

/// Returns `true` if `blocks` contains at least one ordered list at any nesting depth.
pub(super) fn has_ordered_list(blocks: &[Block]) -> bool {
    let mut stack: Vec<&Block> = blocks.iter().collect();
    while let Some(b) = stack.pop() {
        match b {
            Block::List { start: Some(_), .. } => return true,
            Block::List { items, .. } => stack.extend(items.iter().flatten()),
            Block::Quote(inner) => stack.extend(inner.iter()),
            _ => {}
        }
    }
    false
}

/// Parses the written ordinal of each list item in `src` in document order, matching the `tasks`
/// slot ordering of [`parse_doc_tail`] when no past-bound flattening occurred.
pub(super) fn written_list_numbers(src: &str, dialect: Dialect) -> Vec<Option<u64>> {
    let mut opts = Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES | Options::ENABLE_TASKLISTS;
    if dialect.alerts { opts |= Options::ENABLE_ALERTS; }
    if dialect.footnotes { opts |= Options::ENABLE_FOOTNOTES; }
    let (parse_src, _math) = math::Math::prepare(src, opts, dialect.math_allow_suffix);
    let parse_src: &str = &parse_src;
    let parser = parser_ext(parse_src, opts);
    let mut events = super::interrupt::list_interrupts(parse_src, parser.into_offset_iter());
    let mut out = Vec::new();
    if dialect.footnotes && footnote::may_have_footnote_def(parse_src) {
        let mut raw = Vec::new();
        while let Some((ev, range)) = events.next() {
            raw.push((ev, range, events.made()));
        }
        match footnote::plan_events(src, raw) {
            footnote::Planned::Plain(raw) => {
                collect_written_list_numbers(parse_src, raw.into_iter().map(|(ev, r, _)| (ev, r)), &mut out);
            }
            footnote::Planned::Footnotes(plan) => {
                collect_written_list_numbers(parse_src, plan.body.into_iter(), &mut out);
                for def in plan.ordered {
                    out.push(None);
                    collect_written_list_numbers(parse_src, def.events.into_iter(), &mut out);
                }
            }
        }
    } else {
        collect_written_list_numbers(parse_src, events, &mut out);
    }
    out
}

fn collect_written_list_numbers<'a>(
    parse_src: &str,
    events: impl Iterator<Item = (Event<'a>, Range<usize>)>,
    out: &mut Vec<Option<u64>>,
) {
    let mut list_ordered: Vec<bool> = Vec::new();
    for (ev, range) in events {
        match ev {
            Event::Start(Tag::List(start)) => list_ordered.push(start.is_some()),
            Event::End(TagEnd::List(_)) => {
                list_ordered.pop();
            }
            Event::Start(Tag::Item) => {
                let num = if list_ordered.last().copied().unwrap_or(false) {
                    parse_written_list_number(parse_src, range.start)
                } else {
                    None
                };
                out.push(num);
            }
            _ => {}
        }
    }
}

fn parse_written_list_number(src: &str, at: usize) -> Option<u64> {
    let trimmed = src.get(at..)?.trim_start_matches([' ', '\t']);
    let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits > 9 {
        return None;
    }
    if !matches!(trimmed.as_bytes().get(digits), Some(b'.' | b')')) {
        return None;
    }
    trimmed[..digits].parse::<u64>().ok()
}

#[cfg(test)]
thread_local! {
    pub(in crate::markdown) static PARSED_BYTES: Cell<usize> = const { Cell::new(0) };
}
