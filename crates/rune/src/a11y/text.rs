//! Text inside the accessibility tree: a text field's lines as text runs with each
//! character's place, so a reader moves by character, word and line and a magnifier follows
//! the caret; a selectable text's lines likewise; a text's inline links as link nodes; and its
//! named inline icons as images.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code, unused_imports))]

use rune_a11y::{Action as Ak, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection, TextPosition, TextSelection};
use std::borrow::Cow;

use super::node;
use super::tree::{LINK_BASE, Walk, block_id, element_id, icon_id, line_id, lines_box_id, link_id, round};
use crate::el::{Extract, TextSpec};
use crate::runtime::semantic::SemanticView;
use crate::runtime::{caret_index, text_origin};
use crate::text::TextFlow;

#[cfg(test)]
mod custom_tests;
mod line_cache;
mod long_field;
#[cfg(test)]
mod long_field_tests;
mod positioned;
pub(crate) mod runs;
#[cfg(test)]
mod runs_alloc_tests;
mod spelling;
#[cfg(test)]
mod spelling_tests;
#[cfg(test)]
mod tests;
mod uncopied;

pub(crate) use line_cache::{grid_sub_print, hash_input_line_cache_impl};
pub(in crate::a11y) use line_cache::{LineCache, text_sub_print};
pub(in crate::a11y) use long_field::build_lines_box;
pub(crate) use long_field::{
    build_lines_box_impl, lines_box_print, lines_box_print_impl, uses_long_field,
    uses_long_field_impl,
};
pub(super) use runs::{Line, byte_at, lines};
pub(crate) use spelling::{
    field_display_misspelled, field_display_misspelled_in_bands, split_lines_for_spelling,
    split_lines_for_spelling_with,
};

/// Local laid-out lines returned by [`node_lines_local`]: either an owned `Vec<Line>` or a
/// zero-copy `Arc<[Line]>` hit from `A11yTree::line_cache`.
pub(super) enum LocalLines {
    Owned(Vec<Line>),
    Cached(std::sync::Arc<[Line]>),
}

impl std::ops::Deref for LocalLines {
    type Target = [Line];

    #[inline]
    fn deref(&self) -> &[Line] {
        match self {
            Self::Owned(v) => v,
            Self::Cached(a) => a,
        }
    }
}

/// Whether `spec` carries any replaced inline image with an accessible label (`InlineImage::label`).
pub(super) fn has_replaced_labels(spec: &TextSpec) -> bool {
    spec.labelled_images().next().is_some()
}

/// Authored text of `spec` as a reader says it: labelled replaced inline images
/// (`InlineImage::label`) by their labels, without its `El::uncopied` bytes (Markdown's
/// code padding and bidi isolates), and with `El::a11y_replace` / `El::a11y_exclude` applied.
/// A borrow when it has none.
pub(super) fn spoken_text(spec: &TextSpec) -> Cow<'_, str> {
    spoken_text_with(spec, None)
}

pub(super) fn spoken_text_with<'a>(spec: &'a TextSpec, input: Option<&'a crate::el::InputSpec>) -> Cow<'a, str> {
    if !has_replaced_labels(spec)
        && spec.cold.uncopied.is_empty()
        && spec.cold.source_uncopied.is_empty()
        && spec.cold.a11y_replacements.is_empty()
        && spec.cold.source_a11y_replacements.is_empty()
    {
        return Cow::Borrowed(spec.source_text_for(input));
    }
    spoken_slice_with(spec, input, 0, spec.display_str(input).len() as u32)
}

/// Authored text of `spec.content[start..end]` as a reader says it (`spoken_text`).
#[cfg(test)]
pub(super) fn spoken_slice(spec: &TextSpec, start: u32, end: u32) -> Cow<'_, str> {
    spoken_slice_with(spec, None, start, end)
}

pub(crate) fn spoken_slice_with<'a>(spec: &'a TextSpec, input: Option<&'a crate::el::InputSpec>, start: u32, end: u32) -> Cow<'a, str> {
    let content = spec.display_str(input);
    let end = end.min(content.len() as u32);
    let start = start.min(end);
    spec.extract_slice_for(content, start, end, Extract::SPOKEN).unwrap_or_default()
}

/// Text longer than this gets no per-character runs (a reader still gets its whole value). A field
/// past it marks its selection on itself, publishes only its drawn visual lines under an
/// intermediate container, and lets the vendored adapters answer its ranges and boxes on demand.
const RUN_MAX_BYTES: usize = 64 * 1024;
/// Whether a field without runs marks its selection on itself, in its value's UTF-8 bytes. The
/// native macOS, Linux, Android (`rune-a11y`), and Windows adapters read that on demand without
/// materializing per-character `TextRun` nodes for long buffers.
const FIELD_SELECTION: bool = cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android"));

