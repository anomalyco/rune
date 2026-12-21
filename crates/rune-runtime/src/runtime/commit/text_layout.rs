use super::*;

#[doc(hidden)] pub mod custom_elision;
#[doc(hidden)] pub mod elision;
#[doc(hidden)] pub mod leaf_measure;
#[doc(hidden)] pub mod scratch;

#[doc(hidden)] pub use custom_elision::{
    clamped_custom, clamped_custom_with_limit, custom_first_line_width,
    try_layout_custom_clamped_probe, truncated_custom,
};
#[doc(hidden)] pub use elision::Elision;
#[doc(hidden)] pub use elision::{
    clamped, layout_clamped_columns_for_measure, layout_clamped_final, layout_clamped_for_measure,
    truncated,
};
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub use elision::{clamp_probe_stats, last_line_width, reset_clamp_probe_stats};
#[cfg(any(test, feature = "test-helpers"))]
use elision::{cut_bounds, has_pill_overlap};
#[doc(hidden)] pub use leaf_measure::{
    compute_layout_mut, compute_layout_with_trailing, compute_layout_with_trailing_for_solve,
    compute_layout_with_trailing_live, compute_layout_with_trailing_live_scratch,
    compute_layout_with_trailing_mut, compute_subtree_layout_with_trailing,
    layout_secure_placeholder,
};
#[doc(hidden)] pub use scratch::MeasureScratch;
#[cfg(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use leaf_measure::{
    compute_layout_with_trailing_masked, layout_masked_secure_snapshot,
};
#[cfg(any(test, feature = "test-helpers"))]
use leaf_measure::placeholder_height;

#[doc(hidden)] pub trait CeilTo {
    fn ceil_to(self, scale: f32) -> f32;
}

impl CeilTo for f32 {
    /// Rounds up to whole device pixels.
    fn ceil_to(self, scale: f32) -> f32 {
        (self * scale - 1e-3).ceil() / scale
    }
}

#[doc(hidden)] pub use crate::text::text_width;

/// Device px a text may run past the width it wraps at and still fit: [`text_width`] can round
/// a box up to 1e-3 px under its text, and points to device px and back loses a little more, so
/// a text laid out again in its own shrink-to-fit box would otherwise wrap its last word. Blink
/// compares both in the same `LayoutUnit`s, where they're equal.
#[doc(hidden)] pub const FIT_SLACK: f32 = 1.0 / 256.0;

/// How far a single-line field's text shifts left (device px) so its caret stays inside
/// `visible` device px. Unfocused fields rest at their start, like a native text field.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn single_line_scroll(edit: &mut selection::caret::TextInputState, text: &TextSystem, path: &str, inp: &crate::el::InputSpec, content: &str, laid: &TextLayout, redacted: bool, keep_unfocused: bool, s: f32, visible: f32) -> f32 {
    if !inp.edit.focused && !keep_unfocused {
        edit.input_scroll.remove(path);
        return 0.0;
    }
    let prev = edit.single_line_scroll(path);
    let scroll = single_line_offset(prev, inp, content, laid, redacted, text, edit, s, visible);
    match edit.input_scroll.get_mut(path) {
        Some(v) => *v = scroll / s,
        None => {
            edit.input_scroll.insert(path.to_owned(), scroll / s);
        }
    }
    scroll
}

/// [`single_line_scroll`] for a focused field, from its previous shift `prev` in points.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn single_line_offset(prev: f32, inp: &crate::el::InputSpec, content: &str, laid: &TextLayout, redacted: bool, text: &TextSystem, edit: &selection::caret::TextInputState, s: f32, visible: f32) -> f32 {
    let layout = laid.view();
    let style = inp.caret_style;
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = if style.is_some() { (width_pt * s).round().max(1.0) } else { (1.5 * s).round() };
    let half = crate::runtime::paint::state::caret_center_offset_px(style, caret_w);
    let cx = edit.single_line_caret_box(text, laid, inp, redacted, caret_index(&inp.edit, content), Affinity::Downstream, width_pt * s).x0;
    // A right-to-left field runs from its right edge: measure from there and shift rightward.
    let (cx, sign) = match layout.flow() {
        crate::el::Flow::Ltr => (cx, 1.0),
        crate::el::Flow::Rtl => (layout.full_width() - cx, -1.0),
    };
    let left = if half > 0.0 { (cx - half).max(0.0) } else { cx };
    let right = left + caret_w;
    let max_right = if half > 0.0 {
        ((layout.full_width() - half).max(0.0) + caret_w).max(layout.full_width())
    } else {
        layout.full_width() + caret_w
    };
    let mut scroll = prev * s * sign;
    if right - scroll > visible {
        scroll = right - visible;
    }
    sign * scroll.min(left).clamp(0.0, (max_right - visible).max(0.0))
}

