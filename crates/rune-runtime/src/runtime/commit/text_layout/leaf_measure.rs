//! Taffy leaf measurement for text, input placeholders, and pictures.
use super::*;

/// Lays out the flattened tree in `room`, releasing preserved non-live, non-paragraph text layouts
/// on leaves Taffy actually re-measures.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_mut(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>) {
    compute_layout_with_trailing_mut(taffy, root, room, nodes, tables, text, scale, &[], departing_glides);
}

/// Shapes an uncached (`Keep::Secret`) constant-length bullet-mask Parley layout for an unmasked
/// secure text leaf strictly during [`Runtime::frame_snapshot`](crate::Runtime::frame_snapshot).
#[doc(hidden)] pub fn layout_masked_secure_snapshot(
    text: &mut TextSystem,
    spec: &TextSpec,
    scale: f32,
) -> std::rc::Rc<crate::text::BrokenParagraph> {
    let mut mask_input = spec.as_text_input_unkeyed(crate::edit::MULTILINE_SECURE_MASK, spec.style);
    mask_input.blocks = &[];
    mask_input.pills = &[];
    mask_input.span_boxes = &[];
    mask_input.inline_boxes = &[];
    mask_input.line_widgets = &[];
    mask_input.no_wrap_ranges = &[];
    mask_input.span_styles = &[];
    mask_input.line_layouts = &[];
    mask_input.text_indent = 0.0;
    mask_input.hanging_indent = crate::text::HangingIndent::None;
    mask_input.wrap_anywhere = false;
    mask_input.pretty = false;
    mask_input.total_fit = false;
    mask_input.redacted = true;
    mask_input.masked_display = false;
    mask_input.by_line = false;
    mask_input.by_paragraph = false;
    text.layout_for_spec(&mask_input, scale, None, line_alignment(spec))
}

/// Lays out the flattened tree in `room`, using pre-measured `trailing_sizes` for text leaves
/// with [`El::trailing_on_last_line`](crate::El::trailing_on_last_line).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &[Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_inner(taffy, root, room, false, NodesRef::Shared(nodes), tables, text, scale, trailing_sizes, false, true, None, &mut scratch);
}

/// Like [`compute_layout_with_trailing`], measuring every non-empty unmasked `.secure()` text leaf
/// with the constant-length bullet mask (`MULTILINE_SECURE_MASK`) via uncached `Keep::Secret`
/// Parley shaping strictly for [`Runtime::frame_snapshot`](crate::Runtime::frame_snapshot).
#[cfg_attr(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing_masked(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &[Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_inner(taffy, root, room, false, NodesRef::Shared(nodes), tables, text, scale, trailing_sizes, true, true, None, &mut scratch);
}

/// Like [`compute_layout_with_trailing`], releasing preserved layouts on re-measured leaves so
/// `TextSystem`'s cache holds the sole `Rc` reference and can re-break in place without cloning.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing_mut(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])], departing_glides: Option<&mut crate::runtime::motion::tracks::DepartingGlides>) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_inner(taffy, root, room, false, NodesRef::Mut(nodes, None, None, departing_glides, None), tables, text, scale, trailing_sizes, false, true, None, &mut scratch);
}

/// Like [`compute_layout_with_trailing_mut`], also storing freshly measured `Alignment::Start`
/// single-line layouts onto newly flattened nodes outside `reused` spans so `solve_inner` skips
/// redundant `TextSystem` lookups without clobbering reused nodes' prior `text_epoch` or elision,
/// and recording `reused` leaves whose `ParagraphLayout` changed during measurement.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing_for_solve(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, nodes: &mut [Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])], reused: &[memo_reuse::ReusedSpan], departing_glides: &mut crate::runtime::motion::tracks::DepartingGlides, para_changed: &mut ChangedParagraphs, has_secure: bool) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_inner(taffy, root, room, false, NodesRef::Mut(nodes, None, Some(reused), Some(departing_glides), Some(para_changed)), tables, text, scale, trailing_sizes, false, has_secure, None, &mut scratch);
}

/// Like [`compute_layout_with_trailing_mut`], recording each released leaf's prior layout identity
/// and elision into `released` (only for stale or width-moved wrapped leaves) for in-place reflow.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing_live(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, subtree: bool, nodes: &mut [Node], tables: &types::NodeTables, overrides: &HashMap<NodeId, MRect>, range: std::ops::Range<usize>, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])], released: &mut ReleasedTextMap) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_with_trailing_live_scratch(taffy, root, room, subtree, nodes, tables, overrides, range, None, text, scale, trailing_sizes, released, &mut scratch);
}

/// Like [`compute_layout_with_trailing_live`], reusing caller-pooled `scratch` and optionally
/// iterating pre-indexed ascending `text_nodes` when capturing wrapped-text `prev_widths`.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_layout_with_trailing_live_scratch(taffy: &mut LayoutEngine, root: SlotId, room: Size<AvailableSpace>, subtree: bool, nodes: &mut [Node], tables: &types::NodeTables, overrides: &HashMap<NodeId, MRect>, range: std::ops::Range<usize>, text_nodes: Option<&[usize]>, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])], released: &mut ReleasedTextMap, scratch: &mut MeasureScratch) {
    compute_layout_inner(taffy, root, room, subtree, NodesRef::Mut(nodes, Some((released, range, overrides)), None, None, None), tables, text, scale, trailing_sizes, false, true, text_nodes, scratch);
}

/// Like [`compute_layout_with_trailing`], rooted at an interior definite-sized ancestor
/// preserving its parent-space origin.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn compute_subtree_layout_with_trailing(taffy: &mut LayoutEngine, subroot: SlotId, room: Size<AvailableSpace>, nodes: &[Node], tables: &types::NodeTables, text: &mut TextSystem, scale: f32, trailing_sizes: &[(usize, [f32; 2])]) {
    let mut scratch = scratch::take_measure_scratch(); compute_layout_inner(taffy, subroot, room, true, NodesRef::Shared(nodes), tables, text, scale, trailing_sizes, false, true, None, &mut scratch);
}

#[inline]
fn is_in_reused(reused: &[memo_reuse::ReusedSpan], i: usize) -> bool {
    if reused.is_empty() {
        return false;
    }
    let idx = reused.partition_point(|s| s.new_start + s.len <= i);
    reused.get(idx).is_some_and(|s| i >= s.new_start && i < s.new_start + s.len)
}

enum NodesRef<'a> {
    Shared(&'a [Node]),
    Mut(
        &'a mut [Node],
        Option<(&'a mut ReleasedTextMap, std::ops::Range<usize>, &'a HashMap<NodeId, MRect>)>,
        Option<&'a [memo_reuse::ReusedSpan]>,
        Option<&'a mut crate::runtime::motion::tracks::DepartingGlides>,
        Option<&'a mut ChangedParagraphs>,
    ),
}

