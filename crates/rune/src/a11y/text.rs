//! Text inside the accessibility tree: a text field's lines as text runs with each
//! character's place, so a reader moves by character, word and line and a magnifier follows
//! the caret; a selectable text's lines likewise; a text's inline links as link nodes; and its
//! named inline icons as images.

use accesskit::{Action as Ak, Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection, TextPosition, TextSelection};
use std::borrow::Cow;

use super::tree::{LINK_BASE, Walk, block_id, element_id, icon_id, line_id, lines_box_id, link_id, round};
use crate::el::{Extract, TextSpec};
use crate::runtime::{RuntimeCore, caret_index, text_origin};
use crate::text::TextFlow;

mod long_field;
#[cfg(test)]
mod long_field_tests;
mod positioned;
pub(crate) mod runs;
#[cfg(test)]
mod tests;
mod uncopied;

pub(super) use runs::{Line, byte_at, lines};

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

pub(super) fn spoken_slice_with<'a>(spec: &'a TextSpec, input: Option<&'a crate::el::InputSpec>, start: u32, end: u32) -> Cow<'a, str> {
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
/// vendored Windows, macOS, and Linux AT-SPI (`accesskit_atspi_common`) adapters read that on
/// demand without materializing per-character `TextRun` nodes for long buffers.
const FIELD_SELECTION: bool = cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux"));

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

impl RuntimeCore {
    /// Node `i`'s text as AccessKit sees it: the lines of a field or selectable text, and the
    /// links and named inline icons of any text, pushed after it as its children.
    pub(super) fn a11y_text_nodes(&self, i: usize, w: &Walk, out: &mut Vec<(AkId, AkNode)>) {
        let n = &self.tree.nodes[i];
        if n.is_secure() || n.role == "list-marker" { return; }
        if let Some(g) = n.vis.grid.as_deref() {
            return self.a11y_grid_rows(i, g, w, out);
        }
        let Some(spec) = n.text.as_deref() else { return };
        let me = out.len() - 1;
        let runs = (n.input.is_some() || spec.selectable) && !n.is_secure();
        let long_field = self.a11y_uses_long_field(i);
        let found = (!long_field && runs).then(|| self.a11y_lines(i)).flatten();
        if let Some((content, lines)) = found {
            let make_run = |k: usize, l: &Line| -> (AkId, AkNode, AkRect) {
                let id = line_id(n.id, k);
                let bounds = AkRect {
                    x0: round(f64::from(l.rect[0]) + w.shift[0]), y0: round(f64::from(l.rect[1]) + w.shift[1]),
                    x1: round(f64::from(l.rect[0] + l.rect[2]) + w.shift[0]), y1: round(f64::from(l.rect[1] + l.rect[3]) + w.shift[1]),
                };
                let mut run = AkNode::new(Role::TextRun);
                run.set_value(l.text.as_deref().unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default()));
                run.set_text_direction(if l.rtl { TextDirection::RightToLeft } else { TextDirection::LeftToRight });
                if l.continues_line && k > 0 {
                    run.set_previous_on_line(line_id(n.id, k - 1));
                }
                if lines.get(k + 1).is_some_and(|next| next.continues_line) {
                    run.set_next_on_line(line_id(n.id, k + 1));
                }
                let mut positions = l.positions.clone();
                // BiDi runs measure RTL positions from the right, unlike long-field lines.
                w.set_run_bounds(&mut run, bounds, &mut positions, l.rtl);
                run.set_character_lengths(l.lengths.clone());
                run.set_character_positions(positions);
                run.set_character_widths(l.widths.clone());
                run.set_word_starts(l.word_starts.clone());
                (id, run, bounds)
            };
            if !spec.cold.blocks.iter().any(|b| b.is_heading()) {
                for (k, l) in lines.iter().enumerate() {
                    let (id, run, _) = make_run(k, l);
                    out[me].1.push_child(id);
                    out.push((id, run));
                }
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
                let mut extras: Vec<(AkId, AkNode)> = Vec::new();
                for (k, l) in lines.iter().enumerate() {
                    let start = l.range.start.min(bytes.len());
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
                    let (id, run, bounds) = make_run(k, l);
                    let run_text = l.text.as_deref().unwrap_or_else(|| content.get(l.range.clone()).unwrap_or_default());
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
                }
                flush_heading(&mut open, &mut heading_idx, &mut out[me].1, &mut extras);
                out.extend(extras);
            }
            if let Some(sel) = self.a11y_selection(i, &content, &lines) { out[me].1.set_text_selection(sel); }
        } else if long_field && let Some(input) = n.input.as_deref() {
            // A long field (past `RUN_MAX_BYTES`, waiting paragraphs, or clipped lines): its
            // selection in its value's bytes on the field itself, and one stable child container
            // (`lines_box_id`) holding its drawn visual lines so scrolling updates only that
            // container without rebuilding or copying the field's value.
            if FIELD_SELECTION {
                let at = |character_index| TextPosition { node: element_id(n.id), character_index };
                let (a, f) = (input.edit.display_index(input.edit.anchor), input.edit.display_index(input.edit.focus));
                out[me].1.set_text_selection(TextSelection { anchor: at(a), focus: at(f) });
            }
            out[me].1.push_child(lines_box_id(n.id));
        } else if FIELD_SELECTION && let Some(input) = n.input.as_deref() && !input.edit.is_secure() {
            let at = |character_index| TextPosition { node: element_id(n.id), character_index };
            let (a, f) = (input.edit.display_index(input.edit.anchor), input.edit.display_index(input.edit.focus));
            out[me].1.set_text_selection(TextSelection { anchor: at(a), focus: at(f) });
        }
        if spec.redacted { return; }
        let boxes = self.link_boxes(i, self.drawn_box(i));
        for (k, l) in spec.cold.links.iter().enumerate() {
            let Some(r) = boxes.iter().filter(|(j, _)| *j == k).fold(None, |u: Option<[f32; 4]>, (_, r)| {
                Some(u.map_or(*r, |u| [u[0].min(r[0]), u[1].min(r[1]), u[2].max(r[2]), u[3].max(r[3])]))
            }) else { continue };
            let role = crate::a11y::roles::map(l.role, &crate::a11y::roles::RoleCtx {
                pressable: true, focusable: true, input: false, multiline: false, secure: false, scrolls: false, modal: false,
                default_button: false, labelled: true, keyed: true, has_text: true, image: false,
            }).unwrap_or(Role::Link);
            let mut link = AkNode::new(role);
            let words = spoken_slice_with(spec, self.tree.nodes[i].input.as_deref(), l.start, l.end);
            link.set_label(l.label.as_deref().unwrap_or(words.as_ref()));
            link.set_author_id(l.id.as_str());
            if role == Role::Link
                && let Some(url) = crate::runtime::selection::link_menu::link_url(spec, l)
            {
                link.set_url(url);
            }
            let bounds = AkRect {
                x0: round(f64::from(r[0]) + w.shift[0]), y0: round(f64::from(r[1]) + w.shift[1]),
                x1: round(f64::from(r[2]) + w.shift[0]), y1: round(f64::from(r[3]) + w.shift[1]),
            };
            if let Some(bounds) = w.clip_bounds(bounds, w.shift) { link.set_bounds(bounds); }
            let disabled = self.node_disabled(i) || n.inert;
            if disabled { link.set_disabled(); }
            if self.allowed(i) {
                if !disabled && spec.cold.on_link.is_some() { link.add_action(Ak::Click); }
                if self.can_focus(i) { link.add_action(Ak::Focus); }
                if !disabled
                    && (spec.cold.on_link_secondary.is_some()
                        || (!self.ancestor_has_secondary_press(i)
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
        for (k, r) in self.inline_icon_boxes(i, self.drawn_box(i)) {
            let Some(b) = spec.cold.pills.get(k).and_then(|p| p.bare.as_deref()) else { continue };
            if b.replace.is_some() { continue; }
            let Some(label) = b.label.as_deref() else { continue };
            let mut icon = AkNode::new(Role::Image);
            icon.set_label(label);
            if let Some(help) = b.help.as_deref().filter(|h| *h != label) { icon.set_description(help); }
            let bounds = AkRect {
                x0: round(f64::from(r[0]) + w.shift[0]), y0: round(f64::from(r[1]) + w.shift[1]),
                x1: round(f64::from(r[2]) + w.shift[0]), y1: round(f64::from(r[3]) + w.shift[1]),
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
    fn a11y_grid_rows(&self, i: usize, g: &crate::el::grid::Grid, w: &Walk, out: &mut Vec<(AkId, AkNode)>) {
        let n = &self.tree.nodes[i];
        let me = out.len() - 1;
        let r = self.paint.drawn[i];
        let [cw, ch] = g.cell;
        let shown = g.rows.len().min((r[3] / ch.max(1.0)).ceil() as usize);
        for (k, row) in g.rows.iter().take(shown).enumerate() {
            let (mut text, mut places) = row.reading();
            let read = places.len();
            let y = r[1] + k as f32 * ch;
            // A row's line ends in a line break, as a text field's does, so a reader's text
            // calls (and braille, and say-all) keep rows apart; a wrapped row runs on into the
            // next. The break takes no room, at the row's end.
            let end = places.last().map_or(0, |&(c, w)| c + w.max(1));
            if !row.wraps && k + 1 < shown {
                text.push('\n');
                places.push((end, 0));
            }
            // A wrapped row keeps the spaces at its end: they are the line's, between its words
            // ("echo" at the edge, "ab" on the next row).
            if row.wraps {
                text.extend((end..g.cols).map(|_| ' '));
                places.extend((end..g.cols).map(|col| (col, 1)));
            }
            let mut run = AkNode::new(Role::TextRun);
            let bounds = AkRect {
                x0: round(f64::from(r[0]) + w.shift[0]), y0: round(f64::from(y) + w.shift[1]),
                x1: round(f64::from(r[0] + f32::from(g.cols) * cw) + w.shift[0]), y1: round(f64::from(y + ch) + w.shift[1]),
            };
            let mut positions: Vec<_> = places.iter().map(|&(col, _)| f32::from(col) * cw).collect();
            w.set_run_bounds(&mut run, bounds, &mut positions, false);
            run.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
            run.set_character_positions(positions);
            run.set_character_widths(places.iter().map(|&(_, span)| f32::from(span) * cw).collect::<Vec<_>>());
            let chars: Vec<char> = text.chars().collect();
            let starts: Vec<u8> = (0..chars.len())
                .filter(|&c| !chars[c].is_whitespace() && (c == 0 || chars[c - 1].is_whitespace()))
                .map(|c| c.min(255) as u8)
                .collect();
            run.set_word_starts(starts);
            let id = line_id(n.id, k);
            // The cursor's cell is the caret, so a reader follows typing and output.
            if let Some((col, _)) = g.caret.filter(|c| usize::from(c.1) == k) {
                // Past the text, the caret sits before the line break, at the row's end.
                let at = TextPosition { node: id, character_index: crate::el::GridRow::char_at(&places[..read], col) };
                out[me].1.set_text_selection(TextSelection { anchor: at, focus: at });
            }
            run.set_value(text);
            out[me].1.push_child(id);
            out.push((id, run));
        }
    }

    /// What node `i` draws as text: none for a secure node, else a field's display text or the
    /// element's content.
    fn a11y_drawn_text(&self, i: usize) -> Option<Cow<'_, str>> {
        let n = &self.tree.nodes[i];
        if n.is_secure() { return None; }
        match n.input.as_deref() {
            Some(input) if input.edit.preedit().is_none() && !input.edit.has_display_transforms() => Some(Cow::Borrowed(input.edit.text.as_str())),
            Some(input) => Some(Cow::Owned(input.edit.display().0)),
            None => n.text.as_deref().map(|t| Cow::Borrowed(t.content_str())),
        }
    }

    fn a11y_drawn_len(&self, i: usize) -> Option<usize> {
        let n = &self.tree.nodes[i];
        if n.is_secure() { return None; }
        match n.input.as_deref() {
            Some(input) if input.edit.has_display_transforms() => {
                n.text.as_deref().map(|t| t.display_str(Some(input)).len()).or_else(|| Some(input.edit.display().0.len()))
            }
            Some(input) => match input.edit.preedit() {
                None => Some(input.edit.text.len()),
                Some((pre, _)) => {
                    let (a, b) = input.edit.range();
                    Some(input.edit.text.len().saturating_sub(b.saturating_sub(a)) + pre.len())
                }
            },
            None => n.text.as_deref().map(|t| t.content_str().len()),
        }
    }

    /// Node `i`'s text origin in drawn points and its layout-px-per-drawn-point scale `s / z`,
    /// using the same `text_x` and single-line scroll rule as paint and `links::origin`.
    pub(super) fn a11y_text_origin(&self, i: usize, spec: &TextSpec, layout: TextFlow<'_>) -> ([f32; 2], f32) {
        let n = &self.tree.nodes[i];
        let s = self.env.scale;
        let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
        let r = self.paint.drawn[i];
        let [mut x, y] = text_origin(n, spec, layout, [r[0], r[1], r[0] + r[2], r[1] + r[3]], s, z);
        if n.input.as_deref().is_some_and(|inp| inp.single_line) {
            x -= self.edit.input_scroll.get(&n.path).copied().unwrap_or(0.0) * z;
        }
        ([x, y], s / z)
    }

    /// Node `i`'s laid-out lines, in points in its scroll viewport's content space (before the
    /// walk's shift).
    pub(super) fn a11y_lines(&self, i: usize) -> Option<(Cow<'_, str>, Vec<Line>)> {
        if self.a11y_uses_long_field(i) { return None; }
        let n = &self.tree.nodes[i];
        let spec = n.text.as_deref()?;
        if n.elided.is_some() { return None; }
        if let Some(pt) = spec.positioned() {
            let r = self.paint.drawn[i];
            let z = self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4);
            let tf = crate::runtime::selection::positioned::PositionedTransform::from_window_box(
                n,
                pt,
                [r[0], r[1], r[0] + r[2], r[1] + r[3]],
                z,
            );
            let mut lines = positioned::positioned_lines(pt, tf)?;
            if n.input.is_none() && (!spec.cold.uncopied.is_empty() || !spec.cold.a11y_replacements.is_empty()) {
                uncopied::strip_lines(pt.text(), spec, &mut lines);
            }
            return Some((Cow::Borrowed(pt.text()), lines));
        }
        let tl = n.text_layout.as_ref()?;
        // A field the app lays out: its lines as the app says they are drawn.
        if let Some(g) = n.input.as_deref().and_then(|inp| inp.geometry.as_deref()) {
            let content = self.a11y_drawn_text(i)?;
            let (r, z) = (self.paint.drawn[i], self.paint.drawn_scale.get(i).copied().unwrap_or(1.0).max(1e-4));
            let lines = runs::geometry_lines(g, &content, [r[0], r[1]], z);
            // In order, end to end, from the start to the end: anything else isn't the text.
            let covers = lines.first().is_some_and(|l| l.range.start == 0)
                && lines.last().is_some_and(|l| l.range.end == content.len())
                && lines.windows(2).all(|w| w[0].range.end == w[1].range.start);
            return (covers && !lines.is_empty() && lines.len() <= LINK_BASE as usize - 2).then_some((content, lines));
        }
        if !spec.by_line && matches!(tl, crate::text::TextLayout::Paragraphs(p) if p.waiting()) {
            return None;
        }
        let layout = tl.view();
        let content = self.a11y_drawn_text(i)?;
        if (!spec.by_line && content.len() > RUN_MAX_BYTES)
            || runs::layout_end_byte(layout, &content) != Some(content.len())
        {
            return None;
        }
        let (origin, px) = self.a11y_text_origin(i, spec, layout);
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
        }
        Some((content, lines))
    }

    /// A field's caret or selection, in its lines.
    fn a11y_selection(&self, i: usize, content: &str, lines: &[Line]) -> Option<TextSelection> {
        let n = &self.tree.nodes[i];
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
    pub(super) fn a11y_caret_selection(&self, host: usize) -> Option<TextSelection> {
        let (h, ai, a_byte, fi, f_byte) = self.caret_browse_endpoints()?;
        if h != host || !self.a11y_in_tree(ai) || !self.a11y_in_tree(fi) {
            return None;
        }
        let pos_in = |ni: usize, byte: usize| -> Option<TextPosition> {
            let (_, lines) = self.a11y_lines(ni)?;
            let (k, c) = runs::position(&lines, byte)?;
            Some(TextPosition { node: line_id(self.tree.nodes[ni].id, k), character_index: c })
        };
        Some(TextSelection { anchor: pos_in(ai, a_byte)?, focus: pos_in(fi, f_byte)? })
    }

    /// Implicit active-descendant row node for a focused `El::caret_row_stops(true)` host when
    /// no explicit `El::active_descendant` is set: prefers the mounted row container when it
    /// appears in the accessibility tree, falling back to the focus text node so AccessKit never
    /// receives a dangling id.
    pub(crate) fn a11y_caret_active_descendant(&self, host: usize) -> Option<usize> {
        let n = &self.tree.nodes[host];
        if !self.is_caret_row_stops_host(n) || n.is_secure() {
            return None;
        }
        let (h, _, _, fi, _) = self.caret_browse_endpoints()?;
        if h != host {
            return None;
        }
        self.caret_row_owner(host, fi)
            .filter(|&r| self.a11y_in_tree(r))
            .or_else(|| self.a11y_in_tree(fi).then_some(fi))
    }

    /// The value and state a text field adds to its node.
    pub(super) fn a11y_input(&self, i: usize, input: &crate::el::InputSpec, node: &mut AkNode) {
        if !input.placeholder.is_empty() { node.set_placeholder(input.placeholder.as_str()); }
        if !self.tree.nodes[i].is_secure() {
            let spoken = self.tree.nodes[i].text.as_deref()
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
        if input.access.is_none() || self.is_node_read_only(i) { node.set_read_only(); }
    }
}