/// The display byte index the caret sits at, inside any IME preedit.
#[doc(hidden)] pub fn caret_index(e: &crate::edit::TextEdit, content: &str) -> usize {
    match e.preedit() {
        Some((p, Some((_, c)))) => (e.display_preedit_start() + c.min(p.len())).min(content.len()),
        Some((p, None)) => (e.display_preedit_start() + p.len()).min(content.len()),
        None => e.display_index(e.focus).min(content.len()),
    }
}

/// Parley line alignment for a text node: only wrapped text aligns per line.
#[doc(hidden)] pub fn line_alignment(spec: &TextSpec) -> crate::text::Alignment {
    match spec.align {
        _ if spec.wrap && spec.justify => crate::text::Alignment::Justify,
        Align::Center if spec.wrap => crate::text::Alignment::Center,
        Align::End if spec.wrap => crate::text::Alignment::End,
        _ => crate::text::Alignment::Start,
    }
}

/// The rectangle a text node's laid-out lines cover inside its drawn box `r` (logical points),
/// and the layout origin its glyphs are placed from. Lines aligned inside a wrap width count
/// from their own offsets, so the rect hugs the text rather than the box.
#[doc(hidden)] pub fn text_extent(inset: [f32; 4], spec: &TextSpec, layout: TextFlow<'_>, r: [f32; 4], scale: f32) -> (MRect, [f32; 2]) {
    let (x0, x1) = (r[0] + inset[0], r[0] + r[2] - inset[2]);
    let (y0, y1) = (r[1] + inset[1], r[1] + r[3] - inset[3]);
    let (lo, hi) = layout.extent().unwrap_or((0.0, layout.full_width()));
    let th = text_height(spec, layout, scale) / scale;
    let origin = [text_x_flow(spec, x0, x1, layout.full_width() / scale, layout, 1.0 / scale), text_y(spec, y0, y1, th)];
    let x = origin[0] + lo / scale;
    (MRect::new(x, origin[1], ((hi - lo) / scale).min(x1 - x).max(0.0),
        th.min((y1 - y0).max(0.0))), origin)
}

/// The wrap advance (in device px) that Parley aligned a wrapped layout against, or `None` when
/// unavailable (empty, unconstrained, multi-column, or custom measurer layouts).
fn layout_wrap_width(flow: TextFlow<'_>) -> Option<f32> {
    let valid = |w: f32| w.is_finite() && w > 0.0 && w < 1e6;
    match flow {
        TextFlow::Single(l) => Some(l.layout_max_advance()).filter(|&w| valid(w)),
        TextFlow::Paragraphs(p) => p
            .paragraphs
            .iter()
            .find_map(|q| Some(q.layout.layout_max_advance()).filter(|&w| valid(w))),
        TextFlow::Columns(_) | TextFlow::Custom(_) => None,
    }
}

/// Like [`text_x`], using `flow`'s Parley wrap advance (scaled by `to_box`) for wrapped RTL
/// `Align::Start` lines so short lines never double-align past `x1` while mid-spring width
/// differences stay pinned flush to `x1`.
#[doc(hidden)] pub fn text_x_flow(spec: &TextSpec, x0: f32, x1: f32, width: f32, flow: TextFlow<'_>, to_box: f32) -> f32 {
    let dir = flow.flow();
    if line_alignment(spec) != crate::text::Alignment::Start {
        return x0;
    }
    if dir == crate::el::Flow::Rtl && spec.wrap {
        return layout_wrap_width(flow).map_or(x0, |w| x1 - w * to_box);
    }
    text_x(spec, x0, x1, width, dir)
}

/// Where a `width`-wide text line starts between `x0` and `x1`. Wrapped text with non-start
/// alignment aligns each line inside the wrap width itself, so it starts at `x0`. A right-to-left
/// paragraph (`flow`, its layout's base level) starts at its right edge; wrapped RTL lines use
/// [`text_x_flow`] to align against the layout's wrap advance rather than `full_width`.
#[doc(hidden)] pub fn text_x(spec: &TextSpec, x0: f32, x1: f32, width: f32, flow: crate::el::Flow) -> f32 {
    use crate::el::Flow;
    if line_alignment(spec) != crate::text::Alignment::Start || (flow == Flow::Rtl && spec.wrap) {
        return x0;
    }
    match (spec.align, flow) {
        (Align::Start, Flow::Ltr) | (Align::End, Flow::Rtl) => x0,
        (Align::Center, _) => x0 + (x1 - x0 - width) * 0.5,
        (Align::End, Flow::Ltr) | (Align::Start, Flow::Rtl) => x1 - width,
    }
}