impl NodesRef<'_> {
    #[inline]
    fn as_slice(&self) -> &[Node] {
        match self {
            Self::Shared(s) => s,
            Self::Mut(m, _, _, _, _) => m,
        }
    }

    /// Only newly flattened nodes outside `reused` spans may cache a fresh Taffy measurement onto
    /// `nodes[i]`: reused/relayout nodes keep their original `text_epoch` and dropped-elision
    /// state untouched so `solve_inner` always performs elision and paint-epoch invalidation.
    #[inline]
    fn can_store_single_line(&self, i: usize) -> bool {
        matches!(self, Self::Mut(_, None, Some(reused), _, _) if !is_in_reused(reused, i))
    }

    #[inline]
    fn store_single_line_layout(&mut self, i: usize, layout: TextLayout, epoch: u64) {
        if let Self::Mut(nodes, None, Some(_), _, _) = self {
            let n = &mut nodes[i];
            n.set_text_layout(Some(layout));
            n.set_text_epoch(epoch);
            n.set_elided(None);
        }
    }

    #[inline]
    fn take_matching_paragraphs(&mut self, i: usize, avail_w: AvailableSpace, scale: f32, has_secure: bool) -> Option<TextLayout> {
        let Self::Mut(nodes, released, _, _, para_changed) = self else { return None };
        let Some(TextLayout::Paragraphs(p)) = nodes[i].text_layout() else { return None };
        let is_input = nodes[i].input.is_some();
        if (!is_input && released.is_none() && para_changed.is_none()) || (has_secure && types::TreeState::node_is_secure_in(nodes, i)) { return None; }
        let spec = nodes[i].text()?;
        if spec.redacted || scratch::has_non_plain_text_extra(spec) { return None; }
        let wrap_px = match (spec.wrap, avail_w) {
            (true, AvailableSpace::Definite(w)) if w > 0.0 => Some(w * scale + FIT_SLACK),
            (false, _) => None,
            _ => return None,
        };
        let align = line_alignment(spec);
        if !is_input && align != crate::text::Alignment::Start && p.max_width() == wrap_px && p.align() == align { return None; }
        nodes[i].take_text_layout()
    }

    #[inline]
    fn restore_input_layout(&mut self, i: usize, layout: TextLayout, prev_para: Option<(std::num::NonZeroU64, bool)>) {
        if let Self::Mut(nodes, released, reused, _, para_changed) = self {
            let changed = prev_para.is_some_and(|(old_id, _)| {
                !matches!(&layout, TextLayout::Paragraphs(p) if p.id() == old_id)
            });
            if changed {
                if let Some((released, _, _)) = released.as_mut() {
                    released.entry(i).or_insert((None, None));
                }
                if let Some(para_changed) = para_changed.as_deref_mut()
                    && reused.is_some_and(|r| is_in_reused(r, i))
                {
                    para_changed.push((i, prev_para.and_then(|(id, waiting)| (!waiting).then_some(id))));
                }
            }
            nodes[i].set_text_layout(Some(layout));
        }
    }

    #[inline]
    fn drop_kept_for_measure(
        &mut self,
        i: usize,
        avail_w: AvailableSpace,
        prev_widths: &[(usize, f32)],
        text: &TextSystem,
        scale: f32,
        has_secure: bool,
    ) -> bool {
        let Self::Mut(nodes, released, _, departing_glides, _) = self else { return false };
        if !nodes[i].text_layout().is_some_and(|l| matches!(l, TextLayout::Single(_) | TextLayout::Columns(_)))
            || (has_secure && types::TreeState::node_is_secure_in(nodes, i))
        {
            return false;
        }
        let n = &mut nodes[i];
        let Some(spec) = n.text_spec() else { return false };
        if spec.redacted || scratch::has_non_plain_text_extra(spec) { return false; }
        let wrap = spec.wrap;
        if n.elided.is_none()
            && n.text_epoch() == text.text_epoch()
            && n.input.is_none()
            && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
            && (!wrap
                || matches!(
                    avail_w,
                    AvailableSpace::Definite(w)
                        if n.text_layout().is_some_and(|l| scratch::can_keep_wrapped_single(l, spec, w, scale, text))
                ))
        {
            return false;
        }
        if let Some((released, _, _)) = released.as_mut() {
            let stale = n.text_epoch() != text.text_epoch();
            let prev_cw = prev_widths.binary_search_by_key(&i, |&(k, _)| k).map_or(0.0, |p| prev_widths[p].1);
            let width_moved = wrap && match avail_w {
                AvailableSpace::Definite(w) => w.max(0.0) != prev_cw,
                AvailableSpace::MinContent => prev_cw != 0.0,
                AvailableSpace::MaxContent => false,
            };
            if !stale && !width_moved {
                return false;
            }
            let lid = n.text_layout().and_then(TextLayout::single).and_then(|l| text.layout_id(l));
            let elided = n.elided.as_ref().map(|e| (e.head, e.tail));
            released.entry(i).or_insert((lid, elided));
        }
        if let Some(glides) = departing_glides.as_deref_mut() {
            crate::runtime::motion::tracks::record_departing_glide(glides, n);
        }
        n.set_text_layout(None);
        n.set_elided(None);
        true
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
    mask_unmasked_secure: bool,
    has_secure: bool,
    text_nodes: Option<&[usize]>,
    scratch: &mut MeasureScratch,
) {
    text.forget_diff();
    scratch.clear();
    if let NodesRef::Mut(ref ns, Some((_, ref range, overrides)), ..) = nodes {
        scratch.fill_prev_widths(taffy, ns, overrides, range, text_nodes);
    }
    let MeasureScratch { min_content: min_content_cache, min_content_width: min_content_width_cache, wrapped_size, prev_widths, dropped_in_measure } = scratch;
    let prev_widths = prev_widths.as_slice();
    let measure = |inputs: LayoutInput, ctx: Option<usize>, style: &CompactStyle| {
        let Some(i) = ctx else { return rune_layout::compute_leaf_layout(inputs, style, |_, _| Size::ZERO); };
        let want_baseline = inputs.run_mode == RunMode::PerformLayout;
        let mut leaf_baseline: Option<(f32, f32)> = None;
        let mut out = rune_layout::compute_leaf_layout(inputs, style, |known, avail| {
            let is_horiz_min = inputs.run_mode == RunMode::ComputeSize
                && inputs.axis == rune_layout::types::RequestedAxis::Horizontal
                && avail.width == AvailableSpace::MinContent;
            let prev_def_width = if is_horiz_min {
                let tl = nodes.as_slice()[i].text_layout();
                tl.and_then(TextLayout::single)
                    .and_then(|l| l.max_width)
                    .filter(|w| *w > 0.0)
            } else {
                None
            };
            if nodes.drop_kept_for_measure(i, avail.width, prev_widths, text, scale, has_secure) {
                dropped_in_measure.insert(i);
            }
            let can_store = nodes.can_store_single_line(i) && (dropped_in_measure.is_empty() || !dropped_in_measure.contains(&i));
            let mut taken_input_prev = (!mask_unmasked_secure).then(|| nodes.take_matching_paragraphs(i, avail.width, scale, has_secure)).flatten();
            let taken_input_id = match taken_input_prev.as_ref() {
                Some(TextLayout::Paragraphs(p)) => Some((p.id(), p.waiting())),
                _ => None,
            };
            let took_input_prev = taken_input_prev.is_some();
            let (out_size, store_laid, restore_input_laid) = {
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
            if let Some(tp) = spec.text_path() {
                let [iw, ih] = tp.view_box_size().unwrap_or_else(|| {
                    tp.path().bounds().map_or([0.0, 0.0], |[bx, by, bw, bh]| {
                        let min_h = spec.style.line_px().max(spec.style.size).max(0.0);
                        [(bx + bw).max(0.0), (by + bh).max(min_h).max(0.0)]
                    })
                });
                return Size { width: known.width.unwrap_or(iw), height: known.height.unwrap_or(ih) };
            }
            // `known` is the border box; `avail` is already the content box (known or styled
            // size, clamped, less padding and border), which is what `lay_out_text` wraps at.
            // `MinContent` passes `Some(0.0)` without `FIT_SLACK` so `TextSystem` recognizes the
            // min-content probe and re-breaks it in place for the subsequent `Definite` pass.
            let (w, min_content) = if spec.wrap {
                match avail.width {
                    AvailableSpace::Definite(w) => (Some(w.max(0.0)), false),
                    AvailableSpace::MinContent => (Some(0.0), true),
                    AvailableSpace::MaxContent => (None, false),
                }
            } else {
                (None, false)
            };
            let cache_min_content = min_content
                && !(nodes[i].input.is_none()
                    && spec.wrap
                    && !spec.truncate
                    && !spec.truncate_fade
                    && spec.cold.text_columns.is_active()
                    && spec.cold.text_columns.column_policy() == crate::text::ColumnPolicy::Sequential);
            // Non-input horizontal text MinContent layout never inspects `known.height` (only
            // `input` placeholder height depends on `known.height.is_none()`, and even then a
            // definite `known.height` ignores `ch`). Sharing the cached probe skips redundant
            // post-row MinContent re-breaks without bypassing height-dependent non-text leaves.
            if cache_min_content && !min_content_cache.is_empty() {
                let min_key = (i, nodes[i].input.is_some() && known.height.is_none());
                let cached_min = min_content_cache
                    .get(&min_key)
                    .or_else(|| known.height.is_some().then(|| min_content_cache.get(&(i, true))).flatten());
                if let Some(&(ep, cw, ch, cbase)) = cached_min && ep == text.text_epoch() {
                    if want_baseline { leaf_baseline = cbase; }
                    return Size { width: known.width.unwrap_or(cw), height: known.height.unwrap_or(ch) };
                }
            }
            let wrap_px = w.map(|w| if min_content { 0.0 } else { w * scale + FIT_SLACK });
            let node_secure = has_secure && types::TreeState::node_is_secure_in(nodes, i);
            let is_hidden_single_secure = nodes[i]
                .input
                .as_ref()
                .is_some_and(|inp| inp.single_line && (node_secure || inp.edit.is_secure()));
            let is_masked_secure = mask_unmasked_secure
                && ((node_secure && nodes[i].has_unmasked_text_if_secure()) || is_hidden_single_secure)
                && !spec.display_str(nodes[i].input.as_deref()).is_empty();
            if !is_masked_secure && let Some((run, at)) = &spec.cold.advance_in {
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
            let live_ph = if !is_masked_secure && spec.cold.live.is_some() && !spec.cold.live_reflow {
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
            let clamped_wrap = !is_input && spec.max_lines > 0 && spec.wrap && !spec.truncate && !spec.truncate_fade;
            let epoch_before = text.text_epoch();
            let existing_layout = if !is_masked_secure
                && live_ph.is_none()
                && nodes[i].elided.is_none()
                && nodes[i].text_epoch() == epoch_before
            {
                if !spec.wrap {
                    let can_reuse = if spec.cold.live.is_some() {
                        !spec.cold.live_reflow
                    } else {
                        !is_input
                            && !node_secure
                            && !spec.redacted
                            && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
                    };
                    if can_reuse {
                        nodes[i].text_layout().filter(|l| {
                            spec.cold.live.is_some()
                                || match l {
                                    TextLayout::Single(_) => true,
                                    TextLayout::Custom(_) => text.has_measurer() && spec.spans.is_empty(),
                                    TextLayout::Paragraphs(_) | TextLayout::Columns(_) => false,
                                }
                        })
                    } else {
                        None
                    }
                } else if !min_content
                    && !is_input
                    && !node_secure
                    && !spec.redacted
                    && spec.cold.live.is_none()
                    && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits())
                {
                    let ts: &TextSystem = text;
                    w.and_then(|w| nodes[i].text_layout().filter(|l| scratch::can_keep_wrapped_single(l, spec, w, scale, ts)))
                } else {
                    None
                }
            } else {
                None
            };
            let can_memo_wrapped = !min_content && w.is_some_and(f32::is_finite) && !is_input
                && !took_input_prev && !is_masked_secure && !node_secure && live_ph.is_none()
                && !text.has_measurer() && scratch::wrapped_plain_eligible(spec);
            let can_store_wrapped = scratch::can_store_wrapped_layout(can_store, want_baseline, can_memo_wrapped, w, &nodes[i], spec, scale.to_bits());
            if can_memo_wrapped && !can_store_wrapped && !wrapped_size.is_empty()
                && let Some(wp) = wrap_px
                && let Some(&(ep, wb, cw, ch, cbase)) = wrapped_size.get(&i)
                && ep == epoch_before && wb == wp.to_bits()
            {
                if want_baseline { leaf_baseline = cbase; }
                return Size { width: known.width.unwrap_or(cw), height: known.height.unwrap_or(ch) };
            }
            let can_store_fresh = can_store && existing_layout.is_none() && !is_masked_secure
                && live_ph.is_none() && !is_input && !node_secure && !spec.redacted
                && spec.cold.live.is_none() && !spec.wrap && spec.align == Align::Start
                && nodes[i].text_layout().is_none() && spec.shape().is_some_and(|(sb, _)| sb == scale.to_bits());
            let vc = inputs.vertical_margins_are_collapsible;
            let width_only_min = min_content && is_horiz_min && !vc.start && !vc.end
                && known.width.is_none() && !took_input_prev && !is_masked_secure
                && !node_secure && !nodes[i].has_unmasked_secret() && !spec.redacted
                && live_ph.is_none() && spec.cold.live.is_none() && !clamped_wrap
                && !spec.truncate && !spec.truncate_fade && spec.max_lines == 0
                && (spec.spans.is_empty() || spec.spans.proof().is_paint_only()) && !spec.cold.text_columns.is_active()
                && spec.cold.trailing_last_line.is_none()
                && CoreStyle::aspect_ratio(style).is_none() && !text.has_measurer();
            if width_only_min {
                let h = known.height.unwrap_or(0.0);
                if !min_content_width_cache.is_empty() && let Some(&(ep, cw)) = min_content_width_cache.get(&i) && ep == epoch_before { return Size { width: cw, height: h }; }
                let mut input = spec.as_text_input_with(nodes[i].input.as_deref(), scale);
                input.spans = &[];
                if let Some(min_w_px) = text.try_measure_min_content_width_only(&input, scale, prev_def_width) {
                    let lw = text_width(min_w_px) / scale;
                    min_content_width_cache.insert(i, (text.text_epoch(), lw));
                    return Size { width: lw, height: h };
                }
            }
            let fresh_laid = if existing_layout.is_some() {
                None
            } else {
                Some(if is_masked_secure {
                    TextLayout::Single(layout_masked_secure_snapshot(text, spec, scale))
                } else if let Some(ph) = live_ph {
                    let mut input = spec.as_text_input(scale, false);
                    input.content = &ph.content;
                    input.inline_boxes = &ph.inline_boxes;
                    input.shape_key = ph.shape.filter(|s| s.0 == scale.to_bits()).map(|s| s.1);
                    TextLayout::Single(text.layout_live_spec(&input, scale, wrap_px, crate::text::Alignment::Start))
                } else if spec.cold.live.is_some()
                    && nodes[i].cold.get().is_some_and(|c| c.live_text_seen.is_some())
                {
                    if clamped_wrap {
                        TextLayout::Single(layout_clamped_for_measure(text, spec, spec.content_str(), scale, w, true))
                    } else {
                        TextLayout::Single(text.layout_live_spec(&spec.as_text_input(scale, false), scale, wrap_px, crate::text::Alignment::Start))
                    }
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
                            _ => { let (ti, bi) = vertical_inset(style, inputs.parent_size.width); known.height.map(|h| (h - ti - bi).max(0.0) * scale) }
                        }
                    }).flatten();
                    if spec.max_lines > 0 {
                        TextLayout::Columns(layout_clamped_columns_for_measure(text, spec, cols, scale, break_w, track_w, col_h))
                    } else {
                        TextLayout::Columns(text.layout_text_columns(
                            &spec.as_text_input(scale, false),
                            cols,
                            scale,
                            break_w,
                            track_w,
                            col_h,
                            0,
                            crate::text::Alignment::Start,
                        ))
                    }
                } else if text.has_measurer() && spec.spans.is_empty() && !nodes[i].has_unmasked_secret() {
                    let tw = if spec.wrap {
                        match avail.width {
                            AvailableSpace::Definite(a) => crate::text::TextWidth::AtMost(a.max(0.0)),
                            AvailableSpace::MinContent => crate::text::TextWidth::MinContent,
                            AvailableSpace::MaxContent => crate::text::TextWidth::MaxContent,
                        }
                    } else {
                        crate::text::TextWidth::MaxContent
                    };
                    if clamped_wrap {
                        try_layout_custom_clamped_probe(text, spec, spec.content_str(), tw, plain_wrap(spec), crate::text::Alignment::Start, scale)
                            .map(|(c, _)| TextLayout::Custom(c))
                            .unwrap_or_else(|| TextLayout::Single(layout_clamped_for_measure(text, spec, spec.content_str(), scale, w, false)))
                    } else {
                        let mut input = spec.as_text_input_with(nodes[i].input.as_deref(), scale);
                        if node_secure {
                            input.redacted = true;
                            input.by_paragraph = false;
                        }
                        text.try_layout_custom(&input, tw, plain_wrap(spec), crate::text::Alignment::Start, spec.exact_lines, scale)
                            .unwrap_or_else(|| match taken_input_prev.take() {
                                Some(prev) => text.layout_text_owned(&input, is_input, scale, wrap_px, crate::text::Alignment::Start, Some(prev)),
                                None => text.layout_text(&input, is_input, scale, wrap_px, crate::text::Alignment::Start, nodes[i].text_layout()),
                            })
                    }
                } else if clamped_wrap {
                    TextLayout::Single(layout_clamped_for_measure(text, spec, spec.content_str(), scale, w, false))
                } else {
                    let mut input = spec.as_text_input_with(nodes[i].input.as_deref(), scale);
                    if node_secure {
                        input.redacted = true;
                        input.by_paragraph = false;
                    }
                    match taken_input_prev.take() {
                        Some(prev) => text.layout_text_owned(&input, is_input, scale, wrap_px, crate::text::Alignment::Start, Some(prev)),
                        None => text.layout_text(&input, is_input, scale, wrap_px, crate::text::Alignment::Start, nodes[i].text_layout()),
                    }
                })
            };
            let l = match (existing_layout, fresh_laid.as_ref()) {
                (Some(existing), _) => existing.view(),
                (None, Some(fresh)) => fresh.view(),
                (None, None) => unreachable!(),
            };
            // Spaces hanging past a wrapped line's end take no room, as in CSS.
            let mut lw = text_width(if w.is_some() { l.width() } else { l.full_width() }) / scale;
            let text_h = text_height(spec, l, scale) / scale;
            let measured_baseline = (want_baseline || cache_min_content || can_memo_wrapped)
                .then(|| l.first_baseline().map(|base_px| (base_px / scale, text_h)))
                .flatten();
            if want_baseline {
                leaf_baseline = measured_baseline;
            }
            let mut lh = text_h;
            if let Some(trailing) = spec.cold.trailing_last_line
                && matches!(l, TextFlow::Single(_) | TextFlow::Custom(_) | TextFlow::Paragraphs(_))
                && let Some([child_w, child_h]) = inline::trailing_size(trailing_sizes, i)
            {
                let cw = match avail.width {
                    AvailableSpace::Definite(a) => Some(a.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                };
                let tp = inline::trailing_layout(
                    l,
                    spec,
                    nodes[i].flow(),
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
                && !is_masked_secure
                && let Some(inp) = nodes[i].input.as_deref()
            {
                let is_custom = matches!(l, TextFlow::Custom(_)) && !node_secure;
                lh = lh.max(
                    placeholder_height(
                        text,
                        inp,
                        spec,
                        scale,
                        w,
                        min_content,
                        is_custom,
                        node_secure,
                    ) / scale,
                );
            }
            if cache_min_content {
                min_content_cache.insert((i, is_input && known.height.is_none()), (text.text_epoch(), lw, lh, measured_baseline));
            } else if can_memo_wrapped && let Some(wp) = wrap_px {
                wrapped_size.insert(i, (text.text_epoch(), wp.to_bits(), lw, lh, measured_baseline));
            }
            let restore_input = took_input_prev.then(|| taken_input_prev.or_else(|| fresh_laid.clone())).flatten();
            let store_laid = if text.text_epoch() == epoch_before
                && let Some(laid) = fresh_laid
                && ((can_store_fresh && matches!(laid, TextLayout::Single(_) | TextLayout::Custom(_)))
                    || (can_store_wrapped && scratch::is_matching_wrapped_single(&laid, wrap_px)))
            { Some((laid, epoch_before)) } else { None };
            (Size { width: known.width.unwrap_or(lw), height: known.height.unwrap_or(lh) }, store_laid, restore_input)
            };
            if let Some(laid) = restore_input_laid {
                nodes.restore_input_layout(i, laid, taken_input_id);
            } else if let Some((laid, ep)) = store_laid {
                nodes.store_single_line_layout(i, laid, ep);
            }
            out_size
        });
        if let Some((base_pt, text_h_pt)) = leaf_baseline && let Some(spec) = nodes.as_slice()[i].text_spec() {
            let (top_inset, bottom_inset) = vertical_inset(style, inputs.parent_size.width);
            let b = text_y(spec, top_inset, out.size.height - bottom_inset, text_h_pt) + base_pt;
            if b.is_finite() { out.baselines = rune_layout::types::Baselines::from_first(Some(b)); }
        }
        out
    };
    if subtree {
        taffy.compute_subtree_layout_with_parent_independent_measure(root, room, measure);
    } else {
        taffy.compute_layout_with_parent_independent_measure(root, room, measure);
    }
    scratch.wrapped_size.clear();
}

/// Resolved `(top, bottom)` padding + border inset in points for a leaf node, matching
/// `rune_layout::compute_leaf_layout` (percentage insets resolve against the parent's width).
#[inline]
fn vertical_inset(style: &CompactStyle, parent_width: Option<f32>) -> (f32, f32) {
    let pad = CoreStyle::padding(style);
    let border = CoreStyle::border(style);
    let top = pad.top.resolve_or_zero(parent_width)
        + border.top.resolve_or_zero(parent_width);
    let bottom = pad.bottom.resolve_or_zero(parent_width)
        + border.bottom.resolve_or_zero(parent_width);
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

/// Shapes an uncached (`Keep::Secret`) Parley layout for a secure field's placeholder so
/// intrinsic sizing and paint match `placeholder_options` without populating the shared layout cache.
#[doc(hidden)] pub fn layout_secure_placeholder(
    text: &mut TextSystem,
    inp: &crate::el::InputSpec,
    spec: &TextSpec,
    style: crate::TextStyle,
    scale: f32,
    wrap: Option<f32>,
    wraps: bool,
) -> std::rc::Rc<crate::text::BrokenParagraph> {
    let align = if wraps { line_alignment(spec) } else { crate::text::Alignment::Start };
    let own = !inp.single_line && spec.by_paragraph_for(spec.display_str(Some(inp)), true);
    let dir = match spec.dir() {
        crate::el::TextDir::ByteOrder => crate::el::TextDir::ByteOrder,
        crate::el::TextDir::Fixed(f) if !own => crate::el::TextDir::Fixed(f),
        crate::el::TextDir::Plaintext(Some(f)) if crate::Direction::of(&inp.placeholder).is_none() => {
            crate::el::TextDir::Fixed(f)
        }
        _ => crate::el::TextDir::Auto,
    };
    let mut pl_input = spec.as_text_input_unkeyed(&inp.placeholder, style);
    pl_input.blocks = &[];
    pl_input.pills = &[];
    pl_input.span_boxes = &[];
    pl_input.inline_boxes = &[];
    pl_input.line_widgets = &[];
    pl_input.no_wrap_ranges = &[];
    pl_input.span_styles = &[];
    pl_input.line_layouts = &[];
    pl_input.element_features = &[];
    pl_input.text_indent = 0.0;
    pl_input.hanging_indent = crate::text::HangingIndent::None;
    pl_input.wrap_anywhere = false;
    pl_input.pretty = false;
    pl_input.total_fit = false;
    pl_input.redacted = true;
    pl_input.masked_display = false;
    pl_input.by_line = false;
    pl_input.by_paragraph = false;
    pl_input.dir = dir;
    text.layout_for_spec(&pl_input, scale, wrap, align)
}

/// Laid-out height (device px) of an empty multi-line field's placeholder at `width_pt`, matching
/// `paint_text_field` (respecting `max_lines`, `line_height_mode`, and `Block::Code` vertical
/// spacing). Returns `0.0` for single-line, non-empty, IME-composing, or placeholder-less fields.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn placeholder_height(
    text: &mut TextSystem,
    inp: &crate::el::InputSpec,
    spec: &TextSpec,
    scale: f32,
    width_pt: Option<f32>,
    min_content: bool,
    is_custom: bool,
    is_secure: bool,
) -> f32 {
    if !measures_placeholder(inp) {
        return 0.0;
    }
    let wraps = placeholder_wraps(spec, inp);
    let indent = if wraps { placeholder_indent(spec, scale) } else { 0.0 };
    let style = inp.placeholder_style.unwrap_or(spec.style);
    let secret = is_secure || spec.redacted;
    if is_custom && !secret {
        let pl_input = spec.as_text_input_unkeyed(&inp.placeholder, style);
        let tw = if !wraps {
            crate::text::TextWidth::MaxContent
        } else if min_content {
            crate::text::TextWidth::MinContent
        } else if let Some(w_pt) = width_pt {
            crate::text::TextWidth::AtMost((w_pt * scale - indent).max(0.0) / scale.max(1e-4))
        } else {
            crate::text::TextWidth::MaxContent
        };
        let pw = if wraps { plain_wrap(spec) } else { crate::text::PlainWrap::NoWrap };
        let align = if wraps { line_alignment(spec) } else { crate::text::Alignment::Start };
        if let Some(TextLayout::Custom(c)) =
            text.try_layout_custom(&pl_input, tw, pw, align, spec.exact_lines, scale)
        {
            let h = c.clamped_height(
                spec.max_lines as usize,
                style,
                scale,
                spec.exact_lines,
                spec.cold.line_height_mode,
            );
            return if spec.max_lines == 0 {
                h + 2.0 * placeholder_vgap(spec, scale)
            } else {
                h
            };
        }
    }
    let wrap = if wraps {
        width_pt.map(|w| (w * scale - indent).max(0.0) + FIT_SLACK)
    } else {
        None
    };
    let l = if secret {
        layout_secure_placeholder(text, inp, spec, style, scale, wrap, wraps)
    } else {
        let options = placeholder_options(spec, inp, wraps);
        text.layout_rich_with(&inp.placeholder, &[], style, scale, wrap, options)
    };
    let h = clamped_style_height(&l, style, spec, scale);
    if spec.max_lines == 0 {
        h + 2.0 * placeholder_vgap(spec, scale)
    } else {
        h
    }
}

