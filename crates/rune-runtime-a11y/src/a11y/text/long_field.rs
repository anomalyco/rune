//! On-demand long-field accessibility: an intermediate container (`\x1frune-lines`) holding only
//! the drawn visual lines inside the clip band (plus an off-screen focused caret line), with IME
//! preedit folded back into model coordinates so scrolling updates only that container.

#![cfg_attr(not(feature = "text-edit"), allow(dead_code))]

use rune_a11y::{Node as AkNode, NodeId as AkId, Rect as AkRect, Role, TextDirection};
use std::hash::{Hash, Hasher};

use super::RUN_MAX_BYTES;
use super::runs::{self, DrawnText, Line, build_visual_line, push_piece_lines_in, push_span_chunks};
use super::super::tree::{LINES_BOX_CLASS, LINE_CLASS, LINK_BASE, Walk, drawn_line_id, lines_box_id, round};
use crate::runtime::caret_index;
use crate::runtime::semantic::SemanticView;

/// Cap on drawn visual lines published for one long field, applied before building cluster arrays.
const MAX_DRAWN_LINES: usize = 512;
/// Hard sub-ID capacity for drawn line / spelling-split segments under one node (`drawn_line_id`).
const MAX_DRAWN_RUNS: usize = LINK_BASE as usize - 2;

#[allow(clippy::too_many_arguments)]
fn fold_line_preedit(
    model_text: &str,
    disp_range: std::ops::Range<usize>,
    line_w: f32,
    rtl: bool,
    (sel_a, sel_b, p_len, caret_in_pre): (usize, usize, usize, usize),
    lengths: &[u8],
    positions: &[f32],
    widths: &[f32],
) -> (Vec<u8>, Vec<f32>, Vec<f32>) {
    let p_start = sel_a;
    let p_end = sel_a + p_len;
    let caret_disp = sel_a + caret_in_pre;
    let (mut out_l, mut out_p, mut out_w) = (
        Vec::with_capacity(lengths.len()),
        Vec::with_capacity(lengths.len()),
        Vec::with_capacity(lengths.len()),
    );
    let mut disp_cur = disp_range.start;
    let mut pre_min = f32::INFINITY;
    let mut pre_max = f32::NEG_INFINITY;
    let mut caret_x: Option<f32> = None;
    let mut folded = false;

    let flush_fold = |folded: &mut bool,
                      pre_min: f32,
                      pre_max: f32,
                      caret_x: Option<f32>,
                      out_l: &mut Vec<u8>,
                      out_p: &mut Vec<f32>,
                      out_w: &mut Vec<f32>| {
        if *folded { return; }
        *folded = true;
        let x0 = if pre_min.is_finite() { pre_min } else if rtl { line_w } else { 0.0 };
        let x1 = if pre_max.is_finite() { pre_max } else { x0 };
        if disp_range.start <= p_start && sel_b > sel_a {
            push_span_chunks(model_text, sel_a..sel_b, x0, (x1 - x0).max(0.0), out_l, out_p, out_w);
        } else if (disp_range.start <= caret_disp && caret_disp <= disp_range.end)
            || disp_range.start <= p_start
        {
            let cx = caret_x.unwrap_or(if rtl { x0 } else { x1 });
            out_l.push(0);
            out_p.push(cx);
            out_w.push(0.0);
        }
    };

    for (k, &len) in lengths.iter().enumerate() {
        let pos = positions.get(k).copied().unwrap_or(0.0);
        let wid = widths.get(k).copied().unwrap_or(0.0);
        let next = disp_cur + usize::from(len);
        if next <= p_start {
            out_l.push(len);
            out_p.push(pos);
            out_w.push(wid);
        } else if disp_cur >= p_end {
            flush_fold(&mut folded, pre_min, pre_max, caret_x, &mut out_l, &mut out_p, &mut out_w);
            out_l.push(len);
            out_p.push(pos);
            out_w.push(wid);
        } else {
            pre_min = pre_min.min(pos);
            pre_max = pre_max.max(pos + wid.max(0.0));
            if caret_disp <= disp_cur && caret_x.is_none() {
                caret_x = Some(if rtl { pos + wid } else { pos });
            } else if caret_disp >= next {
                caret_x = Some(if rtl { pos } else { pos + wid });
            } else if caret_disp > disp_cur && caret_disp < next {
                caret_x = Some(pos + wid * 0.5);
            }
        }
        disp_cur = next;
    }
    flush_fold(&mut folded, pre_min, pre_max, caret_x, &mut out_l, &mut out_p, &mut out_w);
    (out_l, out_p, out_w)
}