/// Plain wrapping mode for [`crate::text::TextMeasurer`] requests derived from `spec`.
#[inline]
#[doc(hidden)] pub fn plain_wrap(spec: &TextSpec) -> crate::text::PlainWrap {
    if !spec.wrap {
        crate::text::PlainWrap::NoWrap
    } else if spec.wrap_anywhere() {
        crate::text::PlainWrap::Anywhere
    } else {
        crate::text::PlainWrap::Word
    }
}

/// Laid-out height of `flow` in layout device px, matching [`compute_layout_with_trailing`]'s intrinsic height.
#[doc(hidden)] pub fn text_height(spec: &TextSpec, flow: TextFlow<'_>, scale: f32) -> f32 {
    match flow {
        TextFlow::Single(l) => clamped_height(l, spec, scale),
        TextFlow::Custom(c) => c.clamped_height(spec.max_lines as usize, spec.style, scale, spec.exact_lines, spec.cold.line_height_mode),
        TextFlow::Paragraphs(_) | TextFlow::Columns(_) => flow.spec_height_with_mode(spec.style, scale, spec.exact_lines, spec.cold.line_height_mode),
    }
}

/// Where a `height`-tall text layout starts vertically between content edges `y0` and `y1`.
/// Defaults to `y0` (`Align::Start`); clamps to `y0` when `height >= y1 - y0`.
#[doc(hidden)] pub fn text_y(spec: &TextSpec, y0: f32, y1: f32, height: f32) -> f32 {
    let extra = (y1 - y0 - height).max(0.0);
    match spec.cold.align_y {
        Align::Start => y0,
        Align::Center => y0 + extra * 0.5,
        Align::End => y0 + extra,
    }
}

impl Node {
    /// Whether the text shows less than its whole content: cut by `El::truncate` or a line
    /// clamp, or running past its box under `El::truncate_fade`. A fade keeps the whole
    /// content in its layout, so it has no [`Elision`]; it only reads as cut.
    #[doc(hidden)] pub fn text_cut(&self, geom: types::NodeGeom<'_>, scale: f32) -> bool {
        self.elided.is_some() || {
            let ins = geom.inset(self);
            self.text().is_some_and(|t| t.truncate || t.truncate_fade) && self.run_layout.is_none()
                && self.text_layout().is_some_and(|l| l.view().full_width() > (geom.w(self) - ins[0] - ins[2]).max(0.0) * scale + 0.5)
        }
    }
}

/// Drops the text layouts of the last commit's nodes this pass flattened again (`nodes`, laid
/// out in `taffy`), before measuring, so the layout cache holds the only reference to each and a
/// width change re-breaks it in place rather than copying it. Nodes that leave keep theirs to
/// draw their exit. A text that was edited (typed into, streamed onto) tells the cache its old
/// version's layouts are done; one replaced by unrelated text may be shown again.
#[doc(hidden)] pub fn release_kept_layouts(
    old: &mut [Node],
    nodes: &mut [Node],
    taffy: &LayoutEngine,
    text: &mut TextSystem,
    reused: &[memo_reuse::ReusedSpan],
    released_layouts: &mut Vec<(usize, NodeId, apply_scratch::ReleasedLayoutId)>,
) {
    released_layouts.clear();
    let mut sorted_buf = scratch::take_sorted_spans();
    let ordered = reused.windows(2).all(|w| w[0].old_start <= w[1].old_start);
    if !ordered {
        sorted_buf.extend(reused.iter().map(|s| (s.old_start, s.len, s.moved)));
        rune_core::sort::small_sort_unstable_by(&mut *sorted_buf, |a, b| a.0 < b.0);
    }
    let span_len = if ordered { reused.len() } else { sorted_buf.len() };
    let span_at = |k: usize| if ordered { (reused[k].old_start, reused[k].len, reused[k].moved) } else { sorted_buf[k] };
    let mut ri = 0usize;
    let mut oi = 0usize;
    while oi < old.len() {
        while ri < span_len && { let (s, l, _) = span_at(ri); s + l <= oi } {
            ri += 1;
        }
        if ri < span_len && { let (s, l, _) = span_at(ri); oi >= s && oi < s + l } {
            let (start, len, moved) = span_at(ri);
            let end = (start + len).min(old.len());
            // Every slot in a `moved` span is already a `Node::moved_stub` with no text layout.
            if moved {
                debug_assert!(
                    old[oi..end].iter().all(|o| o.text_layout().is_none()),
                    "moved span in release_kept_layouts still held a text_layout"
                );
            } else {
                for o in &mut old[oi..end] {
                    if o.glide_layout().is_none() { o.set_text_layout(None); }
                }
            }
            oi = end;
            continue;
        }
        let idx = oi;
        let o = &mut old[idx];
        oi += 1;
        if !o.has_text() { continue; }
        let Some(now_idx) = taffy.mounted_node_index(o.id.0) else { continue };
        // A wrapped-label transition needs the actual previous break through
        // apply, even when the cache could otherwise re-break it in place.
        let laid = if o.glide_layout().is_some() {
            None
        } else {
            o.take_text_layout()
        };
        let Some(was) = o.text_spec() else { continue };
        match laid {
            Some(TextLayout::Single(ref l)) => {
                let id = text.layout_id(l).and_then(std::num::NonZeroU64::new);
                let addr = std::ptr::from_ref(&**l).addr();
                released_layouts.push((idx, o.id, apply_scratch::ReleasedLayoutId::Single { id, addr }));
            }
            Some(TextLayout::Paragraphs(ref p)) if !p.waiting() => {
                released_layouts.push((idx, o.id, apply_scratch::ReleasedLayoutId::Paragraphs(p.id())));
            }
            _ => {}
        }
        let Some(next) = nodes.get_mut(now_idx).filter(|n| n.id == o.id) else { continue };
        let was_paragraphs = matches!(laid, Some(TextLayout::Paragraphs(_)));
        // A by-paragraph field lays its next text out from this one, keeping the paragraphs
        // they share; measuring reads it there, and laying the text out replaces it.
        if next.text_layout().is_none()
            && (next.input.is_some() || next.text().is_some_and(|t| t.by_paragraph(false)))
            && let Some(l @ TextLayout::Paragraphs(_)) = laid
        {
            next.set_text_layout(Some(l));
        } else if can_carry_single_line_across_rebuild(o, was, next, text.text_epoch())
            && let Some(l @ (TextLayout::Single(_) | TextLayout::Custom(_))) = laid
        {
            let ep = o.text_epoch();
            next.set_text_layout(Some(l));
            next.set_text_epoch(ep);
        }
        // `ParagraphLayout` shapes each paragraph under its own key (not `TextSystem::shapes`),
        // so skip the full-document `edited()` memcmp and `supersede` sweep for paragraph layouts.
        if !was_paragraphs
            && let (Some((_, shape)), Some(now)) = (was.shape(), next.text_spec())
            && now.shape() != was.shape()
            && edited(was.display_str(o.input.as_deref()), now.display_str(next.input.as_deref()))
        {
            text.supersede(shape);
        }
    }
}