#[cfg(test)]
mod tests {
    use crate::text::{CertifiedSpans, FontConfig, TextSystem, text_width};
    use crate::{Color, Cx, El, Env, GridTrack, Runtime, SharedSpans, Span, TextStyle, el, text};

    const INTER: &[u8] = include_bytes!("../../../../../rune/assets/Inter-Regular.ttf");
    const INTER_SEMI: &[u8] = include_bytes!("../../../../../rune/assets/Inter-SemiBold.ttf");

    struct Case {
        sample: String,
        spans: CertifiedSpans,
        overlapping: bool,
        wide: bool,
    }

    fn make_ts() -> TextSystem {
        TextSystem::with_config(
            FontConfig::new()
                .families("Inter", "Inter")
                .system_fonts(false)
                .fonts(&[INTER, INTER_SEMI]),
        )
    }

    fn view(s: &Case, _: &mut Cx<Case>) -> El {
        let mut cell = text(s.sample.as_str())
            .key("cell")
            .font(TextStyle::new(10.0, 400.0))
            .wrap()
            .wrap_greedy();
        if s.overlapping {
            cell.text.as_deref_mut().unwrap().spans = SharedSpans::from_certified(s.spans.clone());
        } else {
            cell = cell.spans_certified(s.spans.clone());
        }
        if s.wide {
            el().w(4000.0)
                .grid_columns(&[
                    GridTrack::minmax(GridTrack::min_content(), GridTrack::fr(1.0)),
                    GridTrack::fixed(40.0),
                ])
                .child(cell)
                .child(el().h(20.0))
        } else {
            el().w(600.0)
                .grid_columns(&[GridTrack::min_content(), GridTrack::fr(1.0)])
                .child(cell)
                .child(el().h(20.0))
        }
    }

