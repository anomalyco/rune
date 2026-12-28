//! Open and close document containers and inline spans during the event walk.

use super::super::*;
use super::builder::{
    Builder, Container, Fence, InlineKind, ListSlot, MAX_ELEMENT_DEPTH, MAX_FLATTENED_TAIL_ITEMS,
    QuoteSlot, TableContainer, close, open,
};
use super::{MAX_TABLE_COLUMNS, SkipMode, SpanMap, Tail};

pub(super) fn start(
    b: &mut Builder,
    tag: Tag<'_>,
    range: Range<usize>,
    src: &str,
    dialect: Dialect,
    skip: &mut Option<SkipMode>,
) {
    match tag {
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
            b.code = Some((String::new(), fence, SpanMap::default(), true));
        }
        Tag::BlockQuote(kind) => {
            b.flush_inline();
            if b.depth() + 2 <= MAX_ELEMENT_DEPTH && b.layout_fits(2) {
                b.quote_slots.push(QuoteSlot::Nested);
                b.stack.push((Container::Quote(super::map::QuoteMeta::from_alert(kind.map(AlertKind::from_md))), Vec::new(), Vec::new()));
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
                    *skip = Some(if let Some((q_idx, stack_len, list_slots_len)) = merged_quote {
                        let open = b.unwind_merged_quote(q_idx, stack_len, list_slots_len);
                        SkipMode::ExtraQuotes { start: cs, open }
                    } else {
                        let first_sib = b.list_slots.iter().position(|s| *s == ListSlot::SiblingItems).unwrap();
                        let open = b.list_slots.len() - first_sib;
                        b.list_slots.truncate(first_sib);
                        SkipMode::SiblingLists { start: cs, open }
                    });
                    b.tail = Tail::None;
                    return;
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
                    parsed_cells: 0,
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
            if b.table().is_some_and(|(_, cells, ..)| cells.len() >= MAX_TABLE_COLUMNS)
                || b.table_cell_budget_exhausted()
            {
                b.skip_cell = true;
            } else {
                b.inline = Some((InlineKind::Cell, Inline::default(), Vec::new(), SpanMap::default()));
            }
        }
        Tag::Strong => open(b, Style::Strong, None),
        Tag::Emphasis => open(b, Style::Em, None),
        Tag::Strikethrough if b.active.is_some_and(|(_, at, end)| (at..end).contains(&range.start)) => b.skip_strike_end = true,
        Tag::Strikethrough => open(b, Style::Strike, None),
        Tag::Link { dest_url, .. } => open(b, Style::Link, Some(dest_url.into_owned())),
        Tag::Image { dest_url, title, .. } => {
            let start = b.inline().1.text.len();
            b.image_starts.push(start);
            b.image_dests.push((dest_url.into_owned(), title.into_owned()));
        }
        Tag::HtmlBlock if dialect.html_as_text => {
            b.drop_active();
            b.flush_inline();
            b.inline = Some((InlineKind::Para, Inline::default(), Vec::new(), SpanMap::default()));
        }
        _ => {}
    }
}

pub(super) fn end(
    b: &mut Builder,
    tag: TagEnd,
    src: &str,
    dialect: Dialect,
    footnotes: Option<&super::footnote::FootnoteNumbers>,
) {
    match tag {
        TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::TableCell => {
            if dialect.details && matches!(b.in_summary, Some(super::details::SummaryBuf::Inline)) {
                super::details::finish_summary(b, src, dialect, footnotes);
            }
            b.flush_inline();
        }
        TagEnd::HtmlBlock if dialect.details || dialect.html_as_text => {
            if dialect.details { super::details::finish_summary(b, src, dialect, footnotes); }
            b.flush_inline();
        }
        TagEnd::CodeBlock => {
            if let Some((text, fence, map, verbatim)) = b.code.take() {
                b.push_code(text, fence, map, false, verbatim);
            }
        }
        TagEnd::TableHead => b.finish_table_head(),
        TagEnd::TableRow => b.finish_table_row(),
        TagEnd::BlockQuote(_) => {
            if matches!(b.quote_slots.pop(), Some(QuoteSlot::Nested)) {
                if dialect.details { super::details::close_open_details(b, src, dialect, footnotes); }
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
            if dialect.details { super::details::close_open_details(b, src, dialect, footnotes); }
            b.flush_inline();
            if matches!(b.stack.last(), Some((Container::Item(_), _, _))) {
                b.pop_container();
            }
        }
        TagEnd::List(_) => match b.list_slots.pop().unwrap_or(ListSlot::Nested) {
            ListSlot::Nested => {
                if dialect.details { super::details::close_open_details(b, src, dialect, footnotes); }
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
        TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough | TagEnd::Link => close(b),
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
    }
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