/// Whether `now` reads as an edit of `was`: what they share at the start and end is at least
/// half the longer one.
#[doc(hidden)] pub fn edited(was: &str, now: &str) -> bool {
    let (a, b) = (was.as_bytes(), now.as_bytes());
    // Compared in blocks: a long draft's keystroke compares it in a few dozen memcmps.
    let prefix = crate::text::common_start(a, b);
    let suffix = crate::text::common_end(a, b).min(a.len().min(b.len()) - prefix);
    prefix + suffix < a.len().max(b.len()) && 2 * (prefix + suffix) >= a.len().max(b.len())
}

/// Whether a text node has detached inline, trailing, or line-widget children that
/// [`inline::place_inline_children`] must position after `place()`.
#[inline]
#[doc(hidden)] pub fn needs_inline_placement(spec: &TextSpec) -> bool {
    !spec.cold.inline_boxes.is_empty()
        || spec.cold.trailing_last_line.is_some()
        || !spec.cold.line_widgets.is_empty()
}

/// Whether a text node's layout depends on its box's content width.
#[inline]
#[doc(hidden)] pub fn text_width_sensitive(spec: &TextSpec) -> bool {
    spec.wrap || spec.truncate || spec.max_lines > 0
}

/// Content width `(local.w - inset[0] - inset[2]).max(0.0)` of `n`.
#[inline]
#[doc(hidden)] pub fn content_width(n: &Node, geom: types::NodeGeom<'_>) -> f32 {
    let ins = geom.inset(n);
    (geom.w(n) - ins[0] - ins[2]).max(0.0)
}

/// Whether `spec` uses sequential multi-column layout whose column breaks depend on box height
/// and that content height changed between `old` and `cur`.
#[inline]
#[doc(hidden)] pub fn seq_columns_height_changed(spec: &TextSpec, old: &Node, cur: &Node, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>) -> bool {
    if !(spec.wrap
        && !spec.truncate
        && !spec.truncate_fade
        && spec.cold.text_columns.is_active()
        && spec.cold.text_columns.column_policy() == crate::text::ColumnPolicy::Sequential)
    {
        return false;
    }
    let (oi, ci) = (old_geom.inset(old), new_geom.inset(cur));
    let (oh, ch) = (old_geom.h(old), new_geom.h(cur));
    let old_h = (oh > 0.0).then(|| (oh - oi[1] - oi[3]).max(0.0));
    let new_h = (ch > 0.0).then(|| (ch - ci[1] - ci[3]).max(0.0));
    old_h != new_h
}

