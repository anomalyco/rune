//! Iterative emission of the finalized block arena into `(Event, Range<usize>)` pairs.

use alloc::borrow::Cow;
use alloc::collections::BTreeSet;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem;
use core::ops::Range;

use crate::event::{
    BlockQuoteKind, CodeBlockKind, Event, ReferenceDefinitions, Tag, TagEnd,
};
use crate::inlines::{self, InlineCtx, InlineScratch};
use crate::options::Options;
use crate::util::{is_ascii_ws, is_space_or_tab, replace_nul, trim_span, unescape_and_decode};

use super::table::MAX_AUTOCOMPLETED_CELLS;
use super::tree::{CodeLine, Node, NodeId, NodeKind, SpanLines, TableNode};

enum Frame {
    Enter {
        id: NodeId,
        in_tight_item: bool,
        first_in_item: bool,
    },
    Exit(TagEnd, Range<usize>),
}

/// Walks the finalized block arena iteratively and emits all events with exact source
/// byte ranges.
pub(super) fn emit<'a>(
    src: &'a str,
    mut arena: Vec<Node<'a>>,
    options: Options,
    refdefs: &ReferenceDefinitions<'a>,
    footnotes: &BTreeSet<String>,
) -> Vec<(Event<'a>, Range<usize>)> {
    if arena.len() <= 1 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(arena.len().saturating_mul(3));
    let mut ctx = InlineCtx {
        options,
        refdefs,
        footnotes,
        ref_budget: inlines::default_ref_budget(src.len()),
    };
    let mut scratch = InlineScratch::default();
    let mut autocompleted_cells = 0usize;
    let mut stack = Vec::new();
    let mut children = Vec::new();
    stack.push(Frame::Enter {
        id: 0,
        in_tight_item: false,
        first_in_item: false,
    });

    while let Some(frame) = stack.pop() {
        match frame {
            Frame::Exit(tag_end, range) => out.push((Event::End(tag_end), range)),
            Frame::Enter {
                id,
                in_tight_item,
                first_in_item,
            } => {
                let range = arena[id].start..arena[id].end;
                let first_child = arena[id].first_child;
                let kind = mem::replace(&mut arena[id].kind, NodeKind::Removed);
                match kind {
                    NodeKind::Document => {
                        collect_children(&arena, first_child, &mut children);
                        for &child in children.iter().rev() {
                            stack.push(Frame::Enter {
                                id: child,
                                in_tight_item: false,
                                first_in_item: false,
                            });
                        }
                    }
                    NodeKind::BlockQuote => {
                        collect_children(&arena, first_child, &mut children);
                        let alert = if options.contains(Options::ENABLE_GFM) || options.contains(Options::ENABLE_ALERTS) {
                            children
                                .iter()
                                .copied()
                                .find(|&c| !matches!(arena[c].kind, NodeKind::Removed))
                                .and_then(|first_id| {
                                    strip_blockquote_alert(src, &mut arena[first_id])
                                })
                        } else {
                            None
                        };
                        out.push((Event::Start(Tag::BlockQuote(alert)), range.clone()));
                        stack.push(Frame::Exit(TagEnd::BlockQuote(alert), range));
                        for &child in children.iter().rev() {
                            stack.push(Frame::Enter {
                                id: child,
                                in_tight_item: false,
                                first_in_item: false,
                            });
                        }
                    }
                    NodeKind::List {
                        ordered,
                        start,
                        tight,
                        ..
                    } => {
                        let tag = Tag::List(ordered.then_some(start));
                        out.push((Event::Start(tag), range.clone()));
                        stack.push(Frame::Exit(TagEnd::List(ordered), range));
                        collect_children(&arena, first_child, &mut children);
                        for &child in children.iter().rev() {
                            stack.push(Frame::Enter {
                                id: child,
                                in_tight_item: tight,
                                first_in_item: false,
                            });
                        }
                    }
                    NodeKind::Item { .. } => {
                        out.push((Event::Start(Tag::Item), range.clone()));
                        stack.push(Frame::Exit(TagEnd::Item, range));
                        collect_children(&arena, first_child, &mut children);
                        let first_live = children
                            .iter()
                            .position(|&c| !matches!(arena[c].kind, NodeKind::Removed));
                        for (idx, &child) in children.iter().enumerate().rev() {
                            stack.push(Frame::Enter {
                                id: child,
                                in_tight_item,
                                first_in_item: Some(idx) == first_live,
                            });
                        }
                    }
                    NodeKind::FootnoteDef { label } => {
                        out.push((
                            Event::Start(Tag::FootnoteDefinition(Cow::Borrowed(label))),
                            range.clone(),
                        ));
                        stack.push(Frame::Exit(TagEnd::FootnoteDefinition, range));
                        collect_children(&arena, first_child, &mut children);
                        for &child in children.iter().rev() {
                            stack.push(Frame::Enter {
                                id: child,
                                in_tight_item: false,
                                first_in_item: false,
                            });
                        }
                    }
                    NodeKind::Heading { level, mut lines } => {
                        let (hid, classes, attrs) = if options
                            .contains(Options::ENABLE_HEADING_ATTRIBUTES)
                        {
                            strip_heading_attrs(src, &mut lines)
                        } else {
                            (None, Vec::new(), Vec::new())
                        };
                        out.push((
                            Event::Start(Tag::Heading {
                                level,
                                id: hid,
                                classes,
                                attrs,
                            }),
                            range.clone(),
                        ));
                        inlines::parse_lines(src, &lines, &mut ctx, &mut scratch, &mut out);
                        out.push((Event::End(TagEnd::Heading(level)), range));
                    }
                    NodeKind::Paragraph { mut lines } => {
                        if lines.is_empty() {
                            continue;
                        }
                        let task = if first_in_item && options.contains(Options::ENABLE_TASKLISTS)
                        {
                            strip_task_marker(src, &mut lines)
                        } else {
                            None
                        };
                        if !in_tight_item {
                            out.push((Event::Start(Tag::Paragraph), range.clone()));
                        }
                        if let Some((checked, box_range)) = task {
                            out.push((Event::TaskListMarker(checked), box_range));
                        }
                        if lines.iter().any(|l| l.start < l.end) {
                            inlines::parse_lines(src, &lines, &mut ctx, &mut scratch, &mut out);
                        }
                        if !in_tight_item {
                            out.push((Event::End(TagEnd::Paragraph), range));
                        }
                    }
                    NodeKind::CodeBlock {
                        fenced,
                        info,
                        lines,
                        ..
                    } => {
                        let kind = if fenced {
                            CodeBlockKind::Fenced(unescape_and_decode(info))
                        } else {
                            CodeBlockKind::Indented
                        };
                        out.push((Event::Start(Tag::CodeBlock(kind)), range.clone()));
                        for cl in lines {
                            emit_code_line(src, cl, &mut out);
                        }
                        out.push((Event::End(TagEnd::CodeBlock), range));
                    }
                    NodeKind::HtmlBlock { lines, .. } => {
                        out.push((Event::Start(Tag::HtmlBlock), range.clone()));
                        for &line in lines.as_slice() {
                            emit_normalized_line(
                                src,
                                line.start,
                                line.end,
                                line.nl_end,
                                Event::Html,
                                &mut out,
                            );
                        }
                        out.push((Event::End(TagEnd::HtmlBlock), range));
                    }
                    NodeKind::ThematicBreak => {
                        out.push((Event::Rule, range));
                    }
                    NodeKind::Table(table) => {
                        let TableNode {
                            alignments,
                            header_range,
                            header_end,
                            cells,
                            rows,
                        } = *table;
                        let ncols = alignments.len();
                        out.push((Event::Start(Tag::Table(alignments)), range.clone()));
                        out.push((Event::Start(Tag::TableHead), header_range.clone()));
                        for cell in cells[..header_end].iter().copied().take(ncols) {
                            let cr = cell.raw_start..cell.raw_end;
                            out.push((Event::Start(Tag::TableCell), cr.clone()));
                            inlines::parse_table_cell(src, cell, &mut ctx, &mut scratch, &mut out);
                            out.push((Event::End(TagEnd::TableCell), cr));
                        }
                        out.push((Event::End(TagEnd::TableHead), header_range));
                        let mut cell_start = header_end;
                        for row in rows {
                            let row_range = row.range;
                            let cell_end = row.cell_end;
                            out.push((Event::Start(Tag::TableRow), row_range.clone()));
                            let mut col = 0usize;
                            for cell in cells[cell_start..cell_end].iter().copied().take(ncols) {
                                col += 1;
                                let cr = cell.raw_start..cell.raw_end;
                                out.push((Event::Start(Tag::TableCell), cr.clone()));
                                inlines::parse_table_cell(src, cell, &mut ctx, &mut scratch, &mut out);
                                out.push((Event::End(TagEnd::TableCell), cr));
                            }
                            cell_start = cell_end;
                            if !options.contains(Options::NO_TABLE_CELL_PADDING) {
                                while col < ncols && autocompleted_cells < MAX_AUTOCOMPLETED_CELLS {
                                    autocompleted_cells += 1;
                                    col += 1;
                                    let pad = row_range.end..row_range.end;
                                    out.push((Event::Start(Tag::TableCell), pad.clone()));
                                    out.push((Event::End(TagEnd::TableCell), pad));
                                }
                            }
                            out.push((Event::End(TagEnd::TableRow), row_range));
                        }
                        out.push((Event::End(TagEnd::Table), range));
                    }
                    NodeKind::Removed => {}
                }
            }
        }
    }
    out
}

