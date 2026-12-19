//! The selection as HTML, for the clipboard's `text/html` beside its plain text, as a browser
//! copies a page's selection: pasted into a document or a mail it keeps its headings, lists,
//! tables, bold, italic, code and links.

use super::*;

/// The block a selected text belongs to: the nearest heading, list item, table cell or code
/// text around it (by node index), else the paragraph it is.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum Block {
    Heading(usize, u8),
    Item { list: usize, item: usize, ordered: bool },
    Cell { table: usize, row: usize, cell: usize, head: bool },
    Code(usize),
    Paragraph(usize),
    /// Pre-serialized block-level HTML emitted from a demoted rich `TextEdit` (`copy_edit`).
    Raw(usize),
}

/// Internal block classification carrying task-list checkbox state, table header-row state, and
/// blockquotes without changing the exported exhaustive [`Block`] enum.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HtmlBlock {
    Heading(usize, u8),
    Item { list: usize, item: usize, ordered: bool, checked: Option<crate::el::Checked> },
    Cell { table: usize, row: usize, cell: usize, head: bool, head_row: bool },
    Code(usize),
    Quote(usize),
    Paragraph(usize),
    /// Pre-serialized block-level HTML emitted from a demoted rich `TextEdit` (`copy_edit`).
    Raw(usize),
}

impl From<Block> for HtmlBlock {
    fn from(block: Block) -> Self {
        match block {
            Block::Heading(i, level) => Self::Heading(i, level),
            Block::Item { list, item, ordered } => Self::Item { list, item, ordered, checked: None },
            Block::Cell { table, row, cell, head } => Self::Cell { table, row, cell, head, head_row: head },
            Block::Code(i) => Self::Code(i),
            Block::Paragraph(i) => Self::Paragraph(i),
            Block::Raw(i) => Self::Raw(i),
        }
    }
}