    fn measure_cell(sample: &str, spans: &CertifiedSpans, overlapping: bool, wide: bool) -> (f32, u32, u32) {
        let mut rt = Runtime::with_text(
            Case {
                sample: sample.to_owned(),
                spans: spans.clone(),
                overlapping,
                wide,
            },
            view,
            if wide { (4000.0, 200.0) } else { (600.0, 200.0) },
            Env::new(true, 1.0),
            make_ts(),
        );
        rt.frame(0.0);
        let width = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cell"))
            .expect("cell element")
            .rect[2];
        (width, rt.core().text.shaped, rt.core().text.rebroken)
    }

    #[test]
    fn paint_only_spans_use_width_only_min_content_and_match_width_zero_break() {
        let sample = format!("{}end", "alpha beta figure gamma delta epsilon zeta ".repeat(7));
        assert!(sample.len() >= 256);
        let style = TextStyle::new(10.0, 400.0);

        // Disjoint color-only spans, including a boundary splitting the `fi` ligature in `figure`.
        let disjoint_raw = vec![
            Span::new(0, 5).color(Color::WHITE),
            Span::new(11, 12).color(Color::BLACK),
            Span::new(12, 17).color(Color::WHITE),
        ];
        let disjoint = CertifiedSpans::from_spans(disjoint_raw.clone());
        assert!(disjoint.is_paint_only_and_disjoint());

        // Overlapping color-only spans (paint-only, not sorted-disjoint).
        let overlap_raw = vec![
            Span::new(0, 12).color(Color::WHITE),
            Span::new(6, 18).color(Color::BLACK),
        ];
        let overlap = CertifiedSpans::from_spans(overlap_raw.clone());
        assert!(overlap.is_paint_only() && !overlap.is_sorted_disjoint());

        let mut ref_ts = make_ts();
        let ref_plain = ref_ts.layout_rich(&sample, &[], style, 1.0, Some(0.0));
        let expected_w = text_width(ref_plain.width());
        let mut ref_span_ts = make_ts();
        let ref_disjoint = ref_span_ts.layout_rich(&sample, &disjoint_raw, style, 1.0, Some(0.0));
        assert_eq!(text_width(ref_disjoint.width()), expected_w);

        let (disjoint_min_w, _, _) = measure_cell(&sample, &disjoint, false, false);
        assert_eq!(disjoint_min_w, expected_w);
        let (overlap_min_w, _, _) = measure_cell(&sample, &overlap, true, false);
        assert_eq!(overlap_min_w, expected_w);

        // On a wide minmax(min-content, 1fr) track where the full line fits, width-only min-content
        // shapes once unconstrained and avoids materializing a width-0 rebreak.
        let (_, d_shaped, d_rebroken) = measure_cell(&sample, &disjoint, false, true);
        assert_eq!((d_shaped, d_rebroken), (1, 0), "disjoint paint-only spans must skip width-0 break");
        let (_, o_shaped, o_rebroken) = measure_cell(&sample, &overlap, true, true);
        assert_eq!((o_shaped, o_rebroken), (1, 0), "overlapping paint-only spans must skip width-0 break");

        // Layout-affecting spans must remain excluded from width-only min-content.
        let bold_raw = vec![Span::new(0, 5).bold()];
        let bold = CertifiedSpans::from_spans(bold_raw.clone());
        assert!(!bold.is_paint_only());
        let mut ref_bold_ts = make_ts();
        let expected_bold_w = text_width(ref_bold_ts.layout_rich(&sample, &bold_raw, style, 1.0, Some(0.0)).width());
        let (bold_min_w, _, _) = measure_cell(&sample, &bold, false, false);
        assert_eq!(bold_min_w, expected_bold_w);
        let (_, _, b_rebroken) = measure_cell(&sample, &bold, false, true);
        assert!(b_rebroken >= 1, "bold span must fall back to full width-0 break");
    }

