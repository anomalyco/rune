use super::*;

mod elision;

pub(crate) use elision::Elision;
pub(in crate::runtime) use elision::{clamped, truncated};
#[cfg(test)]
pub(in crate::runtime) use elision::last_line_width;
#[cfg(test)]
use elision::{cut_bounds, has_pill_overlap};

pub(in crate::runtime) trait CeilTo {
    fn ceil_to(self, scale: f32) -> f32;
}

impl CeilTo for f32 {
    /// Rounds up to whole device pixels.
    fn ceil_to(self, scale: f32) -> f32 {
        (self * scale - 1e-3).ceil() / scale
    }
}

pub(crate) use crate::text::text_width;

/// Device px a text may run past the width it wraps at and still fit: [`text_width`] can round
/// a box up to 1e-3 px under its text, and points to device px and back loses a little more, so
/// a text laid out again in its own shrink-to-fit box would otherwise wrap its last word. Blink
/// compares both in the same `LayoutUnit`s, where they're equal.
pub(crate) const FIT_SLACK: f32 = 1.0 / 256.0;

/// How far a single-line field's text shifts left (device px) so its caret stays inside
/// `visible` device px. Unfocused fields rest at their start, like a native text field.
pub(in crate::runtime) fn single_line_scroll(scrolls: &mut HashMap<String, f32>, path: &str, inp: &crate::el::InputSpec, content: &str, layout: TextFlow<'_>, s: f32, visible: f32) -> f32 {
    if !inp.edit.focused {
        scrolls.remove(path);
        return 0.0;
    }
    let scroll = single_line_offset(scrolls.get(path).copied().unwrap_or(0.0), inp, content, layout, s, visible);
    match scrolls.get_mut(path) {
        Some(v) => *v = scroll / s,
        None => {
            scrolls.insert(path.to_owned(), scroll / s);
        }
    }
    scroll
}