fn collect_children(arena: &[Node<'_>], mut cur: Option<NodeId>, out: &mut Vec<NodeId>) {
    out.clear();
    while let Some(id) = cur {
        out.push(id);
        cur = arena[id].next_sibling;
    }
}

/// Emits a raw line `src[start..nl_end]` (content `start..end`, line ending `end..nl_end`),
/// normalizing CRLF and standalone CR to a separate `Cow::Borrowed("\n")` event (skipping
/// `\r` in CRLF to match `pulldown-cmark` 0.13) without allocating when `U+0000` is absent.
fn emit_normalized_line<'a>(
    src: &'a str,
    start: usize,
    end: usize,
    nl_end: usize,
    wrap: fn(Cow<'a, str>) -> Event<'a>,
    out: &mut Vec<(Event<'a>, Range<usize>)>,
) {
    let bytes = src.as_bytes();
    if nl_end > end && bytes[end] == b'\r' {
        if start < end {
            out.push((wrap(replace_nul(&src[start..end])), start..end));
        }
        let nl_start = if nl_end == end + 2 && bytes[end + 1] == b'\n' {
            end + 1
        } else {
            end
        };
        out.push((wrap(Cow::Borrowed("\n")), nl_start..nl_end));
    } else if start < nl_end {
        out.push((wrap(replace_nul(&src[start..nl_end])), start..nl_end));
    }
}

fn emit_code_line<'a>(src: &'a str, cl: CodeLine, out: &mut Vec<(Event<'a>, Range<usize>)>) {
    if cl.virtual_spaces == 0 {
        emit_normalized_line(src, cl.start, cl.end, cl.nl_end, Event::Text, out);
        return;
    }
    let has_nl = cl.nl_end > cl.end;
    let range_end = if has_nl { cl.nl_end } else { cl.end };
    let extra = usize::from(cl.virtual_spaces);
    let mut owned = String::with_capacity(extra + (cl.end - cl.start) + usize::from(has_nl));
    for _ in 0..extra {
        owned.push(' ');
    }
    owned.push_str(&replace_nul(&src[cl.start..cl.end]));
    if has_nl {
        owned.push('\n');
    }
    out.push((Event::Text(Cow::Owned(owned)), cl.start..range_end));
}

fn strip_task_marker(src: &str, lines: &mut SpanLines) -> Option<(bool, Range<usize>)> {
    let first = lines.first_mut()?;
    let bytes = src.as_bytes();
    let s = first.start;
    if first.end < s + 3 || bytes[s] != b'[' || bytes[s + 2] != b']' {
        return None;
    }
    if first.end > s + 3 && !is_ascii_ws(bytes[s + 3]) {
        return None;
    }
    let checked = match bytes[s + 1] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    let mut after = s + 3;
    while after < first.end && is_ascii_ws(bytes[after]) {
        after += 1;
    }
    first.start = after;
    if first.start >= first.end && lines.len() > 1 {
        lines.drain_prefix(1);
    }
    Some((checked, s..s + 3))
}

fn strip_blockquote_alert(src: &str, node: &mut Node<'_>) -> Option<BlockQuoteKind> {
    let NodeKind::Paragraph { lines } = &mut node.kind else {
        return None;
    };
    let first = *lines.first()?;
    let (s, e) = trim_span(src.as_bytes(), first.start, first.end);
    let trimmed = &src[s..e];
    let kind = if trimmed.eq_ignore_ascii_case("[!NOTE]") {
        BlockQuoteKind::Note
    } else if trimmed.eq_ignore_ascii_case("[!TIP]") {
        BlockQuoteKind::Tip
    } else if trimmed.eq_ignore_ascii_case("[!IMPORTANT]") {
        BlockQuoteKind::Important
    } else if trimmed.eq_ignore_ascii_case("[!WARNING]") {
        BlockQuoteKind::Warning
    } else if trimmed.eq_ignore_ascii_case("[!CAUTION]") {
        BlockQuoteKind::Caution
    } else {
        return None;
    };
    lines.drain_prefix(1);
    if lines.is_empty() {
        node.kind = NodeKind::Removed;
    } else {
        node.start = lines[0].start;
    }
    Some(kind)
}

type HeadingAttrs<'a> = (
    Option<Cow<'a, str>>,
    Vec<Cow<'a, str>>,
    Vec<(Cow<'a, str>, Option<Cow<'a, str>>)>,
);

fn strip_heading_attrs<'a>(src: &'a str, lines: &mut SpanLines) -> HeadingAttrs<'a> {
    let Some(&last) = lines.last() else {
        return (None, Vec::new(), Vec::new());
    };
    let bytes = src.as_bytes();
    let (s, e) = trim_span(bytes, last.start, last.end);
    if e <= s + 1 || bytes[e - 1] != b'}' {
        return (None, Vec::new(), Vec::new());
    }
    let Some(rel_open) = bytes[s..e - 1].iter().rposition(|&b| b == b'{') else {
        return (None, Vec::new(), Vec::new());
    };
    let open = s + rel_open;
    if open > s && !is_space_or_tab(bytes[open - 1]) {
        return (None, Vec::new(), Vec::new());
    }
    let inner = &src[open + 1..e - 1];
    let mut id = None;
    let mut classes = Vec::new();
    let mut attrs = Vec::new();
    for token in inner.split_ascii_whitespace() {
        if let Some(rest) = token.strip_prefix('#') {
            if !rest.is_empty() {
                id = Some(Cow::Borrowed(rest));
            }
        } else if let Some(rest) = token.strip_prefix('.') {
            if !rest.is_empty() {
                classes.push(Cow::Borrowed(rest));
            }
        } else if let Some((k, v)) = token.split_once('=') {
            if !k.is_empty() {
                let unquoted = v
                    .strip_prefix('"')
                    .and_then(|x| x.strip_suffix('"'))
                    .or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')))
                    .unwrap_or(v);
                attrs.push((Cow::Borrowed(k), Some(Cow::Borrowed(unquoted))));
            }
        } else if !token.is_empty() {
            attrs.push((Cow::Borrowed(token), None));
        }
    }
    if id.is_none() && classes.is_empty() && attrs.is_empty() {
        return (None, Vec::new(), Vec::new());
    }
    let (_, new_end) = trim_span(bytes, s, open);
    if new_end == s {
        // Drop a standalone attribute line (e.g. a multi-line Setext heading) so inline
        // parsing does not emit a spurious trailing `SoftBreak` or `HardBreak`.
        lines.pop();
    } else if let Some(last_mut) = lines.last_mut() {
        last_mut.end = new_end;
    }
    (id, classes, attrs)
}