#[inline]
fn laid_content_width(old: &Node, old_geom: types::NodeGeom<'_>, reflow: Option<tracks::ReflowState>) -> f32 {
    let ins = old_geom.inset(old);
    (reflow.map_or_else(|| old_geom.w(old), |r| r.width) - ins[0] - ins[2]).max(0.0)
}

/// Whether a live text node moved from `old` can keep its preserved `text_layout`.
#[inline]
#[doc(hidden)] pub fn can_keep_live_text_layout(node: &Node, spec: &TextSpec, old: &Node, old_geom: types::NodeGeom<'_>, w: f32, epoch_stale: bool, reflow: Option<tracks::ReflowState>) -> bool {
    node.text_layout().is_some()
        && !epoch_stale
        && !reflow.is_some_and(|r| r.live)
        && (!text_width_sensitive(spec) || laid_content_width(old, old_geom, reflow) == w)
}

/// Drops a preserved non-paragraph layout so `TextSystem`'s cache holds the sole `Rc` reference
/// and can re-break in place without cloning shaped runs.
#[inline]
#[doc(hidden)] pub fn release_non_paragraph_layout(node: &mut Node) {
    if node.text_layout().is_some_and(|l| !matches!(l, TextLayout::Paragraphs(_))) {
        node.set_text_layout(None);
        node.set_elided(None);
    }
}

#[inline]
fn same_single_line_cold_attrs(was: &TextSpec, now: &TextSpec) -> bool {
    let wc = was.cold.get();
    let nc = now.cold.get();
    if wc.is_none() && nc.is_none() {
        return true;
    }
    if let (Some(a), Some(b)) = (wc, nc)
        && std::ptr::eq(a, b)
    {
        return a.rare.get().is_none_or(|r| {
            r.live.is_none()
                && r.advance_in.is_none()
                && r.positioned.is_none()
                && r.text_path.is_none()
        });
    }
    was.cold.live.is_none()
        && now.cold.live.is_none()
        && was.cold.advance_in.is_none()
        && now.cold.advance_in.is_none()
        && was.positioned().is_none()
        && now.positioned().is_none()
        && !was.has_text_path()
        && !now.has_text_path()
        && was.cold.text_indent.to_bits() == now.cold.text_indent.to_bits()
        && was.cold.hanging_indent == now.cold.hanging_indent
        && was.cold.blocks == now.cold.blocks
        && was.cold.code_block_style == now.cold.code_block_style
        && was.cold.line_layouts.len() == now.cold.line_layouts.len()
        && was
            .cold
            .line_layouts
            .iter()
            .zip(&now.cold.line_layouts)
            .all(|(a, b)| a.hash_bits() == b.hash_bits())
        && was.cold.middle_truncate == now.cold.middle_truncate
        && was.cold.middle_truncate_options == now.cold.middle_truncate_options
}

/// Whether an unchanged un-elided `!spec.wrap` layout on `old` can be carried onto rebuilt
/// `next` across a non-memo `Rebuild`.
#[inline]
fn can_carry_single_line_across_rebuild(
    old: &Node,
    was: &TextSpec,
    next: &Node,
    cur_text_epoch: u64,
) -> bool {
    if old.elided.is_some()
        || old.text_epoch() != cur_text_epoch
        || old.input.is_some()
        || next.input.is_some()
        || old.is_secure()
        || old.in_secure()
        || next.is_secure()
        || next.in_secure()
        || next.text_layout().is_some()
    {
        return false;
    }
    let Some(now) = next.text_spec() else { return false };
    !was.wrap
        && !now.wrap
        && !was.by_line
        && !now.by_line
        && !was.redacted
        && !now.redacted
        && was.shape().is_some()
        && was.shape() == now.shape()
        && was.align == now.align
        && was.truncate == now.truncate
        && was.truncate_fade == now.truncate_fade
        && was.max_lines == now.max_lines
        && was.exact_lines == now.exact_lines
        && was.elide() == now.elide()
        && was.spans.is_empty() == now.spans.is_empty()
        && was.content == now.content
        && (TextSpec::style_ptr_eq(was, now) || was.style == now.style)
        && same_single_line_cold_attrs(was, now)
}