/// [`single_line_scroll`] for a focused field, from its previous shift `prev` in points.
pub(in crate::runtime) fn single_line_offset(prev: f32, inp: &crate::el::InputSpec, content: &str, layout: TextFlow<'_>, s: f32, visible: f32) -> f32 {
    let style = inp.caret_style;
    let width_pt = style.map_or(crate::CaretStyle::DEFAULT_WIDTH, |st| st.width);
    let caret_w = if style.is_some() { (width_pt * s).round().max(1.0) } else { (1.5 * s).round() };
    let half = crate::runtime::paint::helpers::caret_center_offset_px(style, caret_w);
    let cx = layout.caret(caret_index(&inp.edit, content), Affinity::Downstream, width_pt * s).x0 as f32;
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
pub(crate) fn caret_index(e: &crate::edit::TextEdit, content: &str) -> usize {
    match e.preedit() {
        Some((p, Some((_, c)))) => (e.display_preedit_start() + c.min(p.len())).min(content.len()),
        Some((p, None)) => (e.display_preedit_start() + p.len()).min(content.len()),
        None => e.display_index(e.focus).min(content.len()),
    }
}

/// Parley line alignment for a text node: only wrapped text aligns per line.
pub(in crate::runtime) fn line_alignment(spec: &TextSpec) -> parley::Alignment {
    match spec.align {
        _ if spec.wrap && spec.justify => parley::Alignment::Justify,
        Align::Center if spec.wrap => parley::Alignment::Center,
        Align::End if spec.wrap => parley::Alignment::End,
        _ => parley::Alignment::Start,
    }
}

/// The rectangle a text node's laid-out lines cover inside its drawn box `r` (logical points),
/// and the layout origin its glyphs are placed from. Lines aligned inside a wrap width count
/// from their own offsets, so the rect hugs the text rather than the box.
pub(in crate::runtime) fn text_extent(inset: [f32; 4], spec: &TextSpec, layout: TextFlow<'_>, r: [f32; 4], scale: f32) -> (MRect, [f32; 2]) {
    let (x0, x1) = (r[0] + inset[0], r[0] + r[2] - inset[2]);
    let (y0, y1) = (r[1] + inset[1], r[1] + r[3] - inset[3]);
    let (lo, hi) = layout.extent().unwrap_or((0.0, layout.full_width()));
    let th = text_height(spec, layout, scale) / scale;
    let origin = [text_x(spec, x0, x1, layout.full_width() / scale, layout.flow()), text_y(spec, y0, y1, th)];
    let x = origin[0] + lo / scale;
    (MRect::new(x, origin[1], ((hi - lo) / scale).min(x1 - x).max(0.0),
        th.min((y1 - y0).max(0.0))), origin)
}

/// Where a `width`-wide text line starts between `x0` and `x1`. Wrapped text aligns each line
/// inside the wrap width itself, so it starts at `x0`. A right-to-left paragraph (`flow`, its
/// layout's base level) starts at its right edge; wrapped, its lines already end there.
pub(in crate::runtime) fn text_x(spec: &TextSpec, x0: f32, x1: f32, width: f32, flow: crate::el::Flow) -> f32 {
    use crate::el::Flow;
    if line_alignment(spec) != parley::Alignment::Start || (flow == Flow::Rtl && spec.wrap) {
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
pub(in crate::runtime) fn plain_wrap(spec: &TextSpec) -> crate::text::PlainWrap {
    if !spec.wrap {
        crate::text::PlainWrap::NoWrap
    } else if spec.wrap_anywhere() {
        crate::text::PlainWrap::Anywhere
    } else {
        crate::text::PlainWrap::Word
    }
}

/// Laid-out height of `flow` in layout device px, matching [`compute_layout_with_trailing`]'s intrinsic height.
pub(in crate::runtime) fn text_height(spec: &TextSpec, flow: TextFlow<'_>, scale: f32) -> f32 {
    match flow {
        TextFlow::Single(l) => clamped_height(l, spec, scale),
        TextFlow::Custom(c) => c.clamped_height(spec.max_lines as usize, spec.style, scale, spec.exact_lines, spec.cold.line_height_mode),
        TextFlow::Paragraphs(_) | TextFlow::Columns(_) => flow.spec_height_with_mode(spec.style, scale, spec.exact_lines, spec.cold.line_height_mode),
    }
}

/// Where a `height`-tall text layout starts vertically between content edges `y0` and `y1`.
/// Defaults to `y0` (`Align::Start`); clamps to `y0` when `height >= y1 - y0`.
pub(in crate::runtime) fn text_y(spec: &TextSpec, y0: f32, y1: f32, height: f32) -> f32 {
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
    pub(crate) fn text_cut(&self, tables: &types::NodeTables, scale: f32) -> bool {
        if self.elided.is_some() {
            return true;
        }
        let ins = tables.node_inset(self);
        self.text().is_some_and(|t| t.truncate || t.truncate_fade) && self.run_layout.is_none()
            && self.text_layout().is_some_and(|l| l.view().full_width() > (self.local.w - ins[0] - ins[2]).max(0.0) * scale + 0.5)
    }
}

/// Drops the text layouts of the last commit's nodes this pass flattened again (`nodes`, laid
/// out in `taffy`), before measuring, so the layout cache holds the only reference to each and a
/// width change re-breaks it in place rather than copying it. Nodes that leave keep theirs to
/// draw their exit. A text that was edited (typed into, streamed onto) tells the cache its old
/// version's layouts are done; one replaced by unrelated text may be shown again.
pub(in crate::runtime) fn release_kept_layouts(
    old: &mut [Node],
    nodes: &mut [Node],
    taffy: &LayoutEngine,
    text: &mut TextSystem,
    reused: &[memo_reuse::ReusedSpan],
    released_layouts: &mut Vec<Option<(NodeId, crate::text::LayoutId)>>,
) {
    if released_layouts.len() != old.len() {
        released_layouts.clear();
        released_layouts.resize(old.len(), None);
    }
    let mut sorted_buf: Vec<(usize, usize, bool)> = Vec::new();
    let ordered = reused.windows(2).all(|w| w[0].old_start <= w[1].old_start);
    if !ordered {
        sorted_buf.extend(reused.iter().map(|s| (s.old_start, s.len, s.moved)));
        sorted_buf.sort_unstable_by_key(|s| s.0);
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
                    o.set_text_layout(None);
                }
            }
            oi = end;
            continue;
        }
        let idx = oi;
        let o = &mut old[idx];
        oi += 1;
        let Some(now_idx) = taffy.mounted_node_index(o.id.0) else { continue };
        if !o.has_text() { continue; }
        let laid = o.take_text_layout();
        let Some(was) = o.text_spec() else { continue };
        if let Some(TextLayout::Single(ref l)) = laid
            && let Some(lid) = text.layout_id(l)
        {
            released_layouts[idx] = Some((o.id, lid));
        }
        let Some(next) = nodes.get_mut(now_idx).filter(|n| n.id == o.id) else { continue };
        // A by-paragraph field lays its next text out from this one, keeping the paragraphs
        // they share; measuring reads it there, and laying the text out replaces it.
        if next.text_layout().is_none()
            && (next.input.is_some() || next.text().is_some_and(|t| t.by_paragraph(false)))
            && let Some(l @ TextLayout::Paragraphs(_)) = laid
        {
            next.set_text_layout(Some(l));
        }
        if let (Some((_, shape)), Some(now)) = (was.shape(), next.text_spec()) && now.shape() != was.shape() && edited(was.display_str(o.input.as_deref()), now.display_str(next.input.as_deref())) {
            text.supersede(shape);
        }
    }
}