    #[test]
    fn carried_wrapped_perform_layout_skips_lay_out_text_and_rejects_mismatches() {
        use crate::runtime::commit::relayout::take_lay_out_text_calls;
        use crate::runtime::commit::text_layout::{MeasureScratch, can_keep_carried_single_line_layout};
        use crate::{Align, Direction, col, memo};

        const PARA: &str = "Wrapped paragraph carried straight from PerformLayout into the committed node.";

        // 1. Plain Start-aligned wrapped text skips `lay_out_text` and keeps 1 cached layout across probes.
        fn start_view(_: &(), _: &mut Cx<()>) -> El {
            el().w(240.0)
                .grid_columns(&[GridTrack::minmax(GridTrack::min_content(), GridTrack::fr(1.0)), GridTrack::fixed(40.0)])
                .child(text(PARA).key("wrap").font(TextStyle::new(14.0, 400.0)).wrap())
                .child(el().h(20.0))
        }
        let _ = take_lay_out_text_calls();
        let mut rt = Runtime::with_text((), start_view, (300.0, 200.0), Env::new(true, 1.0), make_ts());
        rt.frame(0.0);
        assert_eq!(take_lay_out_text_calls(), 0, "matching wrapped PerformLayout Single must skip lay_out_text");
        assert_eq!(rt.core().text.cached_layout_count(), 1);

        let node = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("wrap")).unwrap();
        let spec = node.text_spec().unwrap();
        assert!(can_keep_carried_single_line_layout(node, spec, 200.0, 1.0, false));
        assert!(!can_keep_carried_single_line_layout(node, spec, 240.0, 1.0, false), "stretched width must reject");
        assert!(!can_keep_carried_single_line_layout(node, spec, 0.0, 1.0, false), "zero width must reject");
        assert!(!can_keep_carried_single_line_layout(node, spec, 200.0, 1.0, true), "stale epoch must reject");
        let mut just_spec = spec.clone();
        just_spec.justify = true;
        assert!(!can_keep_carried_single_line_layout(node, &just_spec, 200.0, 1.0, false), "justify must reject");
        let mut center_spec = spec.clone();
        center_spec.align = Align::Center;
        assert!(!can_keep_carried_single_line_layout(node, &center_spec, 200.0, 1.0, false), "non-Start must reject");