/// Single O(1) shared predicate deciding whether node `i` is a non-secret text field answered
/// through the on-demand long-field path: past `RUN_MAX_BYTES`, waiting lazy paragraphs,
/// elided (`truncate` / `max_lines`), or laid-out lines whose end byte does not cover the
/// drawn text.
#[inline]
#[doc(hidden)] pub fn uses_long_field(view: SemanticView<'_>, i: usize) -> bool {
    crate::runtime::hooks::a11y_uses_long_field(view, i)
}

#[doc(hidden)] pub fn uses_long_field_impl(view: SemanticView<'_>, i: usize) -> bool {
    let n = view.node(i);
    let (Some(spec), Some(tl), Some(input)) = (n.text_spec(), n.text_layout(), n.input.as_deref()) else {
        return false;
    };
    if n.is_secure() { return false; }
    if n.elided.is_some() { return true; }
    let content = spec.display_str(Some(input));
    let waiting = matches!(tl, crate::text::TextLayout::Paragraphs(p) if p.waiting());
    if waiting || input.edit.text.len() > RUN_MAX_BYTES || content.len() > RUN_MAX_BYTES {
        return true;
    }
    let Some(drawn_len) = super::drawn_len(view, i) else { return false };
    if drawn_len > RUN_MAX_BYTES || content.len() != drawn_len {
        return true;
    }
    runs::layout_end_byte(tl.view(), content) != Some(drawn_len)
}

fn long_content_key(view: SemanticView<'_>, i: usize) -> u64 {
    let n = view.node(i);
    n.text_spec().and_then(|t| t.shape().map(|(_, k)| k))
        .or_else(|| n.text_layout().and_then(crate::text::TextLayout::content_key))
        .or_else(|| n.text_layout().map(|tl| tl.address() as u64))
        .unwrap_or(0)
}

/// Lightweight O(1) fingerprint for long field `i`'s `lines_box_id` container (zero text hashing).
#[inline]
#[doc(hidden)] pub fn lines_box_print(view: SemanticView<'_>, i: usize, w: &Walk) -> u64 {
    crate::runtime::hooks::a11y_long_field_lines_box_print(view, i, w)
}