/// Whether `now` reads as an edit of `was`: what they share at the start and end is at least
/// half the longer one.
pub(in crate::runtime) fn edited(was: &str, now: &str) -> bool {
    let (a, b) = (was.as_bytes(), now.as_bytes());
    // Compared in blocks: a long draft's keystroke compares it in a few dozen memcmps.
    let prefix = crate::text::common_start(a, b);
    let suffix = crate::text::common_end(a, b).min(a.len().min(b.len()) - prefix);
    prefix + suffix < a.len().max(b.len()) && 2 * (prefix + suffix) >= a.len().max(b.len())
}

/// Whether a text node has detached inline, trailing, or line-widget children that
/// [`inline::place_inline_children`] must position after `place()`.
#[inline]
pub(in crate::runtime) fn needs_inline_placement(spec: &TextSpec) -> bool {
    !spec.cold.inline_boxes.is_empty()
        || spec.cold.trailing_last_line.is_some()
        || !spec.cold.line_widgets.is_empty()
}

/// Whether a text node's layout depends on its box's content width.
#[inline]
pub(in crate::runtime) fn text_width_sensitive(spec: &TextSpec) -> bool {
    spec.wrap || spec.truncate || spec.max_lines > 0
}

/// Content width `(local.w - inset[0] - inset[2]).max(0.0)` of `n`.
#[inline]
pub(in crate::runtime) fn content_width(n: &Node, tables: &types::NodeTables) -> f32 {
    let ins = tables.node_inset(n);
    (n.local.w - ins[0] - ins[2]).max(0.0)
}

/// Whether `spec` uses sequential multi-column layout whose column breaks depend on box height
/// and that content height changed between `old` and `cur`.
#[inline]
pub(in crate::runtime) fn seq_columns_height_changed(spec: &TextSpec, old: &Node, cur: &Node, tables: &types::NodeTables) -> bool {
    if !(spec.wrap
        && !spec.truncate
        && !spec.truncate_fade
        && spec.cold.text_columns.is_active()
        && spec.cold.text_columns.column_policy() == crate::text::ColumnPolicy::Sequential)
    {
        return false;
    }
    let old_ins = tables.node_inset(old);
    let cur_ins = tables.node_inset(cur);
    let old_h = (old.local.h > 0.0).then(|| (old.local.h - old_ins[1] - old_ins[3]).max(0.0));
    let new_h = (cur.local.h > 0.0).then(|| (cur.local.h - cur_ins[1] - cur_ins[3]).max(0.0));
    old_h != new_h
}