        // 2. Justified and centered wrapped text still run `lay_out_text`.
        fn aligned_view(_: &(), _: &mut Cx<()>) -> El {
            col()
                .w(200.0)
                .child(text(PARA).key("j").font(TextStyle::new(14.0, 400.0)).w_full().wrap().justify())
                .child(text(PARA).key("c").font(TextStyle::new(14.0, 400.0)).w_full().wrap().align(Align::Center))
        }
        let _ = take_lay_out_text_calls();
        let mut rt_a = Runtime::with_text((), aligned_view, (240.0, 300.0), Env::new(true, 1.0), make_ts());
        rt_a.frame(0.0);
        assert_eq!(take_lay_out_text_calls(), 2, "justified and centered wrapped leaves must run lay_out_text");

        // 3. Explicit-dir memo keeps `Fixed(Ltr)` under both LTR and RTL outer parents.
        fn dir_view(outer: &Direction, _: &mut Cx<Direction>) -> El {
            col()
                .dir(*outer)
                .child(memo("ltr_m", 1u32, || col().dir(Direction::Ltr).child(text("hi").key("in_ltr"))))
                .child(memo("auto_m", 1u32, || col().child(text("hi").key("in_auto"))))
        }
        for (outer, expect_auto) in [
            (Direction::Ltr, crate::el::TextDir::Fixed(crate::el::Flow::Ltr)),
            (Direction::Rtl, crate::el::TextDir::Fixed(crate::el::Flow::Rtl)),
        ] {
            let mut rtd = Runtime::with_text(outer, dir_view, (200.0, 100.0), Env::new(true, 1.0), make_ts());
            rtd.frame(0.0);
            let nodes = &rtd.core().tree.nodes;
            assert_eq!(
                nodes.iter().find(|n| n.key.as_deref() == Some("in_ltr")).unwrap().text_spec().unwrap().dir(),
                crate::el::TextDir::Fixed(crate::el::Flow::Ltr),
            );
            assert_eq!(
                nodes.iter().find(|n| n.key.as_deref() == Some("in_auto")).unwrap().text_spec().unwrap().dir(),
                expect_auto,
            );
        }