impl Walk {
    pub(super) fn set_run_bounds(&self, node: &mut AkNode, bounds: AkRect, positions: &mut [f32], from_right: bool) {
        let Some(clipped) = self.clip_bounds(bounds, self.shift) else { return };
        // Character positions are relative to the run's leading edge.
        let inset = if from_right { bounds.x1 - clipped.x1 } else { clipped.x0 - bounds.x0 };
        if inset != 0.0 {
            for pos in positions { *pos -= inset as f32; }
        }
        node.set_bounds(clipped);
    }
}

/// Builds each `Role::TextRun` node from `lines`, moving per-character vectors directly when
/// `lines` is owned and cloning only for shared `LineCache` hits.
fn for_each_run(
    lines: LocalLines,
    content: &str,
    node_id: rune_motion::NodeId,
    base: [f64; 2],
    w: &Walk,
    mut emit: impl FnMut(usize, &str, AkId, AkNode, AkRect),
) {
    let mut build = |k: usize,
                     next_continues: bool,
                     l_rect: [f32; 4],
                     l_rtl: bool,
                     l_continues: bool,
                     l_spelling: bool,
                     l_start: usize,
                     val: &str,
                     mut positions: Vec<f32>,
                     lengths: Vec<u8>,
                     widths: Vec<f32>,
                     word_starts: Vec<u8>| {
        let id = line_id(node_id, k);
        let bounds = AkRect {
            x0: round(f64::from(l_rect[0]) + base[0]),
            y0: round(f64::from(l_rect[1]) + base[1]),
            x1: round(f64::from(l_rect[0] + l_rect[2]) + base[0]),
            y1: round(f64::from(l_rect[1] + l_rect[3]) + base[1]),
        };
        let mut run = AkNode::new(Role::TextRun);
        run.set_value(val);
        run.set_text_direction(if l_rtl { TextDirection::RightToLeft } else { TextDirection::LeftToRight });
        if l_continues && k > 0 {
            run.set_previous_on_line(line_id(node_id, k - 1));
        }
        if next_continues {
            run.set_next_on_line(line_id(node_id, k + 1));
        }
        // BiDi runs measure RTL positions from the right, unlike long-field lines.
        w.set_run_bounds(&mut run, bounds, &mut positions, l_rtl);
        run.set_character_lengths(lengths);
        run.set_character_positions(positions);
        run.set_character_widths(widths);
        run.set_word_starts(word_starts);
        if l_spelling {
            run.set_is_spelling_error();
        }
        emit(l_start, val, id, run, bounds);
    };
    match lines {
        LocalLines::Owned(vec) => {
            let mut iter = vec.into_iter().enumerate().peekable();
            while let Some((k, l)) = iter.next() {
                let next_continues = iter.peek().is_some_and(|(_, next)| next.continues_line);
                let Line {
                    range, text, rect, lengths, positions, widths, word_starts, rtl, continues_line, spelling_error, ..
                } = l;
                let val = text.as_deref().unwrap_or_else(|| content.get(range.clone()).unwrap_or_default());
                build(
                    k, next_continues, rect, rtl, continues_line, spelling_error,
                    range.start, val, positions, lengths, widths, word_starts,
                );
            }
        }
        LocalLines::Cached(arc) => {
            for (k, l) in arc.iter().enumerate() {
                let next_continues = arc.get(k + 1).is_some_and(|next| next.continues_line);
                let val = l.text.as_deref().unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default());
                build(
                    k, next_continues, l.rect, l.rtl, l.continues_line, l.spelling_error,
                    l.range.start, val, l.positions.clone(), l.lengths.clone(),
                    l.widths.clone(), l.word_starts.clone(),
                );
            }
        }
    }
}