impl RuntimeCore {
    /// The selection as HTML (`None` with nothing selected, or a selection reaching rows that
    /// aren't built). Each selected text sits in its block; its spans are `<strong>`, `<em>` and
    /// `<code>`, its links `<a href>` and its strikes `<s>`.
    #[doc(hidden)] pub fn copy_html(&self) -> Option<String> {
        if self.selection_spans_unmounted() { return None; }
        let ranges = self.selection_ranges();
        if ranges.is_empty() { return None; }
        let mut out = String::new();
        let mut prev: Option<(HtmlBlock, usize)> = None;
        // The lists open around the last item, outermost first: (list, item, ordered).
        let mut lists: Vec<(usize, usize, bool)> = Vec::new();
        // Open table section inside the current table (`Some(true)` = thead, `Some(false)` = tbody).
        let mut table_head: Option<bool> = None;
        let close_lists = |out: &mut String, lists: &mut Vec<(usize, usize, bool)>, keep: usize| {
            while lists.len() > keep {
                let (_, _, ordered) = lists.pop().unwrap_or_default();
                out.push_str(if ordered { "</li></ol>" } else { "</li></ul>" });
            }
        };
        for &(i, a, b) in &ranges {
            let Some(spec) = self.tree.node(i).text() else { continue };
            let mut block = self.block_of(i);
            // A list's markers are the list's own: `<ol>` and `<ul>` draw them.
            if (self.tree.node(i).a11y.hidden || self.tree.node(i).role() == "list-marker")
                && matches!(block, HtmlBlock::Item { .. })
            {
                continue;
            }
            // A partial slice inside one list item copies as a plain fragment rather than a
            // list item, keeping HTML in agreement with plain text and `Markdown::copy_source`.
            if ranges.len() == 1
                && matches!(block, HtmlBlock::Item { .. })
                && !super::copy_join::is_whole_copied(spec, &(a..b))
            {
                block = HtmlBlock::Paragraph(i);
            }
            if matches!(block, HtmlBlock::Paragraph(_) | HtmlBlock::Code(_))
                && let Some((rich, model_range)) = spec.copy_edit_model_range(a, b)
            {
                let rich_html = rich.edit.selected_html_range(model_range);
                if rich_html.is_empty() {
                    continue;
                }
                if let Some((p, _)) = prev.filter(|(p, _)| !matches!(p, HtmlBlock::Item { .. })) {
                    close(&mut out, p, None, &mut table_head);
                }
                close_lists(&mut out, &mut lists, 0);
                append_rich_html(&mut out, &rich_html);
                prev = Some((HtmlBlock::Raw(i), i));
                continue;
            }
            let inline = inline_html(spec, a, b);
            if inline.trim().is_empty() { continue; }
            if let Some((p, last)) = prev
                && last != i
                && !matches!((p, block), (HtmlBlock::Cell { table: t1, .. }, HtmlBlock::Cell { table: t2, .. }) if t1 == t2)
                && let Some(root) = self.group_of(i).or_else(|| self.tree.root_slot())
                && crate::runtime::selectable::virtual_selection::order::walk_preorder_inclusive(&self.tree, root, last, i)
                    .skip(1)
                    .take_while(|&k| k != i)
                    .any(|k| self.is_horizontal_rule(k, i))
            {
                if !matches!(p, HtmlBlock::Item { .. }) { close(&mut out, p, None, &mut table_head); }
                close_lists(&mut out, &mut lists, 0);
                out.push_str("<hr>");
                prev = None;
            }
            match prev {
                Some((p, last)) if p == block => {
                    if self.beside(last, i) && !out.ends_with(' ') && !inline.starts_with(' ') { out.push(' '); } else if !self.beside(last, i) { out.push_str("<br>"); }
                }
                _ => {
                    if let Some((p, _)) = prev.filter(|(p, _)| !matches!(p, HtmlBlock::Item { .. })) { close(&mut out, p, Some(block), &mut table_head); }
                    match block {
                        // A list nested in an item opens inside it; a later item of an outer
                        // list closes the lists inside first.
                        HtmlBlock::Item { list, item, ordered, checked } => {
                            let keep = lists.iter().rposition(|&(l, it, _)| l == list || self.within(list, it)).map_or(0, |k| k + 1);
                            close_lists(&mut out, &mut lists, keep);
                            match lists.last_mut() {
                                Some(top) if top.0 == list => {
                                    out.push_str("</li><li>");
                                    top.1 = item;
                                }
                                _ => {
                                    let close_tag = if ordered { "</ol>" } else { "</ul>" };
                                    if lists.is_empty() && out.ends_with(close_tag) {
                                        out.truncate(out.len() - close_tag.len());
                                        out.push_str("<li>");
                                    } else {
                                        out.push_str(if ordered { "<ol><li>" } else { "<ul><li>" });
                                    }
                                    lists.push((list, item, ordered));
                                }
                            }
                            match checked {
                                Some(crate::el::Checked::True) => out.push_str("<input type=\"checkbox\" checked disabled> "),
                                Some(crate::el::Checked::False) => out.push_str("<input type=\"checkbox\" disabled> "),
                                Some(crate::el::Checked::Mixed) => out.push_str("<input type=\"checkbox\" disabled aria-checked=\"mixed\"> "),
                                None => {}
                            }
                        }
                        _ => {
                            close_lists(&mut out, &mut lists, 0);
                            open(&mut out, prev.map(|(p, _)| p), block, &mut table_head);
                        }
                    }
                }
            }
            out.push_str(&inline);
            prev = Some((block, i));
        }
        let (p, _) = prev?;
        if !matches!(p, HtmlBlock::Item { .. }) { close(&mut out, p, None, &mut table_head); }
        close_lists(&mut out, &mut lists, 0);
        Some(out)
    }

    /// Whether node `k` is a visible horizontal rule (not a vertical/widget separator such as a
    /// table column resize handle or toolbar divider) strictly outside `i`'s ancestor chain.
    fn is_horizontal_rule(&self, k: usize, i: usize) -> bool {
        let n = self.tree.node(k);
        if n.role() != "separator" || n.a11y.hidden || !self.tree.is_present(k) || self.subtree_exiting(k) || self.within(i, k) {
            return false;
        }
        if n.a11y.more.as_deref().and_then(|m| m.orientation) == Some(crate::el::Orientation::Vertical) {
            return false;
        }
        !std::iter::successors(n.parent(), |&p| self.tree.node(p).parent())
            .any(|p| matches!(self.tree.node(p).role(), "table" | "grid" | "row" | "toolbar" | "menu" | "menubar"))
    }

    /// Node `j` is inside node `a`'s subtree.
    fn within(&self, j: usize, a: usize) -> bool {
        j != a && self.tree.contains_descendant(a, j)
    }

    fn block_of(&self, i: usize) -> HtmlBlock {
        let mono = self.tree.node(i).text().is_some_and(|t| matches!(t.style.family, crate::tok::Family::Mono | crate::tok::Family::SystemMono));
        let up = || std::iter::successors(Some(i), |&p| self.tree.node(p).parent());
        let role = |j: usize| self.tree.node(j).role();
        let mut quote = None;
        let mut code_node = None;
        for j in up() {
            match role(j) {
                "heading" => return HtmlBlock::Heading(j, self.tree.node(j).a11y.level.unwrap_or(2).clamp(1, 6) as u8),
                "checkbox" => {
                    if let Some(list) = std::iter::successors(self.tree.node(j).parent(), |&p| self.tree.node(p).parent()).find(|&p| role(p) == "list") {
                        return HtmlBlock::Item { list, item: j, ordered: false, checked: self.tree.node(j).a11y.checked };
                    }
                }
                "listitem" => {
                    let list = std::iter::successors(self.tree.node(j).parent(), |&p| self.tree.node(p).parent()).find(|&p| role(p) == "list").unwrap_or(j);
                    // Ordered when the list sets `list_start`, or its first item's marker is a number.
                    let ordered = self.tree.node(list).a11y.more.as_deref().is_some_and(|m| m.list_start.is_some())
                        || self.tree.first_child(j).map(|c| self.tree.node(c)).filter(|n| n.input.is_none()).and_then(|n| n.text()).is_some_and(|t| { let c = t.content_str(); c.trim_end_matches('.').chars().all(|ch| ch.is_ascii_digit()) && !c.is_empty() });
                    return HtmlBlock::Item { list, item: j, ordered, checked: self.tree.node(j).a11y.checked };
                }
                "cell" | "gridcell" | "columnheader" | "rowheader" => {
                    let ancestors = || std::iter::successors(self.tree.node(j).parent(), |&p| self.tree.node(p).parent());
                    let row = ancestors().find(|&p| role(p) == "row").unwrap_or(j);
                    let table = ancestors().find(|&p| matches!(role(p), "table" | "grid")).unwrap_or(row);
                    let r = role(j);
                    return HtmlBlock::Cell { table, row, cell: j, head: !matches!(r, "cell" | "gridcell"), head_row: r == "columnheader" };
                }
                "code" => { code_node.get_or_insert(j); }
                "blockquote" => { quote.get_or_insert(j); }
                _ => {}
            }
        }
        if let Some(c) = code_node {
            HtmlBlock::Code(c)
        } else if mono {
            HtmlBlock::Code(self.tree.node(i).parent().unwrap_or(i))
        } else if let Some(q) = quote {
            HtmlBlock::Quote(q)
        } else {
            HtmlBlock::Paragraph(i)
        }
    }
}