/// Whether an un-elided `!spec.wrap` single-line layout still fits at content width `w` without
/// triggering `truncated` / `clamped` elision (matching `lay_out_text_inner` and
/// `elide_custom_layout` exactly).
#[inline]
#[doc(hidden)] pub fn single_line_fits_without_elision(
    layout: &TextLayout,
    spec: &TextSpec,
    w: f32,
    scale: f32,
) -> bool {
    let end_mode = || {
        spec.elide() == crate::el::Elide::End
            || (spec.elide() == crate::el::Elide::Middle
                && spec
                    .cold
                    .get()
                    .and_then(|c| c.middle_truncate.as_ref())
                    .and_then(|m| m.tail_graphemes)
                    == Some(0))
    };
    match layout {
        TextLayout::Single(l) => {
            let max_w = w * scale;
            if spec.truncate {
                let trunc_w = l
                    .get(0)
                    .map_or(l.full_width(), |ln| ln.metrics().indent + ln.metrics().advance);
                if trunc_w > max_w + 0.5 {
                    return false;
                }
            }
            let lines = spec.max_lines as usize;
            if lines > 0 {
                if l.len() > lines {
                    return false;
                }
                if end_mode() {
                    if elision::last_line_width(l, lines) > max_w + 0.5 {
                        return false;
                    }
                } else if !l.lines().all(|line| {
                    let m = line.metrics();
                    let room = (m.inline_max_coord - m.inline_min_coord).min(max_w);
                    m.indent + m.advance - m.hanging_advance <= room + 0.5
                }) {
                    return false;
                }
            }
            true
        }
        TextLayout::Custom(c) => {
            if c.scale.to_bits() != scale.to_bits() {
                return false;
            }
            let max_w = w.max(0.0) * c.scale;
            if spec.truncate && custom_first_line_width(c) > w * c.scale + 0.5 {
                return false;
            }
            let lines = spec.max_lines as usize;
            if lines > 0 {
                let n = c.measured.lines.len();
                if n > lines {
                    return false;
                }
                let line_adv = |line: &crate::text::MeasuredLine| {
                    let adv = if line.advance.is_finite() { line.advance.max(0.0) } else { 0.0 };
                    adv * c.scale
                };
                if end_mode() {
                    let last_w = n
                        .min(lines)
                        .checked_sub(1)
                        .map_or(0.0, |i| line_adv(&c.measured.lines[i]));
                    if last_w > max_w + 0.5 {
                        return false;
                    }
                } else if !c.measured.lines.iter().all(|line| line_adv(line) <= max_w + 0.5) {
                    return false;
                }
            }
            true
        }
        TextLayout::Paragraphs(_) | TextLayout::Columns(_) => false,
    }
}

/// Whether a non-live text node moved from `old` can keep its preserved `text_layout` and
/// `elided` state without calling `lay_out_text` again.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn can_keep_reused_text_layout(
    node: &Node, spec: &TextSpec, old: &Node, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>, w: f32, scale: f32, epoch_stale: bool, reflow: Option<tracks::ReflowState>,
) -> bool {
    can_keep_reused_text_layout_inner(node, spec, old, old_geom, new_geom, w, scale, epoch_stale, reflow, None)
}

/// Like [`can_keep_reused_text_layout`], also keeping plain wrapped `Start`-aligned LTR `Single`
/// layouts that fit `w` on one line or inside their cached `LayoutHints` break-width interval.
#[inline]
pub(crate) fn can_keep_reused_text_layout_with_text(
    node: &Node, spec: &TextSpec, old: &Node, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>, w: f32, scale: f32, epoch_stale: bool, reflow: Option<tracks::ReflowState>, text: &TextSystem,
) -> bool {
    can_keep_reused_text_layout_inner(node, spec, old, old_geom, new_geom, w, scale, epoch_stale, reflow, Some(text))
}
#[inline]
fn can_keep_reused_text_layout_inner(
    node: &Node, spec: &TextSpec, old: &Node, old_geom: types::NodeGeom<'_>, new_geom: types::NodeGeom<'_>, w: f32, scale: f32, epoch_stale: bool, reflow: Option<tracks::ReflowState>, text: Option<&TextSystem>,
) -> bool {
    let Some(layout) = node.text_layout() else { return false };
    if node.input.is_some() {
        // Cloned same-path inputs share `NodeCold` (`InputSpec`) and `TextSpec`. `release_kept_layouts`
        // intentionally clears `old.text_layout()` before `solve()` so in-place `TakePrev::Rebreak` keeps
        // sole `Rc` ownership on resize (`orig_para` in `relayout::measure` guards mid-solve replacement);
        // when `old.text_layout()` is still present (remount/retained/non-committing), require `Rc::ptr_eq`.
        // Permit `waiting()` here because viewport-bounded inputs already prepared caret/highlights on
        // `old` (pinned against eviction), and `fill_text` drives incremental shaping; non-inputs reject it.
        return !epoch_stale
            && reflow.is_none()
            && old.id == node.id
            && types::NodeColdSlot::cold_ptr_eq(&old.cold, &node.cold)
            && old.text_spec().is_some_and(|os| std::ptr::eq(os, spec))
            && !spec.redacted && !node.is_secure() && !node.in_secure()
            && spec.cold.advance_in.is_none()
            && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
            && laid_content_width(old, old_geom, None) == w
            && matches!(layout, TextLayout::Paragraphs(p)
                if p.max_width() == spec.wrap.then_some(w * scale + FIT_SLACK)
                    && p.align() == line_alignment(spec)
                    && old.text_layout().is_none_or(|ol| matches!(ol, TextLayout::Paragraphs(op) if std::rc::Rc::ptr_eq(op, p))));
    }
    if epoch_stale
        || matches!(
            layout,
            TextLayout::Paragraphs(p)
                if p.waiting()
                    || p.max_width() != spec.wrap.then_some(w * scale + FIT_SLACK)
                    || p.align() != line_alignment(spec)
        )
        || reflow.is_some_and(|r| r.live)
        || spec.redacted
        || node.is_secure()
        || node.in_secure()
        || spec.cold.advance_in.is_some()
        || spec.shape().is_none_or(|(sb, _)| sb != scale.to_bits())
        || seq_columns_height_changed(spec, old, node, old_geom, new_geom)
    {
        return false;
    }
    if laid_content_width(old, old_geom, reflow) == w {
        // When `node` was moved directly from `old` (`old.is_moved_stub()`) with no active
        // reflow, both `layout` and `elided` were already computed at width `w`, `scale`, and
        // `text_epoch` (`leaf_measure` never stores un-elided single-line layouts onto reused
        // nodes), so re-checking `BrokenParagraph` line widths is unnecessary.
        if (!old.is_moved_stub() || reflow.is_some())
            && !spec.wrap
            && node.elided.is_none()
            && (spec.truncate || spec.max_lines > 0)
        {
            return single_line_fits_without_elision(layout, spec, w, scale);
        }
        return true;
    }
    if !text_width_sensitive(spec) {
        return spec.align == Align::Start;
    }
    if node.elided.is_some() || spec.align != Align::Start || reflow.is_some() { return false; }
    if !spec.wrap { return single_line_fits_without_elision(layout, spec, w, scale); }
    text.is_some_and(|text| scratch::can_keep_wrapped_single(layout, spec, w, scale, text))
}