/// Node `i`'s text as AccessKit sees it: the lines of a field or selectable text, and the
/// links and named inline icons of any text, pushed after it as its children.
pub(super) fn text_nodes(view: SemanticView<'_>, i: usize, w: &Walk, out: &mut Vec<(AkId, AkNode)>) {
    let nodes = view.nodes();
    let n = &nodes[i];
    if n.is_secure() || n.role() == "list-marker" { return; }
    if let Some(g) = n.vis.grid.as_deref() {
        return crate::runtime::hooks::a11y_grid_rows(view, i, g, w, out);
    }
    let Some(spec) = n.text_spec() else { return };
    let me = out.len() - 1;
    let runs = (n.input.is_some() || spec.selectable) && !n.is_secure();
    let long_field = uses_long_field(view, i);
    let found = (!long_field && runs).then(|| node_lines_local(view, i)).flatten();
    if let Some((content, lines)) = found {
        let sel = crate::runtime::hooks::a11y_field_selection(view, i, &content, &lines);
        out.reserve(lines.len());
        let dr = view.drawn()[i];
        let base = [round(f64::from(dr[0]) + w.shift[0]), round(f64::from(dr[1]) + w.shift[1])];
        if !spec.cold.blocks.iter().any(|b| b.is_heading()) {
            for_each_run(lines, &content, n.id, base, w, |_, _, id, run, _| {
                out[me].1.push_child(id);
                out.push((id, run));
            });
        } else {
            struct OpenHeading {
                para: usize,
                level: u8,
                bounds: AkRect,
                label: String,
                runs: Vec<(AkId, AkNode)>,
            }
            let flush_heading = |open: &mut Option<OpenHeading>,
                                 heading_idx: &mut usize,
                                 parent: &mut AkNode,
                                 extras: &mut Vec<(AkId, AkNode)>| {
                let Some(h) = open.take() else { return };
                let hid = block_id(n.id, *heading_idx);
                *heading_idx += 1;
                let mut hnode = AkNode::new(Role::Heading);
                hnode.set_level(usize::from(h.level.saturating_sub(1)));
                let trimmed = h.label.trim_end_matches(['\n', '\r']);
                if !trimmed.is_empty() {
                    hnode.set_label(trimmed);
                }
                if let Some(bounds) = w.clip_bounds(h.bounds, w.shift) { hnode.set_bounds(bounds); }
                for (rid, _) in &h.runs {
                    hnode.push_child(*rid);
                }
                parent.push_child(hid);
                extras.push((hid, hnode));
                extras.extend(h.runs);
            };
            let mut open: Option<OpenHeading> = None;
            let mut heading_idx = 0usize;
            let mut byte_at = 0usize;
            let mut para_idx = 0usize;
            let bytes = content.as_bytes();
            let mut extras: Vec<(AkId, AkNode)> = Vec::with_capacity(lines.len());
            for_each_run(lines, &content, n.id, base, w, |l_start, run_text, id, run, bounds| {
                let start = l_start.min(bytes.len());
                if start < byte_at {
                    byte_at = 0;
                    para_idx = 0;
                }
                while byte_at < start {
                    if bytes[byte_at] == b'\n' {
                        para_idx += 1;
                    }
                    byte_at += 1;
                }
                let blk = spec.cold.blocks.get(para_idx).copied().unwrap_or(crate::edit::Block::Paragraph);
                if let Some(level) = blk.heading_level() {
                    let is_soft = spec.cold.soft_breaks.binary_search(&(para_idx as u32)).is_ok();
                    let continues = open.as_ref().is_some_and(|h| {
                        h.para == para_idx || (is_soft && h.para + 1 == para_idx && h.level == level)
                    });
                    if !continues {
                        flush_heading(&mut open, &mut heading_idx, &mut out[me].1, &mut extras);
                        open = Some(OpenHeading {
                            para: para_idx,
                            level,
                            bounds,
                            label: run_text.to_owned(),
                            runs: vec![(id, run)],
                        });
                    } else if let Some(h) = open.as_mut() {
                        h.para = para_idx;
                        h.bounds = AkRect {
                            x0: h.bounds.x0.min(bounds.x0),
                            y0: h.bounds.y0.min(bounds.y0),
                            x1: h.bounds.x1.max(bounds.x1),
                            y1: h.bounds.y1.max(bounds.y1),
                        };
                        h.label.push_str(run_text);
                        h.runs.push((id, run));
                    }
                } else {
                    flush_heading(&mut open, &mut heading_idx, &mut out[me].1, &mut extras);
                    out[me].1.push_child(id);
                    extras.push((id, run));
                }
            });
            flush_heading(&mut open, &mut heading_idx, &mut out[me].1, &mut extras);
            out.extend(extras);
        }
        if let Some(sel) = sel { out[me].1.set_text_selection(sel); }
    } else if long_field && let Some(input) = n.input.as_deref() {
        // A long field (past `RUN_MAX_BYTES`, waiting paragraphs, or clipped lines): its
        // selection in its value's bytes on the field itself, and one stable child container
        // (`lines_box_id`) holding its drawn visual lines so scrolling updates only that
        // container without rebuilding or copying the field's value.
        if FIELD_SELECTION && let Some((a, f)) = crate::runtime::hooks::a11y_field_display_selection(input, false) {
            let at = |character_index| TextPosition { node: element_id(n.id), character_index };
            out[me].1.set_text_selection(TextSelection { anchor: at(a), focus: at(f) });
        }
        out[me].1.push_child(lines_box_id(n.id));
    } else if FIELD_SELECTION && let Some(input) = n.input.as_deref() {
        if let Some((a, f)) = crate::runtime::hooks::a11y_field_display_selection(input, true) {
            let at = |character_index| TextPosition { node: element_id(n.id), character_index };
            out[me].1.set_text_selection(TextSelection { anchor: at(a), focus: at(f) });
        }
    }
    if spec.redacted { return; }
    let db = view.drawn_box(i);
    let box_base = [round(f64::from(db[0]) + w.shift[0]), round(f64::from(db[1]) + w.shift[1])];
    let local_box = [0.0, 0.0, db[2] - db[0], db[3] - db[1]];
    let boxes = view.link_boxes(i, local_box);
    for (k, l) in spec.cold.links.iter().enumerate() {
        let Some(r) = boxes.iter().filter(|(j, _)| *j == k).fold(None, |u: Option<[f32; 4]>, (_, r)| {
            Some(u.map_or(*r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]))
        }) else { continue };
        let role = crate::a11y::roles::map(l.role, &crate::a11y::roles::RoleCtx {
            pressable: true, focusable: true, input: false, multiline: false, secure: false, scrolls: false, modal: false,
            default_button: false, labelled: true, keyed: true, has_text: true, image: false,
        }).unwrap_or(Role::Link);
        let mut link = AkNode::new(role);
        let words = spoken_slice_with(spec, nodes[i].input.as_deref(), l.start, l.end);
        link.set_label(l.label.as_deref().unwrap_or(words.as_ref()));
        link.set_author_id(l.id.as_str());
        if role == Role::Link
            && let Some(url) = crate::runtime::selection::link_menu::link_url(spec, l)
        {
            link.set_url(url);
        }
        let bounds = AkRect {
            x0: round(f64::from(r[0]) + box_base[0]), y0: round(f64::from(r[1]) + box_base[1]),
            x1: round(f64::from(r[2]) + box_base[0]), y1: round(f64::from(r[3]) + box_base[1]),
        };
        if let Some(bounds) = w.clip_bounds(bounds, w.shift) { link.set_bounds(bounds); }
        let disabled = view.node_disabled(i) || n.inert();
        if disabled { link.set_disabled(); }
        if view.allowed(i) {
            if !disabled && spec.cold.on_link.is_some() { link.add_action(Ak::Click); }
            if view.can_focus(i) { link.add_action(Ak::Focus); }
            if !disabled
                && (spec.cold.on_link_secondary.is_some()
                    || (!view.ancestor_has_secondary_press(i)
                        && crate::runtime::selection::link_menu::link_address(spec, l).is_some()))
            {
                link.add_action(Ak::ShowContextMenu);
            }
        }
        let id = link_id(n.id, k);
        out[me].1.push_child(id);
        out.push((id, link));
    }
    // An inline icon with a name (`InlineIcon::label`): an image where it draws, as
    // `<span role="img" aria-label>` is on a web page.
    for (k, r) in view.inline_icon_boxes(i, local_box) {
        let Some(b) = spec.cold.pills.get(k).and_then(|p| p.bare.as_deref()) else { continue };
        if b.replace.is_some() { continue; }
        let Some(label) = b.label.as_deref() else { continue };
        let mut icon = AkNode::new(Role::Image);
        icon.set_label(label);
        if let Some(help) = b.help.as_deref().filter(|h| *h != label) { icon.set_description(help); }
        let bounds = AkRect {
            x0: round(f64::from(r[0]) + box_base[0]), y0: round(f64::from(r[1]) + box_base[1]),
            x1: round(f64::from(r[2]) + box_base[0]), y1: round(f64::from(r[3]) + box_base[1]),
        };
        if let Some(bounds) = w.clip_bounds(bounds, w.shift) { icon.set_bounds(bounds); }
        let id = icon_id(n.id, k);
        out[me].1.push_child(id);
        out.push((id, icon));
    }
}