/// Opens `block`'s elements after `prev`'s closed: a list or table already open stays open.
fn open(out: &mut String, prev: Option<HtmlBlock>, block: HtmlBlock, table_head: &mut Option<bool>) {
    match block {
        HtmlBlock::Heading(_, level) => { write!(out, "<h{level}>").ok(); }
        // Lists open and close in `copy_html`, which nests them.
        HtmlBlock::Item { .. } => {}
        HtmlBlock::Cell { table, row, head, head_row, .. } => {
            let (same_table, same_row) = match prev {
                Some(HtmlBlock::Cell { table: t, row: r, .. }) => (t == table, t == table && r == row),
                _ => (false, false),
            };
            if !same_table { out.push_str("<table>"); }
            if !same_row {
                if *table_head != Some(head_row) {
                    if let Some(was) = table_head.replace(head_row) {
                        out.push_str(if was { "</thead>" } else { "</tbody>" });
                    }
                    out.push_str(if head_row { "<thead>" } else { "<tbody>" });
                }
                out.push_str("<tr>");
            }
            out.push_str(if head { "<th>" } else { "<td>" });
        }
        HtmlBlock::Code(_) => out.push_str("<pre><code>"),
        HtmlBlock::Quote(_) => out.push_str("<blockquote>"),
        HtmlBlock::Paragraph(_) => out.push_str("<p>"),
        HtmlBlock::Raw(_) => {}
    }
}

/// Closes `block`'s elements before `next`'s open: a list or table `next` continues stays open.
fn close(out: &mut String, block: HtmlBlock, next: Option<HtmlBlock>, table_head: &mut Option<bool>) {
    match block {
        HtmlBlock::Heading(_, level) => { write!(out, "</h{level}>").ok(); }
        HtmlBlock::Item { .. } => {}
        HtmlBlock::Cell { table, row, head, .. } => {
            out.push_str(if head { "</th>" } else { "</td>" });
            let (same_table, same_row) = match next {
                Some(HtmlBlock::Cell { table: t, row: r, .. }) => (t == table, t == table && r == row),
                _ => (false, false),
            };
            if !same_row { out.push_str("</tr>"); }
            if !same_table {
                if let Some(was) = table_head.take() {
                    out.push_str(if was { "</thead>" } else { "</tbody>" });
                }
                out.push_str("</table>");
            }
        }
        HtmlBlock::Code(_) => out.push_str("</code></pre>"),
        HtmlBlock::Quote(_) => out.push_str("</blockquote>"),
        HtmlBlock::Paragraph(_) => out.push_str("</p>"),
        HtmlBlock::Raw(_) => {}
    }
}