#[doc(hidden)] pub fn lines_box_print_impl(view: SemanticView<'_>, i: usize, w: &Walk) -> u64 {
    let n = view.node(i);
    let mut h = rune_core::fx::FxHasher::default();
    n.text_layout().map(crate::text::TextLayout::address).hash(&mut h);
    long_content_key(view, i).hash(&mut h);
    n.text_spec().map_or(0, |t| t.display_str(n.input.as_deref()).len()).hash(&mut h);
    n.elided.map(|e| (e.head, e.tail, e.ellipsis_len)).hash(&mut h);
    let d = view.drawn_at(i);
    let r = super::super::tree::rect(d, w.shift);
    [r.x0, r.y0, r.x1, r.y1].map(f64::to_bits).hash(&mut h);
    [w.clip_y[0] - d[1], w.clip_y[1] - d[1]].map(f32::to_bits).hash(&mut h);
    w.hash_clip(&mut h);
    view.scale().to_bits().hash(&mut h);
    view.drawn_scale().get(i).copied().unwrap_or(1.0).to_bits().hash(&mut h);
    view.input_scroll(&n.path).map(f32::to_bits).hash(&mut h);
    let secure = n.is_secure() || view.node_is_secure(i);
    let read_only = view.is_node_read_only(i);
    (secure, read_only).hash(&mut h);
    if !secure && let Some(spec) = n.text_spec() {
        for s in &spec.cold.span_styles { if let Some(l) = s.span_lang() { (s.start(), s.end(), l).hash(&mut h); } }
        if !spec.redacted { super::lang::hash_marked_highlights(&spec.cold.highlights, &mut h); }
    }
    if let Some(input) = n.input.as_deref() {
        let e = &input.edit;
        let upstream = e.focused && e.anchor == e.focus && e.affinity == rune_core::Affinity::Upstream;
        (e.text.len(), e.anchor, e.focus, e.focused, upstream, e.preedit().map(|p| (p.0.len(), p.1))).hash(&mut h);
        input.spellcheck.hash(&mut h);
        if input.spellcheck && !secure && !read_only && !e.is_secure() {
            input.spellcheck_skip.hash(&mut h);
            crate::runtime::hooks::spell_revision().hash(&mut h);
            if e.focused {
                view.spell_pause_caret(&n.path, e.range()).hash(&mut h);
            }
            if !e.is_plain() {
                for (r, _) in e.pills() {
                    (r.start, r.end).hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

/// Builds `(lines_box_id, box_node)` followed by its drawn `(drawn_line_id, line_node)`s.
#[inline]
#[doc(hidden)] pub fn build_lines_box(view: SemanticView<'_>, i: usize, w: &Walk) -> Vec<(AkId, AkNode)> {
    crate::runtime::hooks::a11y_long_field_build_lines_box(view, i, w)
}

#[doc(hidden)] pub fn build_lines_box_impl(view: SemanticView<'_>, i: usize, w: &Walk) -> Vec<(AkId, AkNode)> {
    let n = view.node(i);
    let box_id = lines_box_id(n.id);
    let mut box_node = AkNode::new(Role::GenericContainer);
    box_node.set_class_name(LINES_BOX_CLASS);
    let Some(input) = n.input.as_deref() else {
        return vec![(box_id, box_node)];
    };
    let content_key = long_content_key(view, i);
    let upstream = u8::from(
        input.edit.focused
            && input.edit.anchor == input.edit.focus
            && input.edit.affinity == rune_core::Affinity::Upstream,
    );
    box_node.set_author_id(format!("{content_key:x}:{upstream}"));

    let full_content = n.text_spec().map(|s| s.display_str(Some(input))).unwrap_or("");
    let drawn_text = match (n.elided, n.text_spec()) {
        (Some(el), Some(spec)) => DrawnText::Elided {
            full: full_content,
            el,
            ellipsis: el.ellipsis_str(spec),
        },
        _ => DrawnText::Full(full_content),
    };
    let mut drawn = drawn_lines(view, i, w.clip_y, drawn_text);
    if !drawn.is_empty()
        && !n.is_secure()
        && !view.node_is_secure(i)
        && n.text_spec().is_some()
    {
        if let Some(el) = n.elided {
            let mut bands: Vec<(usize, usize)> = Vec::new();
            let after = el.after();
            for l in &drawn {
                if l.range.is_empty() {
                    continue;
                }
                let (ha, hb) = (l.range.start.min(el.head), l.range.end.min(el.head));
                if ha < hb {
                    bands.push((ha, hb));
                }
                if l.range.end > after {
                    let ta = el.tail + l.range.start.saturating_sub(after);
                    let tb = el.tail + (l.range.end - after);
                    if ta < tb {
                        bands.push((ta, tb));
                    }
                }
            }
            if bands.len() > 1 {
                rune_core::sort::small_sort_unstable_by(&mut bands, |a, b| a < b);
                bands.dedup_by(|next, prev| {
                    if next.0 <= prev.1.saturating_add(256) {
                        prev.1 = prev.1.max(next.1);
                        true
                    } else {
                        false
                    }
                });
            }
            let disp_misspelled = crate::runtime::hooks::a11y_field_display_misspelled_in_bands(view, i, full_content, &bands);
            if !disp_misspelled.is_empty() {
                let drawn_len = drawn_text.len();
                let mut elided_misspelled = Vec::with_capacity(disp_misspelled.len());
                for (da, db) in disp_misspelled {
                    for (pa, pb) in el.visible_parts(da, db).into_iter().flatten() {
                        if pb <= drawn_len
                            && drawn_text.floor_char_boundary(pa) == pa
                            && drawn_text.floor_char_boundary(pb) == pb
                        {
                            elided_misspelled.push((pa, pb));
                        }
                    }
                }
                if elided_misspelled.len() > 1 {
                    rune_core::sort::small_sort_unstable_by(&mut elided_misspelled, |a, b| a < b);
                    elided_misspelled.dedup_by(|next, prev| {
                        if next.0 <= prev.1 {
                            prev.1 = prev.1.max(next.1);
                            true
                        } else {
                            false
                        }
                    });
                }
                if !elided_misspelled.is_empty() {
                    drawn = crate::runtime::hooks::a11y_split_lines_for_spelling_with(
                        None,
                        drawn,
                        &elided_misspelled,
                        MAX_DRAWN_RUNS,
                        false,
                    );
                }
            }
        } else {
            let mut bands: Vec<(usize, usize)> = Vec::new();
            for l in &drawn {
                if l.range.is_empty() {
                    continue;
                }
                if let Some(last) = bands.last_mut()
                    && l.range.start <= last.1.saturating_add(256)
                {
                    last.1 = last.1.max(l.range.end);
                } else {
                    bands.push((l.range.start, l.range.end));
                }
            }
            let misspelled = crate::runtime::hooks::a11y_field_display_misspelled_in_bands(view, i, full_content, &bands);
            if !misspelled.is_empty() {
                drawn = crate::runtime::hooks::a11y_split_lines_for_spelling_with(
                    None,
                    drawn,
                    &misspelled,
                    MAX_DRAWN_RUNS,
                    false,
                );
            }
        }
    }
    if !drawn.is_empty()
        && !n.is_secure()
        && !view.node_is_secure(i)
        && let Some(spec) = n.text_spec()
        && super::lang::has_span_lang(&spec.cold.span_styles)
    {
        let flat = super::lang::flatten_lang_ranges(&spec.cold.span_styles);
        if let Some(el) = n.elided {
            let drawn_len = drawn_text.len();
            let mut mapped = Vec::with_capacity(flat.len());
            for (da, db, lang) in flat {
                for (pa, pb) in el.visible_parts(da, db).into_iter().flatten() {
                    if pb <= drawn_len
                        && drawn_text.floor_char_boundary(pa) == pa
                        && drawn_text.floor_char_boundary(pb) == pb
                    {
                        mapped.push((pa, pb, lang));
                    }
                }
            }
            drawn = super::lang::split_lines_for_lang_ranges(None, drawn, &mapped, MAX_DRAWN_RUNS, false);
        } else {
            drawn = super::lang::split_lines_for_lang_ranges(None, drawn, &flat, MAX_DRAWN_RUNS, false);
        }
    }
    if !drawn.is_empty()
        && !n.is_secure()
        && !view.node_is_secure(i)
        && let Some(spec) = n.text_spec()
        && !spec.redacted
        && super::lang::has_marked_highlight(&spec.cold.highlights)
    {
        let flat = super::lang::flatten_mark_ranges(&spec.cold.highlights);
        if let Some(el) = n.elided {
            let drawn_len = drawn_text.len();
            let mut mapped = Vec::with_capacity(flat.len());
            for (da, db) in flat {
                for (pa, pb) in el.visible_parts(da, db).into_iter().flatten() {
                    if pb <= drawn_len
                        && drawn_text.floor_char_boundary(pa) == pa
                        && drawn_text.floor_char_boundary(pb) == pb
                    {
                        mapped.push((pa, pb));
                    }
                }
            }
            drawn = super::lang::split_lines_for_mark_ranges(None, drawn, &mapped, MAX_DRAWN_RUNS, false);
        } else {
            drawn = super::lang::split_lines_for_mark_ranges(None, drawn, &flat, MAX_DRAWN_RUNS, false);
        }
    }
    drawn.truncate(MAX_DRAWN_RUNS);

    let preedit_info = input.edit.preedit().map(|(p, cur)| {
        let r = input.edit.range();
        let caret_in_pre = cur.map_or(p.len(), |(_, b)| b.min(p.len()));
        (input.edit.display_preedit_start(), input.edit.display_index(r.1), p.len(), caret_in_pre)
    });
    let concealed_plain = input.edit.has_display_transforms().then(|| input.edit.display_plain());
    let model_text = concealed_plain.as_deref().unwrap_or(input.edit.text.as_str());
    let model_len = model_text.len();
    let map_disp = |d: usize, is_end: bool| -> usize {
        let Some((sel_a, sel_b, p_len, _)) = preedit_info else {
            return d.min(model_len);
        };
        if d < sel_a || (d == sel_a && !is_end) {
            d.min(model_len)
        } else if d < sel_a + p_len {
            sel_b.min(model_len)
        } else {
            (d - sel_a - p_len + sel_b).min(model_len)
        }
    };

    let count = drawn.len();
    let mut out = Vec::with_capacity(1 + count);
    out.push((box_id, box_node));
    let mut child_ids = Vec::with_capacity(count);
    let next_continues: Vec<bool> = (0..count)
        .map(|k| drawn.get(k + 1).is_some_and(|nx| nx.continues_line))
        .collect();
    for (k, l) in drawn.into_iter().enumerate() {
        let disp_range = match n.elided {
            Some(el) => {
                let (ua, ub) = el.content_span(l.range.start, l.range.end);
                ua..ub
            }
            None => l.range.clone(),
        };
        let (a, b) = (map_disp(disp_range.start, false), map_disp(disp_range.end, true));
        let id = drawn_line_id(n.id, k);
        let mut line_node = AkNode::new(Role::GenericContainer);
        line_node.set_class_name(LINE_CLASS);
        line_node.set_author_id(format!("{a}:{b}"));
        line_node.set_text_direction(if l.rtl { TextDirection::RightToLeft } else { TextDirection::LeftToRight });
        if l.continues_line && k > 0 {
            line_node.set_previous_on_line(drawn_line_id(n.id, k - 1));
        }
        if next_continues[k] {
            line_node.set_next_on_line(drawn_line_id(n.id, k + 1));
        }
        if l.spelling_error {
            line_node.set_is_spelling_error();
        }
        if l.highlighted {
            line_node.set_is_highlighted();
        }
        if let Some(lang) = l.lang {
            line_node.set_language(lang.as_str());
        }
        let bounds = AkRect {
            x0: round(f64::from(l.rect[0]) + w.shift[0]), y0: round(f64::from(l.rect[1]) + w.shift[1]),
            x1: round(f64::from(l.rect[0] + l.rect[2]) + w.shift[0]), y1: round(f64::from(l.rect[1] + l.rect[3]) + w.shift[1]),
        };
        let (lengths, mut positions, widths) = match preedit_info {
            Some((sel_a, sel_b, p_len, caret_in_pre))
                if n.elided.is_none() && disp_range.start < sel_a + p_len && disp_range.end > sel_a =>
            {
                fold_line_preedit(
                    model_text,
                    disp_range,
                    l.rect[2],
                    l.rtl,
                    (sel_a, sel_b, p_len, caret_in_pre),
                    &l.lengths,
                    &l.positions,
                    &l.widths,
                )
            }
            _ => (l.lengths, l.positions, l.widths),
        };
        // The platform adapters address these lines from the left edge.
        w.set_run_bounds(&mut line_node, bounds, &mut positions, false);
        line_node.set_character_lengths(lengths);
        line_node.set_character_positions(positions);
        line_node.set_character_widths(widths);
        child_ids.push(id);
        out.push((id, line_node));
    }
    out[0].1.set_children(child_ids);
    out
}

/// The shaped visual lines of long or elided field `i` inside window clip band `clip_y` (plus
/// its focused caret visual line when outside `clip_y`, kept intentionally so Windows Magnifier
/// can locate an off-screen caret), in points in its content space.
fn drawn_lines(
    view: SemanticView<'_>,
    i: usize,
    clip_y: [f32; 2],
    content: DrawnText<'_>,
) -> Vec<Line> {
    let n = view.node(i);
    let (Some(spec), Some(tl), Some(input)) = (n.text_spec(), n.text_layout(), n.input.as_deref()) else {
        return Vec::new();
    };
    let full_content = spec.display_str(Some(input));
    let layout = tl.view();
    let (origin, px) = super::node_text_origin(view, i, spec, layout);
    let base_h = layout.spec_height_with_mode(spec.style, view.scale(), spec.exact_lines, spec.cold.line_height_mode);
    let layout_h = match layout {
        crate::text::TextFlow::Custom(c) => base_h.max(c.height),
        _ => base_h,
    };
    let raw_top = (clip_y[0] - origin[1]) * px;
    let raw_bot = (clip_y[1] - origin[1]) * px;
    let mut out = Vec::new();
    if clip_y[1] > clip_y[0] && raw_bot >= 0.0 && raw_top <= layout_h {
        let top_px = raw_top.max(0.0);
        let bot_px = raw_bot.max(top_px);
        match layout {
            crate::text::TextFlow::Custom(custom) => {
                let cs = custom.scale;
                for (idx, line) in custom.measured.lines.iter().enumerate() {
                    if out.len() >= MAX_DRAWN_LINES {
                        break;
                    }
                    let top = if line.top.is_finite() { line.top } else { 0.0 };
                    let h = if line.height.is_finite() { line.height.max(0.0) } else { 0.0 };
                    let ly0 = top * cs;
                    let ly1 = (top + h) * cs;
                    if ly1 < top_px || ly0 > bot_px {
                        continue;
                    }
                    if let Some(built) = runs::build_custom_line_in(custom, idx, content, px, origin, false) {
                        out.push(built);
                    }
                }
            }
            _ => {
                for p in layout.pieces_in(top_px, bot_px).filter(|p| p.shaped) {
                    if out.len() >= MAX_DRAWN_LINES { break; }
                    push_piece_lines_in(layout, p, content, px, origin, Some((top_px, bot_px)), MAX_DRAWN_LINES, &mut out);
                }
            }
        }
    }
    if input.edit.focused {
        let raw_caret = if input.edit.preedit().is_some() {
            caret_index(&input.edit, full_content)
        } else {
            input.edit.display_index(input.edit.focus)
        }
        .min(full_content.len());
        let caret = n
            .elided
            .map_or(raw_caret, |el| el.drawn(raw_caret, false))
            .min(content.len());
        let upstream = input.edit.anchor == input.edit.focus && input.edit.affinity == rune_core::Affinity::Upstream;
        let covered = out.iter().any(|l| line_covers_caret(l, caret, upstream, content));
        if !covered {
            if let crate::text::TextFlow::Custom(custom) = layout {
                if let Some(li) = custom_caret_line_index(&custom.measured.lines, caret, upstream)
                    && let Some(cl) = runs::build_custom_line_in(custom, li, content, px, origin, false)
                {
                    insert_caret_line(&mut out, cl);
                }
            } else {
                let cp = layout.piece_at(caret);
                if cp.shaped {
                    let shaped_caret = cp.shaped(caret);
                    let total = cp.layout.len();
                    if (cp.is_blank() || total == 0) && !cp.is_whole() {
                        let mut single = Vec::new();
                        push_piece_lines_in(layout, cp, content, px, origin, None, 1, &mut single);
                        if let Some(cl) = single.pop() {
                            insert_caret_line(&mut out, cl);
                        }
                    } else if total > 0 {
                        let (mut lo, mut hi) = (0usize, total - 1);
                        while lo < hi {
                            let mid = lo + (hi - lo) / 2;
                            let end = cp.layout.get(mid).map_or(0, |ln| ln.text_range().end);
                            if end < shaped_caret || (end == shaped_caret && !upstream) {
                                lo = mid + 1;
                            } else {
                                hi = mid;
                            }
                        }
                        let li = lo;
                        if let Some(ln) = cp.layout.get(li)
                            && let Some(mut cl) = build_visual_line(&cp, ln, content, px, origin)
                        {
                            // A whole layout's piece ends at `usize::MAX`, past any break.
                            let br = if cp.is_whole() {
                                0
                            } else {
                                content.newline_bytes_at(cp.end)
                            };
                            if li + 1 == total && br > 0 {
                                cl.range.end += br;
                                cl.lengths.push(br as u8);
                                cl.positions.push(if cl.rtl { 0.0 } else { cl.rect[2] });
                                cl.widths.push(0.0);
                            }
                            insert_caret_line(&mut out, cl);
                        }
                    }
                }
            }
        }
    }
    out
}

fn line_ends_hard_break(content: DrawnText<'_>, range: &std::ops::Range<usize>) -> bool {
    range.end > range.start && matches!(content.byte_at(range.end - 1), Some(b'\n' | b'\r'))
}

fn line_covers_caret(l: &Line, caret: usize, upstream: bool, content: DrawnText<'_>) -> bool {
    if l.range.start < caret && caret < l.range.end {
        return true;
    }
    if caret == l.range.end
        && l.range.start < l.range.end
        && !line_ends_hard_break(content, &l.range)
        && (upstream || caret == content.len())
    {
        return true;
    }
    if caret == l.range.start && l.range.start <= l.range.end {
        // At a soft-wrap boundary, an upstream caret belongs to the preceding visual line rather
        // than the line starting at `caret` (unless `caret` is at start-of-text or after a hard break).
        return !upstream
            || caret == 0
            || matches!(content.byte_at(caret - 1), Some(b'\n' | b'\r'));
    }
    false
}

/// Inserts the focused caret line in byte order, replacing the last visible row when the viewport
/// already filled the `MAX_DRAWN_LINES` budget so an off-screen caret is always published.
fn insert_caret_line(out: &mut Vec<Line>, cl: Line) {
    if out.iter().any(|l| l.range == cl.range) {
        return;
    }
    if out.len() >= MAX_DRAWN_LINES {
        out.truncate(MAX_DRAWN_LINES.saturating_sub(1));
    }
    let pos = out.partition_point(|l| l.range.start < cl.range.start);
    out.insert(pos, cl);
}

fn custom_caret_line_index(
    lines: &[crate::text::MeasuredLine],
    caret: usize,
    upstream: bool,
) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let side = if upstream {
        crate::text::CaretSide::Upstream
    } else {
        crate::text::CaretSide::Downstream
    };
    if let Some(i) = lines.iter().position(|l| {
        l.bytes.start <= caret
            && caret <= l.bytes.end
            && l.carets.iter().any(|c| c.byte == caret && c.side == side)
    }) {
        return Some(i);
    }
    if upstream
        && let Some(i) = lines
            .iter()
            .position(|l| l.end == crate::text::LineEnd::SoftWrap && l.bytes.end == caret)
    {
        return Some(i);
    }
    if !upstream
        && let Some(i) = lines.iter().position(|l| l.bytes.start == caret)
    {
        return Some(i);
    }
    if let Some(i) = lines.iter().position(|l| l.bytes.start <= caret && caret < l.bytes.end) {
        return Some(i);
    }
    if let Some(i) = lines.iter().position(|l| l.bytes.start <= caret && caret == l.bytes.end) {
        return Some(i);
    }
    if caret < lines[0].bytes.start {
        return Some(0);
    }
    let mut best = lines.len() - 1;
    for (i, l) in lines.iter().enumerate() {
        if l.bytes.start <= caret {
            best = i;
        }
    }
    Some(best)
}