/// A terminal grid's rows as its text lines, top to bottom: each row's text (its pinned
/// cells in their columns) with every character's place on the cell grid, so a reader moves
/// through the screen by character, word and line.
pub(crate) fn grid_rows(view: SemanticView<'_>, i: usize, g: &crate::el::grid::Grid, w: &Walk, out: &mut Vec<(AkId, AkNode)>) {
    let n = &view.nodes()[i];
    let me = out.len() - 1;
    let r = view.drawn()[i];
    let base = [round(f64::from(r[0]) + w.shift[0]), round(f64::from(r[1]) + w.shift[1])];
    let [cw, ch] = g.cell;
    let shown = g.rows.len().min((r[3] / ch.max(1.0)).ceil() as usize);
    let max_runs = LINK_BASE as usize - 2;
    let mut run_idx = 0usize;
    let mut row_lines = Vec::new();
    for (k, row) in g.rows.iter().take(shown).enumerate() {
        if run_idx >= max_runs {
            break;
        }
        let (mut text, mut places) = row.reading();
        let mut read = places.len();
        let y = k as f32 * ch;
        // A row's line ends in a line break, as a text field's does, so a reader's text
        // calls (and braille, and say-all) keep rows apart; a wrapped row runs on into the
        // next. The break takes no room, at the row's end.
        let end = places.iter().rev().find(|&&(_, w)| w != 0).map_or(0, |&(c, w)| c.saturating_add(w));
        if !row.wraps && k + 1 < shown {
            text.push('\n');
            places.push((end, 0));
        }
        // A wrapped row keeps the spaces at its end: they are the line's, between its words
        // ("echo" at the edge, "ab" on the next row), stopping before a wrap spacer if set.
        if row.wraps {
            let pad_end = g.cols.saturating_sub(u16::from(row.wrap_spacer));
            text.extend((end..pad_end).map(|_| ' '));
            places.extend((end..pad_end).map(|col| (col, 1)));
            read = places.len();
        }
        let lengths: Vec<u8> = text.chars().map(|ch| ch.len_utf8() as u8).collect();
        let positions: Vec<f32> = places.iter().map(|&(col, _)| f32::from(col) * cw).collect();
        let widths: Vec<f32> = places.iter().map(|&(_, span)| f32::from(span) * cw).collect();
        let (vis_text, vis_lengths) = runs::strip_trailing_break(&text, &lengths);
        let mut word_starts = rune_text::segmenter::word_starts_for_lengths(vis_text, vis_lengths);
        if run_idx > 0
            && vis_text.chars().next().is_some_and(|c| !c.is_whitespace())
            && word_starts.first() != Some(&0)
        {
            word_starts.insert(0, 0);
        }
        let range = 0..text.len();
        row_lines.clear();
        runs::push_chunked_line(
            Line {
                range,
                text: Some(text),
                raw_offsets: None,
                rect: [0.0, y, f32::from(g.cols) * cw, ch],
                lengths,
                positions,
                widths,
                word_starts,
                rtl: false,
                continues_line: false,
                spelling_error: false,
            },
            "",
            &mut row_lines,
        );
        let emit_len = row_lines.len().min(max_runs - run_idx);
        let first_run = run_idx;
        for (ci, l) in row_lines.drain(..emit_len).enumerate() {
            let id = line_id(n.id, first_run + ci);
            let mut run = AkNode::new(Role::TextRun);
            run.set_text_direction(TextDirection::LeftToRight);
            let bounds = AkRect {
                x0: round(f64::from(l.rect[0]) + base[0]),
                y0: round(f64::from(l.rect[1]) + base[1]),
                x1: round(f64::from(l.rect[0] + l.rect[2]) + base[0]),
                y1: round(f64::from(l.rect[1] + l.rect[3]) + base[1]),
            };
            if l.continues_line && ci > 0 {
                run.set_previous_on_line(line_id(n.id, first_run + ci - 1));
            }
            if ci + 1 < emit_len {
                run.set_next_on_line(line_id(n.id, first_run + ci + 1));
            }
            let mut positions = l.positions;
            w.set_run_bounds(&mut run, bounds, &mut positions, false);
            run.set_character_lengths(l.lengths);
            run.set_character_positions(positions);
            run.set_character_widths(l.widths);
            run.set_word_starts(l.word_starts);
            run.set_value(l.text.unwrap_or_default());
            out[me].1.push_child(id);
            out.push((id, run));
        }
        // The cursor's cell is the caret, so a reader follows typing and output.
        if emit_len > 0 && let Some((col, _)) = g.caret.filter(|c| usize::from(c.1) == k) {
            // Past the text, the caret sits before the line break, at the row's end.
            let target = crate::el::GridRow::char_at(&places[..read], col);
            let mut off = 0usize;
            let caret_pos = out[out.len() - emit_len..].iter().enumerate().find_map(|(ci, (id, run))| {
                let len = run.character_lengths().len();
                if target < off + len || ci + 1 == emit_len {
                    Some(TextPosition { node: *id, character_index: (target - off).min(len) })
                } else {
                    off += len;
                    None
                }
            });
            if let Some(at) = caret_pos {
                out[me].1.set_text_selection(TextSelection { anchor: at, focus: at });
            }
        }
        run_idx += emit_len;
    }
}