/// Appends block-level HTML emitted by a demoted rich `TextEdit`, merging adjacent same-kind
/// `</ul><ul>` and `</ol><ol>` seams across consecutive list-item blocks.
fn append_rich_html(out: &mut String, html: &str) {
    for (close_tag, open_tag) in [("</ul>", "<ul>"), ("</ol>", "<ol>")] {
        if out.ends_with(close_tag) && let Some(rest) = html.strip_prefix(open_tag) {
            out.truncate(out.len() - close_tag.len());
            out.push_str(rest);
            return;
        }
    }
    out.push_str(html);
}

use std::cmp::Reverse;
use std::collections::{BTreeSet, BinaryHeap};
use std::fmt::Write;

const MARK_BOLD: u8 = 1 << 0;
const MARK_ITALIC: u8 = 1 << 1;
const MARK_CODE: u8 = 1 << 2;
const MARK_STRIKE: u8 = 1 << 3;

fn add_marks(counts: &mut [usize; 4], bits: u8) {
    for (i, count) in counts.iter_mut().enumerate() {
        if bits & (1 << i) != 0 { *count += 1; }
    }
}

fn sub_marks(counts: &mut [usize; 4], bits: u8) {
    for (i, count) in counts.iter_mut().enumerate() {
        if bits & (1 << i) != 0 { *count -= 1; }
    }
}