        // 4. `MeasureScratch::wrapped_size` starts at 0 bytes and clears/shrinks cleanly.
        let mut scratch = MeasureScratch::default();
        assert_eq!(scratch.retained_bytes(), 0);
        scratch.wrapped_size.insert(0, (1, 100.0f32.to_bits(), 80.0, 20.0, Some((14.0, 20.0))));
        assert!(scratch.retained_bytes() > 0);
        scratch.clear();
        assert!(scratch.wrapped_size.is_empty());
        scratch.rest();
        assert!(scratch.wrapped_size.is_empty());
    }

    #[test]
    fn wrapped_interval_and_single_line_reuse_skips_lay_out_text_and_rejects_invalid() {
        use std::rc::Rc;

        use super::super::{FIT_SLACK, can_keep_reused_text_layout, can_keep_reused_text_layout_with_text, scratch};
        use crate::runtime::commit::relayout::take_lay_out_text_calls;
        use crate::runtime::motion::tracks::ReflowState;
        use crate::text::{BrokenParagraph, TextLayout, pretty_wrap, set_pretty_wrap};
        use crate::{Align, col};

        struct PrettyGuard(bool);
        impl Drop for PrettyGuard {
            fn drop(&mut self) {
                set_pretty_wrap(self.0);
            }
        }

        const PARA: &str = "Wrapped paragraph prose spanning multiple lines inside a column so greedy breaking keeps a non-empty width validity interval across small viewport resizes.";
        const SHORT: &str = "Short label";

        let style = TextStyle::new(14.0, 400.0);
        let mut probe_ts = make_ts();
        let mut cmp_ts = make_ts();
        let (w_base, w_in, w_out) = (220..=380)
            .step_by(4)
            .find_map(|wb| {
                let wb = wb as f32;
                let bp = probe_ts.layout_rich(PARA, &[], style, 1.0, Some(wb + FIT_SLACK));
                let wi = wb - 1.0;
                if bp.len() < 2 || !probe_ts.fits_cached_width(&bp, wi + FIT_SLACK) {
                    return None;
                }
                let wo = (120..wb as i32)
                    .rev()
                    .step_by(12)
                    .map(|w| w as f32)
                    .find(|&w| {
                        !probe_ts.fits_cached_width(&bp, w + FIT_SLACK)
                            && cmp_ts.layout_rich(PARA, &[], style, 1.0, Some(w + FIT_SLACK)).len() != bp.len()
                    })?;
                Some((wb, wi, wo))
            })
            .expect("expected a wrapped base width with both in-interval and out-of-interval widths");

        fn plain_view(_: &(), _: &mut Cx<()>) -> El {
            let style = TextStyle::new(14.0, 400.0);
            col()
                .w_full()
                .child(text(PARA).key("multi").font(style).w_full().wrap().wrap_greedy())
                .child(text(SHORT).key("short").font(style).w_full().wrap().wrap_greedy())
        }
        fn single_of(rt: &Runtime<()>, key: &str) -> Rc<BrokenParagraph> {
            Rc::clone(
                rt.core()
                    .tree
                    .nodes
                    .iter()
                    .find(|n| n.key.as_deref() == Some(key))
                    .expect("node")
                    .text_layout()
                    .and_then(TextLayout::single)
                    .expect("single layout"),
            )
        }
        fn epoch_of(rt: &Runtime<()>, key: &str) -> u32 {
            rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).expect("node").epoch
        }
        fn rect_of(rt: &Runtime<()>, key: &str) -> [f32; 4] {
            rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("element").rect
        }

        let mut rt = Runtime::with_text((), plain_view, (w_base, 600.0), Env::new(true, 1.0), make_ts());
        rt.frame(0.0);
        let multi0 = single_of(&rt, "multi");
        let short0 = single_of(&rt, "short");
        let (multi_ep0, short_ep0) = (epoch_of(&rt, "multi"), epoch_of(&rt, "short"));
        assert!(multi0.len() >= 2 && short0.len() == 1);
        assert!(rt.core().text.fits_cached_width(&multi0, w_in + FIT_SLACK));

        // 1. In-interval and single-line resizes stay on Relayout, keep exact Rc & epoch, skip lay_out_text.
        let rebuilds0 = rt.core().stats.rebuilds;
        let (shaped0, rebroken0) = (rt.core().text.shaped, rt.core().text.rebroken);
        for (step, &w) in [w_in, w_base, w_in].iter().enumerate() {
            let _ = take_lay_out_text_calls();
            rt.set_viewport((w, 600.0), 1.0);
            rt.frame((step + 1) as f64 / 60.0);
            assert_eq!(rt.core().stats.rebuilds, rebuilds0, "w={w}: must stay on Relayout");
            assert_eq!(take_lay_out_text_calls(), 0, "w={w}: in-interval and single-line must skip lay_out_text");
            assert_eq!((rt.core().text.shaped, rt.core().text.rebroken), (shaped0, rebroken0));
            assert!(Rc::ptr_eq(&single_of(&rt, "multi"), &multi0));
            assert!(Rc::ptr_eq(&single_of(&rt, "short"), &short0));
            assert_eq!((epoch_of(&rt, "multi"), epoch_of(&rt, "short")), (multi_ep0, short_ep0));
        }

        // Exact geometry and first-baseline parity at `w_in` against a fresh runtime.
        let mut fresh = Runtime::with_text((), plain_view, (w_in, 600.0), Env::new(true, 1.0), make_ts());
        fresh.frame(0.0);
        let fresh_multi = single_of(&fresh, "multi");
        assert_eq!(rect_of(&rt, "multi"), rect_of(&fresh, "multi"));
        assert_eq!(multi0.len(), fresh_multi.len());
        assert_eq!(multi0.width().to_bits(), fresh_multi.width().to_bits());
        assert_eq!(multi0.height().to_bits(), fresh_multi.height().to_bits());
        let first_bl = |r: &Runtime<()>| {
            r.core()
                .tree
                .nodes
                .iter()
                .find(|n| n.key.as_deref() == Some("multi"))
                .unwrap()
                .text_layout()
                .unwrap()
                .view()
                .first_baseline()
        };
        assert_eq!(first_bl(&rt), first_bl(&fresh));

        // 2. Direct predicate & reuse-gate checks (alignment, max_lines, ellipsis, indent, pretty).
        {
            let core = rt.core();
            let geom = core.geom();
            let ts = &core.text;
            let m_node = core.tree.nodes.iter().find(|n| n.key.as_deref() == Some("multi")).unwrap();
            let m_spec = m_node.text_spec().unwrap();
            let s_node = core.tree.nodes.iter().find(|n| n.key.as_deref() == Some("short")).unwrap();
            let s_spec = s_node.text_spec().unwrap();
            let wp = w_in + FIT_SLACK;
            assert!(scratch::can_keep_wrapped_single_for_width(&multi0, m_spec, wp, ts));
            assert!(!scratch::can_keep_wrapped_single_for_width(&multi0, m_spec, w_out + FIT_SLACK, ts));
            assert!(scratch::can_keep_wrapped_single_for_width(&short0, s_spec, short0.full_width() + 1.0, ts));
            assert!(!scratch::can_keep_wrapped_single_for_width(&short0, s_spec, short0.full_width(), ts), "1/64 px margin");

            for (label, mutate) in [
                ("center", (|s: &mut crate::el::TextSpec| s.align = Align::Center) as fn(&mut crate::el::TextSpec)),
                ("end", |s| s.align = Align::End),
                ("justify", |s| s.justify = true),
                ("max_lines", |s| s.max_lines = 2),
                ("truncate", |s| s.truncate = true),
                ("truncate_fade", |s| s.truncate_fade = true),
                ("text_indent", |s| s.cold.text_indent = 8.0),
                ("no_wrap_ranges", |s| s.cold.no_wrap_ranges.push((0, 4))),
            ] {
                let mut bad = m_spec.clone();
                mutate(&mut bad);
                assert!(!scratch::can_keep_wrapped_single_for_width(&multi0, &bad, wp, ts), "{label} must reject");
            }
            let mut nl_spec = s_spec.clone();
            nl_spec.content = "Short\nlabel".into();
            assert!(!scratch::can_keep_wrapped_single_for_width(&short0, &nl_spec, wp, ts), "newline must reject");

            {
                let _guard = PrettyGuard(pretty_wrap());
                set_pretty_wrap(true);
                let mut pretty_spec = m_spec.clone();
                pretty_spec.flags.set(crate::el::TextFlags::GREEDY, false);
                assert!(pretty_spec.pretty());
                assert!(!scratch::can_keep_wrapped_single_for_width(&multi0, &pretty_spec, wp, ts), "pretty must reject");
                assert!(scratch::can_keep_wrapped_single_for_width(&multi0, m_spec, wp, ts), "greedy stays eligible");
            }

            assert!(!can_keep_reused_text_layout(m_node, m_spec, m_node, geom, geom, w_base, 1.0, false, None));
            assert!(can_keep_reused_text_layout_with_text(m_node, m_spec, m_node, geom, geom, w_base, 1.0, false, None, ts));
            assert!(!can_keep_reused_text_layout_with_text(m_node, m_spec, m_node, geom, geom, w_base, 1.0, true, None, ts));
            assert!(!can_keep_reused_text_layout_with_text(m_node, m_spec, m_node, geom, geom, w_base, 2.0, false, None, ts));
            assert!(!can_keep_reused_text_layout_with_text(m_node, m_spec, m_node, geom, geom, w_out, 1.0, false, None, ts));
            assert!(!can_keep_reused_text_layout_with_text(
                m_node,
                m_spec,
                m_node,
                geom,
                geom,
                w_base,
                1.0,
                false,
                Some(ReflowState { width: w_in, live: false }),
                ts,
            ));
        }

        // 3. Out-of-interval resize re-breaks `multi` while keeping `short`.
        let _ = take_lay_out_text_calls();
        rt.set_viewport((w_out, 600.0), 1.0);
        rt.frame(4.0 / 60.0);
        assert_eq!(take_lay_out_text_calls(), 1, "only out-of-interval multi-line leaf should run lay_out_text");
        let multi_out = single_of(&rt, "multi");
        assert!(!Rc::ptr_eq(&multi_out, &multi0) && multi_out.len() != multi0.len());
        assert!(Rc::ptr_eq(&single_of(&rt, "short"), &short0));

        // 4. `rest()` drains `LayoutHints` and `invalidate_measurements()` clears cache + bumps epoch.
        rt.set_viewport((w_base, 600.0), 1.0);
        rt.frame(5.0 / 60.0);
        let multi_b = single_of(&rt, "multi");
        assert!(rt.core().text.fits_cached_width(&multi_b, w_in + FIT_SLACK));
        let _ = rt.core_mut().text.rest();
        assert!(!rt.core().text.fits_cached_width(&multi_b, w_in + FIT_SLACK), "rest() must drain LayoutHints");
        let _ = take_lay_out_text_calls();
        rt.set_viewport((w_in, 600.0), 1.0);
        rt.frame(6.0 / 60.0);
        assert_eq!(take_lay_out_text_calls(), 1, "drained hints must force multi-line lay_out_text");
        let multi_c = single_of(&rt, "multi");
        assert!(!Rc::ptr_eq(&multi_c, &multi_b));

        let shaped_before_inv = rt.core().text.shaped;
        rt.core_mut().text.invalidate_measurements();
        assert!(!rt.core().text.fits_cached_width(&multi_c, w_base + FIT_SLACK));
        let _ = take_lay_out_text_calls();
        rt.set_viewport((w_base, 600.0), 1.0);
        rt.frame(7.0 / 60.0);
        assert_eq!(rt.core().stats.rebuilds, rebuilds0, "epoch-bumped resize stays on Relayout");
        assert_eq!(take_lay_out_text_calls(), 2, "font-epoch bump / cache clear must re-lay out both leaves");
        assert!(rt.core().text.shaped > shaped_before_inv);
        assert!(!Rc::ptr_eq(&single_of(&rt, "multi"), &multi_c));
        assert!(!Rc::ptr_eq(&single_of(&rt, "short"), &short0));

        // 5. Centered and `max_lines`-clamped wrapped leaves still run `lay_out_text` on in-interval resize.
        fn rejected_view(_: &(), _: &mut Cx<()>) -> El {
            let style = TextStyle::new(14.0, 400.0);
            col()
                .w_full()
                .child(text(PARA).key("center").font(style).w_full().wrap().wrap_greedy().align(Align::Center))
                .child(text(PARA).key("clamped").font(style).w_full().wrap().wrap_greedy().max_lines(2))
        }
        let mut rt_rej = Runtime::with_text((), rejected_view, (w_base, 600.0), Env::new(true, 1.0), make_ts());
        rt_rej.frame(0.0);
        let _ = take_lay_out_text_calls();
        rt_rej.set_viewport((w_in, 600.0), 1.0);
        rt_rej.frame(1.0 / 60.0);
        assert_eq!(take_lay_out_text_calls(), 2, "centered and clamped wrapped leaves must not skip lay_out_text");
    }
}