/// What node `i` draws as text: none for a secure node, else a field's display text or the
/// element's content.
fn drawn_text<'a>(view: SemanticView<'a>, i: usize) -> Option<Cow<'a, str>> {
    let n = &view.nodes()[i];
    if n.is_secure() { return None; }
    match n.input.as_deref() {
        Some(input) => crate::runtime::hooks::a11y_input_drawn_text(input),
        None => n.text_spec().map(|t| Cow::Borrowed(t.content_str())),
    }
}

pub(crate) fn input_drawn_text_impl<'a>(input: &'a crate::el::InputSpec) -> Cow<'a, str> {
    if input.edit.preedit().is_none() && !input.edit.has_display_transforms() {
        Cow::Borrowed(input.edit.text.as_str())
    } else {
        Cow::Owned(input.edit.display().0)
    }
}

fn drawn_len(view: SemanticView<'_>, i: usize) -> Option<usize> {
    let n = &view.nodes()[i];
    if n.is_secure() { return None; }
    match n.input.as_deref() {
        Some(input) => crate::runtime::hooks::a11y_input_drawn_len(n.text_spec(), input),
        None => n.text_spec().map(|t| t.content_str().len()),
    }
}

pub(crate) fn input_drawn_len_impl(spec: Option<&TextSpec>, input: &crate::el::InputSpec) -> Option<usize> {
    if input.edit.has_display_transforms() {
        spec.map(|t| t.display_str(Some(input)).len()).or_else(|| Some(input.edit.display().0.len()))
    } else {
        match input.edit.preedit() {
            None => Some(input.edit.text.len()),
            Some((pre, _)) => {
                let (a, b) = input.edit.range();
                Some(input.edit.text.len().saturating_sub(b.saturating_sub(a)) + pre.len())
            }
        }
    }
}