/// Bytes `a..b` of `spec` as inline HTML: split where a markup-emitting span, a link or a strike
/// starts or ends, sweeping active intervals in O(N log N) instead of rescanning every span at
/// every boundary.
#[doc(hidden)] pub fn inline_html(spec: &crate::el::TextSpec, a: usize, b: usize) -> String {
    let content = spec.content_str();
    let len = content.len();
    let (a, b) = (a.min(len), b.min(len));
    if spec.redacted || a >= b { return String::new(); }
    let links = &spec.cold.links;
    let strikes = &spec.cold.strikes;
    // A heading's own weight and an italic base style aren't inline markup.
    let emit_bold = spec.style.weight < 600.0;
    let emit_italic = !spec.style.italic;

    let mut cuts: Vec<usize> = vec![a, b];
    let mut marks: Vec<(usize, usize, u8)> = Vec::new();
    for sp in &spec.spans {
        #[cfg(any(test, feature = "test-helpers"))]
        note_span_visit();
        let mut bits = 0u8;
        if emit_bold && sp.weight.is_some_and(|w| w >= 600.0) { bits |= MARK_BOLD; }
        if emit_italic && sp.italic { bits |= MARK_ITALIC; }
        if sp.mono { bits |= MARK_CODE; }
        if bits == 0 { continue; }
        let (start, end) = (sp.start as usize, sp.end as usize);
        if start >= end || end <= a || start >= b { continue; }
        marks.push((start, end, bits));
        cuts.push(start);
        cuts.push(end);
    }
    let styled_strikes = spec.cold.text_decorations.iter()
        .filter(|d| d.decoration_line() == crate::text::DecorationLine::Strikethrough)
        .map(|d| (d.start, d.end));
    for (start, end) in strikes.iter().chain(&spec.cold.double_strikes).map(|&(s, e, _)| (s, e)).chain(styled_strikes) {
        let (start, end) = (start as usize, end as usize);
        if start >= end || end <= a || start >= b { continue; }
        marks.push((start, end, MARK_STRIKE));
        cuts.push(start);
        cuts.push(end);
    }
    let mut link_ranges: Vec<(usize, usize, usize)> = Vec::new();
    for (idx, l) in links.iter().enumerate() {
        let (start, end) = (l.start as usize, l.end as usize);
        if start >= end || end <= a || start >= b { continue; }
        link_ranges.push((start, end, idx));
        cuts.push(start);
        cuts.push(end);
    }

    cuts.retain(|&c| c >= a && c <= b && content.is_char_boundary(c));
    rune_core::sort::sort_usize(&mut cuts);
    cuts.dedup();
    rune_core::sort::small_sort_unstable_by(&mut marks, |a, b| a.0 < b.0);
    rune_core::sort::small_sort_unstable_by(&mut link_ranges, |a, b| a.0 < b.0);

    let mut active_marks: BinaryHeap<Reverse<(usize, u8)>> = BinaryHeap::new();
    let mut mark_counts = [0usize; 4];
    let mut mark_idx = 0usize;

    let mut active_link_ends: BinaryHeap<Reverse<(usize, usize)>> = BinaryHeap::new();
    let mut active_link_ids: BTreeSet<usize> = BTreeSet::new();
    let mut link_idx = 0usize;

    let mut out = String::new();
    let mut href: Option<String> = None;
    for w in cuts.windows(2) {
        let (s, e) = (w[0], w[1]);
        while mark_idx < marks.len() && marks[mark_idx].0 <= s {
            #[cfg(any(test, feature = "test-helpers"))]
            note_span_visit();
            let (_, end, bits) = marks[mark_idx];
            mark_idx += 1;
            if end >= e {
                add_marks(&mut mark_counts, bits);
                active_marks.push(Reverse((end, bits)));
            }
        }
        while let Some(&Reverse((end, bits))) = active_marks.peek() {
            if end < e {
                #[cfg(any(test, feature = "test-helpers"))]
                note_span_visit();
                active_marks.pop();
                sub_marks(&mut mark_counts, bits);
            } else {
                break;
            }
        }
        while link_idx < link_ranges.len() && link_ranges[link_idx].0 <= s {
            let (_, end, idx) = link_ranges[link_idx];
            link_idx += 1;
            if end >= e {
                active_link_ends.push(Reverse((end, idx)));
                active_link_ids.insert(idx);
            }
        }
        while let Some(&Reverse((end, idx))) = active_link_ends.peek() {
            if end < e {
                active_link_ends.pop();
                active_link_ids.remove(&idx);
            } else {
                break;
            }
        }
        let Some(text) = spec.copy_slice(s as u32, e as u32) else { continue };
        if text.is_empty() { continue; }
        let bold = mark_counts[0] > 0;
        let italic = mark_counts[1] > 0;
        let code = mark_counts[2] > 0;
        let struck = mark_counts[3] > 0;
        // The first-listed link here, where its `Link::href` (or a web or mail id) goes.
        let link = active_link_ids.first().and_then(|&idx| spec.resolved_link_href(&links[idx], crate::el::LinkIds::Absolute));
        if href != link {
            if href.is_some() { out.push_str("</a>"); }
            if let Some(h) = &link {
                out.push_str("<a href=\"");
                write_escaped(&mut out, h, false);
                out.push_str("\">");
            }
            href = link;
        }
        if bold { out.push_str("<strong>"); }
        if italic { out.push_str("<em>"); }
        if struck { out.push_str("<s>"); }
        if code { out.push_str("<code>"); }
        write_escaped(&mut out, &text, true);
        if code { out.push_str("</code>"); }
        if struck { out.push_str("</s>"); }
        if italic { out.push_str("</em>"); }
        if bold { out.push_str("</strong>"); }
    }
    if href.is_some() { out.push_str("</a>"); }
    out
}

const HTML_ESCAPE_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    lut[b'&' as usize] = 1;
    lut[b'<' as usize] = 2;
    lut[b'>' as usize] = 3;
    lut[b'"' as usize] = 4;
    lut[b'\n' as usize] = 5;
    lut
};

const HTML_ESCAPES: [&str; 6] = ["", "&amp;", "&lt;", "&gt;", "&quot;", "<br>"];

fn write_escaped(out: &mut String, s: &str, breaks: bool) {
    let max_idx = if breaks { 5 } else { 4 };
    let mut last = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let idx = HTML_ESCAPE_LUT[b as usize];
        if idx == 0 || idx > max_idx {
            continue;
        }
        out.push_str(&s[last..i]);
        out.push_str(HTML_ESCAPES[idx as usize]);
        last = i + 1;
    }
    out.push_str(&s[last..]);
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SPAN_VISITS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_span_visit() {
    SPAN_VISITS.with(|c| c.set(c.get() + 1));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_span_visits<R>(f: impl FnOnce() -> R) -> (R, usize) {
    SPAN_VISITS.with(|c| c.set(0));
    let out = f();
    let count = SPAN_VISITS.with(|c| c.get());
    (out, count)
}