/// Whether a live text node moved from `old` can keep its preserved `text_layout`.
#[inline]
pub(in crate::runtime) fn can_keep_live_text_layout(
    node: &Node,
    spec: &TextSpec,
    old: &Node,
    tables: &types::NodeTables,
    w: f32,
    epoch_stale: bool,
) -> bool {
    node.text_layout().is_some()
        && !epoch_stale
        && (!text_width_sensitive(spec) || content_width(old, tables) == w)
}

/// Drops a preserved non-paragraph layout so `TextSystem`'s cache holds the sole `Rc` reference
/// and can re-break in place without cloning shaped runs.
#[inline]
pub(in crate::runtime) fn release_non_paragraph_layout(node: &mut Node) {
    if node.text_layout().is_some_and(|l| !matches!(l, TextLayout::Paragraphs(_))) {
        node.set_text_layout(None);
        node.set_elided(None);
    }
}

/// Whether a non-live text node moved from `old` can keep its preserved `text_layout` and
/// `elided` state without calling `lay_out_text` again.
#[inline]
pub(in crate::runtime) fn can_keep_reused_text_layout(
    node: &Node,
    spec: &TextSpec,
    old: &Node,
    tables: &types::NodeTables,
    w: f32,
    scale: f32,
    epoch_stale: bool,
) -> bool {
    node.text_layout().is_some()
        && !epoch_stale
        && node.input.is_none()
        && !spec.redacted
        && !node.is_secure()
        && spec.cold.advance_in.is_none()
        && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
        && (!text_width_sensitive(spec) || content_width(old, tables) == w)
        && !seq_columns_height_changed(spec, old, node, tables)
}

/// Prior single-layout identity and elision recorded when a live-size measure drops a node's layout.
pub(in crate::runtime) type ReleasedText = (Option<crate::text::LayoutId>, Option<(usize, usize)>);
pub(in crate::runtime) type ReleasedTextMap = HashMap<usize, ReleasedText>;

/// Lays out the flattened tree in `room`, releasing preserved non-live, non-paragraph text layouts
/// on leaves Taffy actually re-measures.
pub(in crate::runtime) fn compute_layout_mut(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32) {
    compute_layout_with_trailing_mut(taffy, root, room, nodes, tables, text, scale, &[]);
}

/// Lays out the flattened tree in `room`, using pre-measured `trailing_sizes` for text leaves
/// with [`El::trailing_on_last_line`](crate::El::trailing_on_last_line).
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn compute_layout_with_trailing(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &[Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    compute_layout_inner(taffy, root, room, false, NodesRef::Shared(nodes), tables, text, scale, trailing_sizes);
}

/// Like [`compute_layout_with_trailing`], releasing preserved layouts on re-measured leaves so
/// `TextSystem`'s cache holds the sole `Rc` reference and can re-break in place without cloning.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn compute_layout_with_trailing_mut(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    compute_layout_inner(taffy, root, room, false, NodesRef::Mut(nodes, None), tables, text, scale, trailing_sizes);
}

/// Like [`compute_layout_with_trailing_mut`], recording each released leaf's prior layout identity
/// and elision into `released` (only for stale or width-moved wrapped leaves) for in-place reflow.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn compute_layout_with_trailing_live(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, subtree: bool, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])], released: &mut ReleasedTextMap) {
    compute_layout_inner(taffy, root, room, subtree, NodesRef::Mut(nodes, Some(released)), tables, text, scale, trailing_sizes);
}