/// Node `i`'s text origin in drawn points (or relative to `[0, 0]` when `local` is true) and
/// its layout-px-per-drawn-point scale `s / z`, using the same `text_x` and single-line scroll
/// rule as paint and `links::origin`.
fn node_text_origin_with(view: SemanticView<'_>, i: usize, spec: &TextSpec, layout: TextFlow<'_>, local: bool) -> ([f32; 2], f32) {
    let n = &view.nodes()[i];
    let s = view.scale();
    let z = view.drawn_scale().get(i).copied().unwrap_or(1.0).max(1e-4);
    let r = view.drawn()[i];
    let rect = if local { [0.0, 0.0, r[2], r[3]] } else { [r[0], r[1], r[0] + r[2], r[1] + r[3]] };
    let [mut x, y] = text_origin(view.node_inset(n), spec, layout, rect, s, z);
    if n.input.as_deref().is_some_and(|inp| inp.single_line) {
        x -= view.input_scroll(&n.path).unwrap_or(0.0) * z;
    }
    ([x, y], s / z)
}

/// Node `i`'s text origin in drawn points and its layout-px-per-drawn-point scale `s / z`.
pub(super) fn node_text_origin(view: SemanticView<'_>, i: usize, spec: &TextSpec, layout: TextFlow<'_>) -> ([f32; 2], f32) {
    node_text_origin_with(view, i, spec, layout, false)
}

/// Node `i`'s laid-out lines, in points in its scroll viewport's content space (before the
/// walk's shift).
#[cfg(test)]
pub(crate) fn node_lines<'a>(view: SemanticView<'a>, i: usize) -> Option<(Cow<'a, str>, Vec<Line>)> {
    node_lines_with(view, i, false)
}

/// Node `i`'s laid-out lines relative to the node's own top-left origin `[0, 0]`, so `text_nodes`
/// can add container-local `base` in `f64` without `f32` translation drift. Caches plain shaped
/// `TextLayout` results (`n.input.is_none()`, non-positioned, non-long-field) in
/// `A11yTree::line_cache`.
pub(super) fn node_lines_local<'a>(
    view: SemanticView<'a>,
    i: usize,
) -> Option<(Cow<'a, str>, LocalLines)> {
    if uses_long_field(view, i) {
        return None;
    }
    let n = &view.nodes()[i];
    let spec = n.text_spec()?;
    if n.elided.is_some() {
        return None;
    }
    if n.input.is_none() && spec.positioned().is_none() {
        let tl = n.text_layout()?;
        if !spec.by_line && matches!(tl, crate::text::TextLayout::Paragraphs(p) if p.waiting()) {
            return None;
        }
        let layout = tl.view();
        let content = drawn_text(view, i)?;
        if !spec.by_line && content.len() > RUN_MAX_BYTES {
            return None;
        }
        let (origin, px) = node_text_origin_with(view, i, spec, layout, true);
        let r = view.drawn()[i];
        let cache_key = view.a11y().map(|_| {
            line_cache::LineCacheKey::new(n, spec, tl, content.len(), [r[2], r[3]], origin, px)
        });
        if let (Some(tree), Some(key)) = (view.a11y(), cache_key.as_ref())
            && let Ok(mut cache) = tree.line_cache.try_borrow_mut()
            && let Some(cached) = cache.get(key)
        {
            return Some((content, LocalLines::Cached(cached)));
        }
        if runs::layout_end_byte(layout, &content) != Some(content.len()) {
            return None;
        }
        let mut lines = lines(layout, &content, &spec.cold.pills, px, origin);
        if lines.len() > (LINK_BASE as usize - 2)
            || lines.iter().map(|l| l.range.len()).sum::<usize>() != content.len()
        {
            return None;
        }
        if !spec.cold.uncopied.is_empty() || !spec.cold.a11y_replacements.is_empty() {
            uncopied::strip_lines(&content, spec, &mut lines);
        }
        lines = runs::chunk_lines(&content, lines);
        if lines.len() > (LINK_BASE as usize - 2) {
            return None;
        }
        if let (Some(tree), Some(key)) = (view.a11y(), cache_key) {
            let arc: std::sync::Arc<[Line]> = std::sync::Arc::from(lines);
            if let Ok(mut cache) = tree.line_cache.try_borrow_mut() {
                cache.insert(key, std::sync::Arc::clone(&arc));
            }
            return Some((content, LocalLines::Cached(arc)));
        }
        return Some((content, LocalLines::Owned(lines)));
    }
    node_lines_with(view, i, true).map(|(c, l)| (c, LocalLines::Owned(l)))
}