/// Whether a non-memo-reused text node that already carries an un-elided layout (a `!spec.wrap`
/// layout from `release_kept_layouts` or Taffy leaf measurement, or a wrapped `PerformLayout`
/// `Single` layout) can skip `lay_out_text` at final content width `w`.
#[inline]
#[doc(hidden)] pub fn can_keep_carried_single_line_layout(node: &Node, spec: &TextSpec, w: f32, scale: f32, epoch_stale: bool) -> bool {
    scratch::can_keep_carried_layout(node, spec, w, scale, epoch_stale)
}

/// Prior single-layout identity and elision recorded when a live-size measure drops a node's layout.
#[doc(hidden)] pub type ReleasedText = (Option<crate::text::LayoutId>, Option<(usize, usize)>);
#[doc(hidden)] pub type ReleasedTextMap = HashMap<usize, ReleasedText>;

/// Pre-measure settled `ParagraphLayout` ids (`None` when initially waiting) recorded for
/// `ReusedSpan` nodes whose layout changed during Taffy leaf measurement.
#[doc(hidden)] pub type ChangedParagraphs = Vec<(usize, Option<std::num::NonZeroU64>)>;

/// Whether an input field currently shows a multi-line placeholder whose wrapped height
/// contributes to its intrinsic layout height.
#[inline]
fn measures_placeholder(inp: &crate::el::InputSpec) -> bool {
    !inp.single_line
        && !inp.placeholder.is_empty()
        && inp.edit.text.is_empty()
        && inp.edit.preedit().is_none()
}

/// Whether `inp`'s placeholder wraps at the field's content width (shared by measure, paint and
/// frame snapshot).
#[inline]
#[doc(hidden)] pub fn placeholder_wraps(spec: &TextSpec, inp: &crate::el::InputSpec) -> bool {
    spec.wrap && !inp.single_line && !spec.cold.line_layouts.first().is_some_and(|l| l.nowrap)
}

/// Horizontal start indent (in unscaled layout device px) applied to a text field's placeholder,
/// combining first-line `text_indent`, `line_layouts[0].first_line_x`, and first-block indent.
#[doc(hidden)] pub fn placeholder_indent(spec: &TextSpec, scale: f32) -> f32 {
    let ll0_x = spec.cold.line_layouts.first().map_or(0.0, |l| l.first_line_x);
    let ti_pt = spec.cold.text_indent + ll0_x;
    let ti = if ti_pt == 0.0 || !ti_pt.is_finite() {
        0.0
    } else {
        (ti_pt * scale).clamp(-1e7, 1e7).round()
    };
    if spec.cold.blocks.first() == Some(&crate::edit::Block::Code) {
        let code_layout = spec.cold.code_block_style.layout();
        let digits = if code_layout.line_numbers {
            crate::text::code_run_digits(&spec.cold.blocks, 0)
        } else {
            0
        };
        code_layout.line_geometry(spec.style.size, scale, digits).text_x + ti
    } else {
        spec.cold.blocks.first().map_or(0.0, |b| (b.indent_pt(spec.style.size) * scale).round()) + ti
    }
}