/// Like [`compute_layout_with_trailing`], rooted at an interior definite-sized ancestor
/// preserving its parent-space origin.
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn compute_subtree_layout_with_trailing(taffy: &mut LayoutEngine, subroot: SlotId, room: Size<AvailableSpace>, nodes: &[Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    compute_layout_inner(taffy, subroot, room, true, NodesRef::Shared(nodes), tables, text, scale, trailing_sizes);
}

enum NodesRef<'a> {
    Shared(&'a [Node]),
    Mut(&'a mut [Node], Option<&'a mut ReleasedTextMap>),
}

impl NodesRef<'_> {
    #[inline]
    fn as_slice(&self) -> &[Node] {
        match self {
            Self::Shared(s) => s,
            Self::Mut(m, _) => m,
        }
    }

    #[inline]
    fn drop_kept_for_measure(&mut self, i: usize, avail_w: AvailableSpace, tables: &types::NodeTables, text: &TextSystem) {
        let Self::Mut(nodes, released) = self else { return };
        let n = &mut nodes[i];
        let Some(spec) = n.text_spec() else { return };
        if spec.cold.live.is_some() || spec.positioned().is_some() || spec.cold.advance_in.is_some() || spec.redacted {
            return;
        }
        let wrap = spec.wrap;
        if n.is_secure() || !n.text_layout().is_some_and(|l| matches!(l, TextLayout::Single(_) | TextLayout::Columns(_))) {
            return;
        }
        if let Some(released) = released.as_deref_mut() {
            let stale = n.text_epoch() != text.text_epoch();
            let width_moved = wrap && matches!(avail_w, AvailableSpace::Definite(w) if w.max(0.0) != content_width(n, tables));
            if !stale && !width_moved {
                return;
            }
            let lid = n.text_layout().and_then(TextLayout::single).and_then(|l| text.layout_id(l));
            let elided = n.elided.as_ref().map(|e| (e.head, e.tail));
            released.entry(i).or_insert((lid, elided));
        }
        n.set_text_layout(None);
        n.set_elided(None);
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_layout_inner(
    taffy: &mut LayoutEngine,
    root: SlotId,
    room: Size<AvailableSpace>,
    subtree: bool,
    mut nodes: NodesRef<'_>,
    tables: &types::NodeTables,
    text: &mut TextSystem,
    scale: f32,
    trailing_sizes: &[(usize, [f32; 2])],
) {
    text.forget_diff();
    let measure = |inputs: taffy::tree::LayoutInput, ctx: Option<usize>, style: &CompactStyle| {
        let want_baseline = inputs.run_mode == taffy::tree::RunMode::PerformLayout;
        let mut leaf_baseline: Option<(f32, f32)> = None;
        let mut out = rune_taffy::compute_leaf_layout(inputs, style, |known, avail| {
            let Some(i) = ctx else { return Size::ZERO };
            nodes.drop_kept_for_measure(i, avail.width, tables, text);
            let nodes = nodes.as_slice();
            let Some(spec) = nodes[i].text() else {
                return picture_size(known, avail, nodes[i].cold.get().and_then(|c| c.pixel_aspect).unwrap_or(0.0));
            };
            if let Some(pt) = spec.positioned() {
                let [iw, ih] = pt.view_box_size().unwrap_or_else(|| {
                    let [bx, by, bw, bh] = pt.bounds();
                    [(bx + bw).max(0.0), (by + bh).max(0.0)]
                });
                return Size { width: known.width.unwrap_or(iw), height: known.height.unwrap_or(ih) };
            }
            // `known` is the border box; `avail` is already the content box (known or styled
            // size, clamped, less padding and border), which is what `lay_out_text` wraps at.
            let w = if spec.wrap {
                match avail.width {
                    AvailableSpace::Definite(w) => Some(w.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                }
            } else {
                None
            };
            if let Some((run, at)) = &spec.cold.advance_in {
                let r = text.run_layout(run, spec.style, scale);
                if let Some(w) = r.advance(*at, scale) {
                    let th = crate::text::spec_height(&r.layout, spec.style, scale, spec.exact_lines) / scale;
                    if want_baseline
                        && let Some(b) = r.layout.get(0).map(|line| line.metrics().baseline / scale).filter(|b| b.is_finite())
                    {
                        leaf_baseline = Some((b, th));
                    }
                    return Size {
                        width: known.width.unwrap_or(w),
                        height: known.height.unwrap_or(th),
                    };
                }
            }
            let live_ph = if spec.cold.live.is_some() && !spec.cold.live_reflow {
                nodes[i].cold.get().and_then(|c| c.live_placeholder.as_deref())
            } else {
                None
            };
            if let Some(ph) = live_ph
                && !spec.wrap
                && let Some((sb, ep, mut lw, lh)) = ph.single_line_size
                && sb == scale.to_bits()
                && ep == text.text_epoch()
            {
                if (spec.truncate || spec.truncate_fade || spec.max_lines > 0)
                    && let AvailableSpace::Definite(a) = avail.width
                {
                    lw = lw.min(a);
                }
                if want_baseline && let Some(b) = ph.single_line_baseline {
                    leaf_baseline = Some((b, lh));
                }
                return Size {
                    width: known.width.unwrap_or(lw),
                    height: known.height.unwrap_or(lh),
                };
            }
            let is_input = nodes[i].input.is_some();
            let laid = if let Some(ph) = live_ph {
                let mut input = spec.as_text_input(scale, false);
                input.content = &ph.content;
                input.inline_boxes = &ph.inline_boxes;
                input.shape_key = ph.shape.filter(|s| s.0 == scale.to_bits()).map(|s| s.1);
                TextLayout::Single(text.layout_live_spec(&input, scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start))
            } else if spec.cold.live.is_some()
                && !spec.wrap
                && nodes[i].elided.is_none()
                && nodes[i].text_epoch() == text.text_epoch()
                && let Some(existing) = nodes[i].text_layout()
            {
                existing.clone()
            } else if spec.cold.live.is_some()
                && nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some())
            {
                TextLayout::Single(text.layout_live_spec(&spec.as_text_input(scale, false), scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start))
            } else if !is_input && spec.wrap && !spec.truncate && !spec.truncate_fade && spec.cold.text_columns.is_active() {
                let cols = spec.cold.text_columns;
                let break_w = w.map(|w| if w == 0.0 { 0.0 } else { w * scale + FIT_SLACK * cols.count() as f32 });
                let track_w = w.map(|w| w * scale);
                let col_h = (cols.column_policy() == crate::text::ColumnPolicy::Sequential).then(|| {
                    let constrained = known.height.is_some()
                        || !style.size().height.is_auto()
                        || !style.max_size().height.is_auto();
                    if !constrained {
                        return None;
                    }
                    match avail.height {
                        AvailableSpace::Definite(h) => Some(h.max(0.0) * scale),
                        _ => { let ins = tables.node_inset(&nodes[i]); known.height.map(|h| (h - ins[1] - ins[3]).max(0.0) * scale) }
                    }
                }).flatten();
                TextLayout::Columns(text.layout_text_columns(
                    &spec.as_text_input(scale, false),
                    cols,
                    scale,
                    break_w,
                    track_w,
                    col_h,
                    spec.max_lines as usize,
                    parley::Alignment::Start,
                ))
            } else if text.has_measurer() {
                let input = spec.as_text_input_with(nodes[i].input.as_deref(), scale);
                let tw = if spec.wrap {
                    match avail.width {
                        AvailableSpace::Definite(a) => crate::text::TextWidth::AtMost(a.max(0.0)),
                        AvailableSpace::MinContent => crate::text::TextWidth::MinContent,
                        AvailableSpace::MaxContent => crate::text::TextWidth::MaxContent,
                    }
                } else {
                    crate::text::TextWidth::MaxContent
                };
                text.try_layout_custom(&input, tw, plain_wrap(spec), parley::Alignment::Start, spec.exact_lines, scale)
                    .unwrap_or_else(|| text.layout_text(&input, is_input, scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start, nodes[i].text_layout()))
            } else {
                text.layout_text(&spec.as_text_input_with(nodes[i].input.as_deref(), scale), is_input, scale, w.map(|w| w * scale + FIT_SLACK), parley::Alignment::Start, nodes[i].text_layout())
            };
            let l = laid.view();
            // Spaces hanging past a wrapped line's end take no room, as in CSS.
            let mut lw = text_width(if w.is_some() { l.width() } else { l.full_width() }) / scale;
            let text_h = text_height(spec, l, scale) / scale;
            if want_baseline && let Some(base_px) = l.first_baseline() {
                leaf_baseline = Some((base_px / scale, text_h));
            }
            let mut lh = text_h;
            if let Some(trailing) = spec.cold.trailing_last_line
                && let Some(single) = laid.single()
                && let Some([child_w, child_h]) = inline::trailing_size(trailing_sizes, i)
            {
                let cw = match avail.width {
                    AvailableSpace::Definite(a) => Some(a.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                };
                let tp = inline::trailing_layout(
                    single,
                    spec,
                    nodes[i].flow,
                    Some(spec.display_str(nodes[i].input.as_deref())),
                    trailing.gap,
                    child_w,
                    child_h,
                    cw,
                    scale,
                );
                lw = lw.max(tp.min_width);
                lh = tp.total_height;
            }
            if (spec.truncate || spec.truncate_fade || spec.max_lines > 0)
                && let AvailableSpace::Definite(a) = avail.width
            {
                lw = lw.min(a);
            }
            if known.height.is_none()
                && !matches!(l, TextFlow::Custom(_))
                && let Some(inp) = nodes[i].input.as_deref()
            {
                lh = lh.max(placeholder_height(text, inp, spec, scale, w) / scale);
            }
            Size {
                width: known.width.unwrap_or(lw),
                height: known.height.unwrap_or(lh),
            }
        });
        if let (Some(i), Some((base_pt, text_h_pt))) = (ctx, leaf_baseline)
            && let Some(spec) = nodes.as_slice()[i].text_spec()
        {
            let (top_inset, bottom_inset) = vertical_inset(style, inputs.parent_size.width);
            let origin_y = text_y(spec, top_inset, out.size.height - bottom_inset, text_h_pt);
            let b = origin_y + base_pt;
            if b.is_finite() {
                out.baselines = taffy::tree::Baselines::from_first(Some(b));
            }
        }
        out
    };
    if subtree {
        taffy.compute_subtree_layout(root, room, measure);
    } else {
        taffy.compute_layout(root, room, measure);
    }
}

/// Resolved `(top, bottom)` padding + border inset in points for a leaf node, matching
/// `taffy::compute_leaf_layout` (percentage insets resolve against the parent's width).
#[inline]
fn vertical_inset(style: &CompactStyle, parent_width: Option<f32>) -> (f32, f32) {
    use taffy::util::ResolveOrZero as _;
    let pad = taffy::style::CoreStyle::padding(style);
    let border = taffy::style::CoreStyle::border(style);
    let top = pad.top.resolve_or_zero(parent_width, |_, _| 0.0)
        + border.top.resolve_or_zero(parent_width, |_, _| 0.0);
    let bottom = pad.bottom.resolve_or_zero(parent_width, |_, _| 0.0)
        + border.bottom.resolve_or_zero(parent_width, |_, _| 0.0);
    (top, bottom)
}

/// A measured picture's size (`flatten::Picture::Measured`): the side it's given, and the other
/// from its image's `ratio`; with neither given, as wide as its room.
fn picture_size(known: Size<Option<f32>>, avail: Size<AvailableSpace>, ratio: f32) -> Size<f32> {
    if ratio <= 0.0 { return Size { width: known.width.unwrap_or(0.0), height: known.height.unwrap_or(0.0) }; }
    let room = match avail.width {
        AvailableSpace::Definite(w) => Some(w.max(0.0)),
        _ => None,
    };
    let width = known.width.or(known.height.map(|h| h * ratio)).or(room).unwrap_or(0.0);
    Size { width, height: known.height.unwrap_or(width / ratio) }
}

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
pub(in crate::runtime) fn placeholder_wraps(spec: &TextSpec, inp: &crate::el::InputSpec) -> bool {
    spec.wrap && !inp.single_line && !spec.cold.line_layouts.first().is_some_and(|l| l.nowrap)
}

/// Horizontal start indent (in unscaled layout device px) applied to a text field's placeholder,
/// combining first-line `text_indent`, `line_layouts[0].first_line_x`, and first-block indent.
pub(in crate::runtime) fn placeholder_indent(spec: &TextSpec, scale: f32) -> f32 {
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
pub(in crate::runtime) fn placeholder_vgap(spec: &TextSpec, scale: f32) -> f32 {
    if spec.cold.blocks.first() == Some(&crate::edit::Block::Code) {
        let code_layout = spec.cold.code_block_style.layout();
        code_layout.margin_y_px(scale) + code_layout.layout_pad_y_px(scale)
    } else {
        0.0
    }
}

/// [`crate::text::RichLayoutOptions`] used to lay out a field's placeholder (shared by measure,
/// paint and frame snapshot so line breaks, direction and alignment agree).
pub(in crate::runtime) fn placeholder_options(
    spec: &TextSpec,
    inp: &crate::el::InputSpec,
    wraps: bool,
) -> crate::text::RichLayoutOptions {
    let pl_align = if wraps { line_alignment(spec) } else { parley::Alignment::Start };
    // A by-paragraph field's placeholder is a `dir="auto"` text of its own, as
    // Desktop's composer draws it: in its own direction, its field's padding with it.
    let own = spec.by_paragraph_for(spec.display_str(Some(inp)), true);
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
    .line_height_mode(spec.cold.line_height_mode)
}

/// Cache key contribution for an empty multi-line field's placeholder so changing its text,
/// style, wrapping, indent, vertical code-block gap, `exact_lines` or direction invalidates
/// Taffy's cached leaf measurement.
pub(in crate::runtime) fn placeholder_measure_key(
    inp: Option<&crate::el::InputSpec>,
    spec: &TextSpec,
    scale: f32,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let Some(inp) = inp.filter(|i| measures_placeholder(i)) else {
        return 0;
    };
    let bits = |v: f32| if v == 0.0 { 0u32 } else { v.to_bits() };
    let mut h = rustc_hash::FxHasher::default();
    inp.placeholder.hash(&mut h);
    inp.placeholder_style.hash(&mut h);
    placeholder_wraps(spec, inp).hash(&mut h);
    bits(placeholder_indent(spec, scale)).hash(&mut h);
    bits(placeholder_vgap(spec, scale)).hash(&mut h);
    spec.exact_lines.hash(&mut h);
    std::mem::discriminant(&spec.dir()).hash(&mut h);
    h.finish() | 1
}

/// Laid-out height (device px) of an empty multi-line field's placeholder at `width_pt`, matching
/// `paint_text_field` (respecting `max_lines`, `line_height_mode`, and `Block::Code` vertical
/// spacing). Returns `0.0` for single-line, non-empty, IME-composing, or placeholder-less fields.
fn placeholder_height(
    text: &mut TextSystem,
    inp: &crate::el::InputSpec,
    spec: &TextSpec,
    scale: f32,
    width_pt: Option<f32>,
) -> f32 {
    if !measures_placeholder(inp) {
        return 0.0;
    }
    let wraps = placeholder_wraps(spec, inp);
    let wrap = if wraps {
        let indent = placeholder_indent(spec, scale);
        width_pt.map(|w| (w * scale - indent).max(0.0) + FIT_SLACK)
    } else {
        None
    };
    let style = inp.placeholder_style.unwrap_or(spec.style);
    let options = placeholder_options(spec, inp, wraps);
    let l = text.layout_rich_with(&inp.placeholder, &[], style, scale, wrap, options);
    let h = clamped_style_height(&l, style, spec, scale);
    if spec.max_lines == 0 {
        h + 2.0 * placeholder_vgap(spec, scale)
    } else {
        h
    }
}

fn clamped_style_height(l: &Layout<Ink>, style: crate::TextStyle, spec: &TextSpec, scale: f32) -> f32 {
    let full = crate::text::spec_height_with_mode(l, style, scale, spec.exact_lines, spec.cold.line_height_mode);
    match (spec.max_lines as usize).checked_sub(1).and_then(|last| l.lines().nth(last)).filter(|_| l.len() > spec.max_lines as usize) {
        Some(line) => line.metrics().block_max_coord.ceil().min(full),
        None => full,
    }
}

/// The height (device px) of `l` as `spec` shows it: its first `max_lines` lines when set.
pub(in crate::runtime) fn clamped_height(l: &Layout<Ink>, spec: &TextSpec, scale: f32) -> f32 {
    clamped_style_height(l, spec.style, spec, scale)
}
#[cfg(test)]
#[path = "text_layout_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "text_layout_reuse_tests.rs"]
mod reuse_tests;