fn node_lines_with<'a>(view: SemanticView<'a>, i: usize, local: bool) -> Option<(Cow<'a, str>, Vec<Line>)> {
    if uses_long_field(view, i) { return None; }
    let n = &view.nodes()[i];
    let spec = n.text_spec()?;
    if n.elided.is_some() { return None; }
    if let Some(pt) = spec.positioned() {
        let r = view.drawn()[i];
        let z = view.drawn_scale().get(i).copied().unwrap_or(1.0).max(1e-4);
        let win_box = if local { [0.0, 0.0, r[2], r[3]] } else { [r[0], r[1], r[0] + r[2], r[1] + r[3]] };
        let tf = crate::runtime::selection::positioned::PositionedTransform::from_window_box(
            view.node_inset(n),
            pt,
            win_box,
            z,
        );
        let mut lines = positioned::positioned_lines(pt, tf)?;
        if n.input.is_none() && (!spec.cold.uncopied.is_empty() || !spec.cold.a11y_replacements.is_empty()) {
            uncopied::strip_lines(pt.text(), spec, &mut lines);
        }
        lines = runs::chunk_lines(pt.text(), lines);
        if lines.len() > LINK_BASE as usize - 2 {
            return None;
        }
        return Some((Cow::Borrowed(pt.text()), lines));
    }
    let tl = n.text_layout()?;
    // A field the app lays out: its lines as the app says they are drawn.
    if let Some(g) = n.input.as_deref().and_then(|inp| inp.geometry.as_deref()) {
        let content = drawn_text(view, i)?;
        let (r, z) = (view.drawn()[i], view.drawn_scale().get(i).copied().unwrap_or(1.0).max(1e-4));
        let origin = if local { [0.0, 0.0] } else { [r[0], r[1]] };
        let mut lines = runs::geometry_lines(g, &content, origin, z);
        // In order, end to end, from the start to the end: anything else isn't the text.
        let covers = lines.first().is_some_and(|l| l.range.start == 0)
            && lines.last().is_some_and(|l| l.range.end == content.len())
            && lines.windows(2).all(|w| w[0].range.end == w[1].range.start);
        if !covers || lines.is_empty() || lines.len() > LINK_BASE as usize - 2 {
            return None;
        }
        let misspelled = crate::runtime::hooks::a11y_field_display_misspelled(view, i, &content);
        if !misspelled.is_empty() {
            lines = crate::runtime::hooks::a11y_split_lines_for_spelling(&content, lines, &misspelled, LINK_BASE as usize - 2);
        }
        return Some((content, lines));
    }
    if !spec.by_line && matches!(tl, crate::text::TextLayout::Paragraphs(p) if p.waiting()) {
        return None;
    }
    let layout = tl.view();
    let content = drawn_text(view, i)?;
    if (!spec.by_line && content.len() > RUN_MAX_BYTES)
        || runs::layout_end_byte(layout, &content) != Some(content.len())
    {
        return None;
    }
    let (origin, px) = node_text_origin_with(view, i, spec, layout, local);
    let mut lines = lines(layout, &content, &spec.cold.pills, px, origin);
    // `line_id` holds up to `LINK_BASE - 2` (`32,766`) runs per node; if a block exceeds that
    // or its runs don't cover `content`, publish its whole value/label without `TextRun`s.
    if lines.len() > (LINK_BASE as usize - 2)
        || lines.iter().map(|l| l.range.len()).sum::<usize>() != content.len()
    {
        return None;
    }
    if n.input.is_none() && (!spec.cold.uncopied.is_empty() || !spec.cold.a11y_replacements.is_empty()) {
        uncopied::strip_lines(&content, spec, &mut lines);
    } else if n.input.is_some() && !n.is_secure() {
        let misspelled = crate::runtime::hooks::a11y_field_display_misspelled(view, i, &content);
        if !misspelled.is_empty() {
            lines = crate::runtime::hooks::a11y_split_lines_for_spelling(&content, lines, &misspelled, LINK_BASE as usize - 2);
        }
    }
    lines = runs::chunk_lines(&content, lines);
    if lines.len() > (LINK_BASE as usize - 2) {
        return None;
    }
    Some((content, lines))
}