/// Top (and bottom) vertical gap (in unscaled layout device px) reserved for an empty
/// `Block::Code` field's placeholder.
#[inline]
#[doc(hidden)] pub fn placeholder_vgap(spec: &TextSpec, scale: f32) -> f32 {
    if spec.cold.blocks.first() == Some(&crate::edit::Block::Code) {
        let code_layout = spec.cold.code_block_style.layout();
        code_layout.margin_y_px(scale) + code_layout.layout_pad_y_px(scale)
    } else {
        0.0
    }
}

/// [`crate::text::RichLayoutOptions`] used to lay out a field's placeholder (shared by measure,
/// paint and frame snapshot so line breaks, direction and alignment agree).
#[doc(hidden)] pub fn placeholder_options(
    spec: &TextSpec,
    inp: &crate::el::InputSpec,
    wraps: bool,
) -> crate::text::RichLayoutOptions {
    let pl_align = if wraps { line_alignment(spec) } else { crate::text::Alignment::Start };
    // A by-paragraph field's placeholder is a `dir="auto"` text of its own, as
    // Desktop's composer draws it: in its own direction, its field's padding with it.
    let own = !inp.single_line && spec.by_paragraph_for(spec.display_str(Some(inp)), true);
    match spec.dir() {
        crate::el::TextDir::ByteOrder => crate::text::RichLayoutOptions::new().byte_order(true),
        crate::el::TextDir::Fixed(f) if !own => crate::text::RichLayoutOptions::new().flow(Some(f)),
        crate::el::TextDir::Plaintext(Some(f)) if crate::Direction::of(&inp.placeholder).is_none() => {
            crate::text::RichLayoutOptions::new().flow(Some(f))
        }
        _ => crate::text::RichLayoutOptions::new(),
    }
    .align(pl_align)
    .mono_tab_columns(spec.cold.mono_tab_columns)
    .line_height_mode(spec.cold.line_height_mode).with_language(spec.cold.lang)
}

/// Cache key contribution for an empty multi-line field's placeholder so changing its text,
/// style, wrapping, indent, vertical code-block gap, `exact_lines` or direction invalidates
/// Taffy's cached leaf measurement.
#[doc(hidden)] pub fn placeholder_measure_key(
    inp: Option<&crate::el::InputSpec>,
    spec: &TextSpec,
    scale: f32,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some(inp) = inp.filter(|i| measures_placeholder(i)) else {
        return 0;
    };
    let bits = |v: f32| if v == 0.0 { 0u32 } else { v.to_bits() };
    let mut h = rune_core::fx::FxHasher::default();
    inp.placeholder.hash(&mut h);
    inp.placeholder_style.hash(&mut h);
    placeholder_wraps(spec, inp).hash(&mut h);
    bits(placeholder_indent(spec, scale)).hash(&mut h);
    bits(placeholder_vgap(spec, scale)).hash(&mut h);
    spec.exact_lines.hash(&mut h);
    (std::mem::discriminant(&spec.dir()), spec.cold.lang).hash(&mut h);
    h.finish() | 1
}

fn clamped_style_height(l: &BrokenParagraph, style: crate::TextStyle, spec: &TextSpec, scale: f32) -> f32 {
    let full = crate::text::spec_height_with_mode(l, style, scale, spec.exact_lines, spec.cold.line_height_mode);
    match (spec.max_lines as usize).checked_sub(1).and_then(|last| l.lines().nth(last)).filter(|_| l.len() > spec.max_lines as usize) {
        Some(line) => line.metrics().block_max_coord.ceil().min(full),
        None => full,
    }
}

/// The height (device px) of `l` as `spec` shows it: its first `max_lines` lines when set.
#[doc(hidden)] pub fn clamped_height(l: &BrokenParagraph, spec: &TextSpec, scale: f32) -> f32 {
    clamped_style_height(l, spec.style, spec, scale)
}

#[doc(hidden)] pub fn elide_custom_layout(
    text: &TextSystem,
    spec: &TextSpec,
    content: &str,
    w: f32,
    scale: f32,
    mut custom: Rc<crate::text::CustomTextLayout>,
) -> (Rc<crate::text::CustomTextLayout>, Option<Elision>) {
    let mut elided = None;
    let max_w = w * custom.scale;
    if spec.truncate && custom_first_line_width(&custom) > max_w + 0.5 {
        if let Some((cut, e)) = truncated_custom(text, spec, content, scale, max_w) {
            (custom, elided) = (cut, Some(e));
        }
    } else if let Some((cut, e)) = clamped_custom(text, spec, content, w, scale, &custom) {
        (custom, elided) = (cut, Some(e));
    }
    (custom, elided)
}