pub(crate) fn field_display_selection_impl(
    input: &crate::el::InputSpec,
    check_secure: bool,
) -> Option<(usize, usize)> {
    if check_secure && input.edit.is_secure() {
        return None;
    }
    Some((input.edit.display_index(input.edit.anchor), input.edit.display_index(input.edit.focus)))
}

/// A field's caret or selection, in its lines.
pub(crate) fn field_selection_impl(view: SemanticView<'_>, i: usize, content: &str, lines: &[Line]) -> Option<TextSelection> {
    let n = &view.nodes()[i];
    if n.is_secure() { return None; }
    let input = n.input.as_deref()?;
    let edit = &input.edit;
    let (anchor, focus) = if edit.preedit().is_some() {
        let caret = caret_index(edit, content);
        (caret, caret)
    } else {
        (edit.display_index(edit.anchor), edit.display_index(edit.focus))
    };
    let at = |byte: usize| runs::position(lines, byte).map(|(k, c)| TextPosition { node: line_id(n.id, k), character_index: c });
    Some(TextSelection { anchor: at(anchor)?, focus: at(focus)? })
}

/// Active caret or selection for focused caret-browsing host `host`, referencing the
/// mounted `Role::TextRun` children of its anchor and focus text nodes.
pub(super) fn caret_selection(view: SemanticView<'_>, host: usize) -> Option<TextSelection> {
    let (h, ai, a_byte, fi, f_byte) = view.caret_browse_endpoints()?;
    if h != host || !node::in_tree(view, ai) || !node::in_tree(view, fi) {
        return None;
    }
    let nodes = view.nodes();
    let pos_in = |ni: usize, byte: usize| -> Option<TextPosition> {
        let (_, lines) = node_lines_local(view, ni)?;
        let (k, c) = runs::position(&lines, byte)?;
        Some(TextPosition { node: line_id(nodes[ni].id, k), character_index: c })
    };
    Some(TextSelection { anchor: pos_in(ai, a_byte)?, focus: pos_in(fi, f_byte)? })
}

/// Implicit active-descendant row node for a focused `El::caret_row_stops(true)` host when
/// no explicit `El::active_descendant` is set: prefers the mounted row container when it
/// appears in the accessibility tree, falling back to the focus text node so AccessKit never
/// receives a dangling id.
pub(crate) fn caret_active_descendant(view: SemanticView<'_>, host: usize) -> Option<usize> {
    let n = &view.nodes()[host];
    if !view.is_caret_row_stops_host(n) || n.is_secure() {
        return None;
    }
    let (h, _, _, fi, _) = view.caret_browse_endpoints()?;
    if h != host {
        return None;
    }
    view.caret_row_owner(host, fi)
        .filter(|&r| node::in_tree(view, r))
        .or_else(|| node::in_tree(view, fi).then_some(fi))
}

/// The value and state a text field adds to its node.
#[inline]
pub(super) fn input_props(view: SemanticView<'_>, i: usize, input: &crate::el::InputSpec, node: &mut AkNode) {
    crate::runtime::hooks::a11y_input_props(view, i, input, node);
}

pub(crate) fn input_props_impl(view: SemanticView<'_>, i: usize, input: &crate::el::InputSpec, node: &mut AkNode) {
    let n = &view.nodes()[i];
    if !input.placeholder.is_empty() { node.set_placeholder(input.placeholder.as_str()); }
    if !n.is_secure() {
        let spoken = n.text_spec()
            .filter(|t| input.edit.preedit().is_none() && has_replaced_labels(t))
            .map(|t| spoken_text_with(t, Some(input)));
        if let Some(s) = spoken {
            node.set_value(s.as_ref());
        } else if input.edit.has_display_transforms() {
            node.set_value(input.edit.display_plain());
        } else {
            node.set_value(input.edit.text.as_str());
        }
    }
    if input.access.is_none() || view.is_node_read_only(i) { node.set_read_only(); }
}
