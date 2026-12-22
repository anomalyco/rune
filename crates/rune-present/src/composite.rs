//! Pure composition of sampled [`PresentedFrame`] layers (`LayerSample` translation, rectangular
//! clip, and isolated group opacity) with the non-retained base [`Instance`] stream.

use rune_core::fx::FxHashMap;
use rune_paint::{Blend, ClipCurve, Instance, Kind, LayerSpec};

use super::content::RetainedLayerContent;
use super::frame::{LayerSample, PresentedFrame};
use super::geom::PresentRect;
use super::types::{CompositingMode, RetainedLayerId, sanitize_scale};

mod clip;
mod shifts;

pub use clip::{clip_faded_instance_to_outer_rect, intersect_instance_clip, normalize_outer_clip};
pub use shifts::{CompositeShift, CompositeShifts};

/// Computes the exact device-pixel translation `(dx_px, dy_px)` for `sample` relative to its
/// captured `content`, snapping strictly to whole device pixels once motion has settled.
#[inline]
pub fn sample_translation_px(
    sample: &LayerSample,
    content: &RetainedLayerContent,
    dpi_scale: f32,
) -> (f32, f32) {
    let s = sanitize_scale(dpi_scale);
    let scroll_dx = sample.snapped_scroll_offset.x - content.base_scroll_offset.x;
    let scroll_dy = sample.snapped_scroll_offset.y - content.base_scroll_offset.y;
    let dx_pt = sample.snapped_translation.x - scroll_dx;
    let dy_pt = sample.snapped_translation.y - scroll_dy;
    if !sample.has_active_motion {
        ((dx_pt * s + 0.5).floor(), (dy_pt * s + 0.5).floor())
    } else {
        (dx_pt * s, dy_pt * s)
    }
}

/// Computes the effective axis-aligned outer clip rectangle in device pixels for `sample`.
///
/// Scrollable layers clip strictly to `sample.screen_bounds ∩ sample.clip_rect ∩ viewport` so
/// scrolled overscan rows cannot bleed past the scroll viewport. Non-scrolling layers clip to
/// `sample.clip_rect ∩ viewport` so crisp drop shadows extending slightly outside `screen_bounds`
/// remain intact while honoring ancestor clips.
#[inline]
pub fn sample_outer_clip_px(
    sample: &LayerSample,
    viewport: PresentRect,
    dpi_scale: f32,
) -> Option<[f32; 4]> {
    let s = sanitize_scale(dpi_scale);
    let base = if sample.populated_scroll.is_some() {
        sample.visible_bounds?
    } else {
        let _ = sample.visible_bounds?;
        sample.clip_rect
    };
    let clipped = base.intersect(viewport)?;
    if !sample.has_active_motion {
        Some([
            (clipped.x * s).round(),
            (clipped.y * s).round(),
            (clipped.right() * s).round(),
            (clipped.bottom() * s).round(),
        ])
    } else {
        Some([
            clipped.x * s,
            clipped.y * s,
            clipped.right() * s,
            clipped.bottom() * s,
        ])
    }
}

#[inline]
fn sample_bounds_px(sample: &LayerSample, s: f32) -> [f32; 4] {
    if !sample.has_active_motion {
        [
            (sample.screen_bounds.x * s).round(),
            (sample.screen_bounds.y * s).round(),
            (sample.screen_bounds.w * s).round(),
            (sample.screen_bounds.h * s).round(),
        ]
    } else {
        [
            sample.screen_bounds.x * s,
            sample.screen_bounds.y * s,
            sample.screen_bounds.w * s,
            sample.screen_bounds.h * s,
        ]
    }
}

/// Appends `src` translated by `(dx_px, dy_px)` and clipped to `outer_clip_px` at top-level
/// (`inner_depth == 0`).
///
/// When `scoped_outer_clip_bounds` is `Some(bounds_px)` (`CompositingMode::Direct`), wraps ONLY
/// contiguous runs of top-level items (individual straddling primitives or balanced inner
/// `Kind::Layer`..`Kind::LayerEnd` scopes) whose rounded clip or active soft fade straddles
/// `outer_clip_px` in a scoped `Kind::Layer`..`Kind::LayerEnd` clipped to `outer_clip_px`.
/// Non-straddling items stay unwrapped outside any `Kind::Layer` so `ScrollBlit` and partial damage
/// do not abort whole frames on unrelated viewport content. When `scoped_outer_clip_bounds` is
/// `None` (`CompositingMode::IsolatedGroup`), the caller already supplies the enclosing
/// `outer_clip_px` layer and emits no extra wrapper.
#[allow(clippy::too_many_arguments)]
fn push_transformed_instances(
    src: &[Instance],
    src_marks: Option<&[u32]>,
    dx_px: f32,
    dy_px: f32,
    outer_clip_px: [f32; 4],
    scoped_outer_clip_bounds: Option<[f32; 4]>,
    out: &mut Vec<Instance>,
    mut out_marks: Option<&mut Vec<u32>>,
) {
    out.reserve(src.len());
    if let Some(m) = out_marks.as_deref_mut() {
        m.reserve(src.len());
    }
    let translate = dx_px != 0.0 || dy_px != 0.0;
    let mut inner_depth = 0u32;
    let mut clip_run_open = false;
    let mut clip_run_mark = 0u32;
    for (idx, &raw) in src.iter().enumerate() {
        let mut inst = raw;
        let kind = inst.kind();
        let mark = src_marks.and_then(|s| s.get(idx).copied()).unwrap_or(0);
        if translate && !matches!(kind, Some(Kind::LayerEnd)) {
            inst.translate(dx_px, dy_px);
        }
        if inner_depth == 0 {
            let straddles = clip_faded_instance_to_outer_rect(&mut inst, outer_clip_px).is_some();
            if let Some(bounds_px) = scoped_outer_clip_bounds {
                if straddles {
                    if !clip_run_open {
                        out.push(Instance::begin_layer(
                            bounds_px,
                            outer_clip_px,
                            LayerSpec::default(),
                        ));
                        if let Some(m) = out_marks.as_deref_mut() {
                            m.push(mark);
                        }
                        clip_run_open = true;
                        clip_run_mark = mark;
                    }
                } else if clip_run_open {
                    out.push(Instance::end_layer());
                    if let Some(m) = out_marks.as_deref_mut() {
                        m.push(clip_run_mark);
                    }
                    clip_run_open = false;
                }
            }
        }
        match kind {
            Some(Kind::Layer) => inner_depth = inner_depth.saturating_add(1),
            Some(Kind::LayerEnd) => inner_depth = inner_depth.saturating_sub(1),
            _ => {}
        }
        out.push(inst);
        if let Some(m) = out_marks.as_deref_mut() {
            m.push(mark);
        }
    }
    if clip_run_open {
        out.push(Instance::end_layer());
        if let Some(m) = out_marks {
            m.push(clip_run_mark);
        }
    }
}

/// Emits one visible retained layer's translated, clipped GPU instances into `out`.
///
/// Sub-unit group opacity (`CompositingMode::IsolatedGroup`) ALWAYS wraps the unmodified full-alpha
/// children in `Instance::begin_layer` .. `Instance::end_layer` so overlapping children rasterize
/// into an isolated offscreen target and composite once at `group_opacity` instead of naively
/// multiplying child alphas. When `CompositingMode::Direct` has top-level rounded clips or active
/// soft fades straddling `outer_clip_px`, wraps only contiguous straddling runs in scoped
/// `Kind::Layer`..`Kind::LayerEnd` pairs clipped to `outer_clip_px` (`IsolatedGroup` already
/// supplies that outer `outer_clip_px` layer and emits no extra wrapper).
pub fn append_sampled_layer_instances(
    sample: &LayerSample,
    content: &RetainedLayerContent,
    viewport: PresentRect,
    dpi_scale: f32,
    out: &mut Vec<Instance>,
    mut out_marks: Option<&mut Vec<u32>>,
) -> usize {
    if !sample.is_visible() || content.instances.is_empty() {
        return 0;
    }
    let Some(outer_clip_px) = sample_outer_clip_px(sample, viewport, dpi_scale) else {
        return 0;
    };
    let s = sanitize_scale(dpi_scale);
    let (dx_px, dy_px) = sample_translation_px(sample, content, s);
    let start = out.len();
    let src_marks = content.marks.as_deref().map(Vec::as_slice);
    let root_mark = src_marks.and_then(|m| m.first().copied()).unwrap_or(0);
    let bounds_px = sample_bounds_px(sample, s);
    let emit_body = |scoped_bounds: Option<[f32; 4]>,
                     out: &mut Vec<Instance>,
                     out_marks: Option<&mut Vec<u32>>| {
        push_transformed_instances(
            &content.instances,
            src_marks,
            dx_px,
            dy_px,
            outer_clip_px,
            scoped_bounds,
            out,
            out_marks,
        );
    };

    match sample.compositing {
        CompositingMode::Direct => {
            emit_body(Some(bounds_px), out, out_marks.as_deref_mut());
        }
        CompositingMode::IsolatedGroup { group_opacity } => {
            if group_opacity <= 0.0 {
                return 0;
            }
            let begin = Instance::begin_layer(
                bounds_px,
                outer_clip_px,
                LayerSpec {
                    opacity: group_opacity,
                    blend: Blend::SourceOver,
                    blur: 0.0,
                    clip_radius: 0.0,
                    clip_curve: ClipCurve::Circular,
                },
            );
            out.reserve(content.instances.len() + 2);
            out.push(begin);
            if let Some(marks) = out_marks.as_deref_mut() {
                marks.reserve(content.instances.len() + 2);
                marks.push(root_mark);
            }
            // Preserve full authored child opacity (`sample.child_opacity_scale() == 1.0`).
            // The enclosing `IsolatedGroup` layer already enforces `outer_clip_px`.
            emit_body(None, out, out_marks.as_deref_mut());
            out.push(Instance::end_layer());
            if let Some(marks) = out_marks {
                marks.push(root_mark);
            }
        }
    }

    out.len() - start
}

/// Resolves `sample_id`'s index in `contents` in `O(1)` when aligned with `frame.layers` (the
/// steady-state fast path), using a tiny scan for `<= 8` layers or lazily populating
/// `index_scratch` once on the first mismatch for larger layer counts.
#[inline]
fn resolve_content_index(
    contents: &[RetainedLayerContent],
    sample_idx: usize,
    sample_id: RetainedLayerId,
    index_scratch: &mut FxHashMap<RetainedLayerId, usize>,
    index_built: &mut bool,
) -> Option<usize> {
    if contents
        .get(sample_idx)
        .is_some_and(|c| c.layer_id == sample_id)
    {
        return Some(sample_idx);
    }
    if contents.len() <= 8 {
        return contents.iter().position(|c| c.layer_id == sample_id);
    }
    if !*index_built {
        index_scratch.clear();
        index_scratch.reserve(contents.len());
        for (i, c) in contents.iter().enumerate() {
            index_scratch.insert(c.layer_id, i);
        }
        *index_built = true;
    }
    index_scratch.get(&sample_id).copied()
}

/// Rebuilds `out_overlay_hits` by splicing each visible retained layer's `.hit()` rectangles at
/// their live presented screen positions into `base_overlay_hits` at `content.overlay_slot`, so
/// `Runtime::hit_regions()` (and `OverlayInput::Regions`) stays accurate with zero click-through.
pub fn splice_presented_overlay_hits(
    base_overlay_hits: &[[f32; 4]],
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_overlay_hits: &mut Vec<[f32; 4]>,
) {
    let mut plan = Vec::new();
    let mut index = FxHashMap::default();
    splice_presented_overlay_hits_with_scratch(
        base_overlay_hits,
        frame,
        contents,
        out_overlay_hits,
        &mut plan,
        &mut index,
    );
}

/// [`splice_presented_overlay_hits`] reusing caller-owned `plan` and `content_index` scratch.
pub(crate) fn splice_presented_overlay_hits_with_scratch(
    base_overlay_hits: &[[f32; 4]],
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_overlay_hits: &mut Vec<[f32; 4]>,
    plan: &mut Vec<(usize, usize, usize)>,
    content_index: &mut FxHashMap<RetainedLayerId, usize>,
) {
    out_overlay_hits.clear();
    if contents.is_empty() || frame.layers.is_empty() {
        out_overlay_hits.extend_from_slice(base_overlay_hits);
        return;
    }
    let base_len = base_overlay_hits.len();
    plan.clear();
    let mut index_built = false;
    let mut extra_hits = 0usize;
    let (mut prev_slot, mut needs_sort) = (0usize, false);
    for (sample_idx, sample) in frame.layers.iter().enumerate() {
        if !sample.is_visible() {
            continue;
        }
        if let Some(content_idx) =
            resolve_content_index(contents, sample_idx, sample.id, content_index, &mut index_built)
        {
            let content = &contents[content_idx];
            if !content.overlay_local_rects.is_empty() {
                let slot = content.overlay_slot.min(base_len);
                // `sample_idx` increases strictly, so `slot >= prev_slot` is already sorted.
                needs_sort |= !plan.is_empty() && slot < prev_slot;
                prev_slot = slot;
                plan.push((slot, sample_idx, content_idx));
                extra_hits = extra_hits.saturating_add(content.overlay_local_rects.len());
            }
        }
    }
    if plan.is_empty() {
        out_overlay_hits.extend_from_slice(base_overlay_hits);
        return;
    }
    if needs_sort {
        rune_core::sort::small_sort_unstable_by(plan, |a, b| (a.0, a.1) < (b.0, b.1));
    }
    out_overlay_hits.reserve(base_len.saturating_add(extra_hits));

    let mut cursor = 0usize;
    for &(slot, sample_idx, content_idx) in plan.iter() {
        if slot > cursor {
            out_overlay_hits.extend_from_slice(&base_overlay_hits[cursor..slot]);
            cursor = slot;
        }
        let sample = &frame.layers[sample_idx];
        let content = &contents[content_idx];
        let Some(clip) = sample
            .visible_bounds
            .and_then(|v| v.intersect(frame.viewport))
        else {
            continue;
        };
        let origin_x = sample.screen_bounds.x - sample.snapped_scroll_offset.x;
        let origin_y = sample.screen_bounds.y - sample.snapped_scroll_offset.y;
        for local in &content.overlay_local_rects {
            let world = PresentRect::new(origin_x + local.x, origin_y + local.y, local.w, local.h);
            if let Some(clipped) = world.intersect(clip) {
                out_overlay_hits.push(clipped.edges());
            }
        }
    }
    if cursor < base_len {
        out_overlay_hits.extend_from_slice(&base_overlay_hits[cursor..base_len]);
    }
}

/// Splices all live retained layers sampled in `frame` into `base_instances` at their exact
/// painter `z_slot` positions (ordering ties at the same `z_slot` by `frame.layers` back-to-front
/// painter order so `StructuralOp::Reorder` is honored).
pub fn composite_presented_instances(
    base_instances: &[Instance],
    base_marks: Option<&[u32]>,
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_instances: &mut Vec<Instance>,
    out_marks: Option<&mut Vec<u32>>,
    shifts: &mut CompositeShifts,
) {
    let mut plan = Vec::new();
    let mut index = FxHashMap::default();
    composite_presented_instances_with_captures(
        base_instances,
        base_marks,
        frame,
        contents,
        out_instances,
        out_marks,
        shifts,
        None,
        &mut plan,
        &mut index,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn composite_presented_instances_with_captures(
    base_instances: &[Instance],
    base_marks: Option<&[u32]>,
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_instances: &mut Vec<Instance>,
    mut out_marks: Option<&mut Vec<u32>>,
    shifts: &mut CompositeShifts,
    mut spliced_captures: Option<&mut Vec<(usize, usize, usize, usize)>>,
    plan: &mut Vec<(usize, usize, usize)>,
    content_index: &mut FxHashMap<RetainedLayerId, usize>,
) {
    out_instances.clear();
    if let Some(marks) = out_marks.as_deref_mut() {
        marks.clear();
    }
    shifts.clear();
    if let Some(caps) = spliced_captures.as_deref_mut() {
        caps.clear();
    }

    if contents.is_empty() || frame.layers.is_empty() {
        out_instances.extend_from_slice(base_instances);
        if let (Some(src), Some(dst)) = (base_marks, out_marks) {
            dst.extend_from_slice(src);
        }
        return;
    }

    // Collect `(clamped_z_slot, frame_order, content_index)` sorted by `z_slot` then
    // `frame.layers` back-to-front painter order, reusing caller scratch.
    let base_len = base_instances.len();
    plan.clear();
    let mut index_built = false;
    let mut extra_cap = 0usize;
    let (mut prev_slot, mut needs_sort) = (0usize, false);
    for (sample_idx, sample) in frame.layers.iter().enumerate() {
        if !sample.is_visible() {
            continue;
        }
        if let Some(content_idx) =
            resolve_content_index(contents, sample_idx, sample.id, content_index, &mut index_built)
        {
            let content = &contents[content_idx];
            if !content.instances.is_empty() {
                let slot = content.z_slot.min(base_len);
                needs_sort |= !plan.is_empty() && slot < prev_slot;
                prev_slot = slot;
                plan.push((slot, sample_idx, content_idx));
                let wrap = usize::from(sample.requires_isolation_target()) * 2;
                extra_cap = extra_cap.saturating_add(content.instances.len() + wrap);
            }
        }
    }
    if needs_sort {
        rune_core::sort::small_sort_unstable_by(plan, |a, b| (a.0, a.1) < (b.0, b.1));
    }

    let needed = base_len.saturating_add(extra_cap);
    if out_instances.capacity() < needed {
        out_instances.reserve(needed - out_instances.len());
    }
    if let Some(marks) = out_marks.as_deref_mut()
        && marks.capacity() < needed
    {
        marks.reserve(needed - marks.len());
    }

    let mut cursor = 0usize;
    for &(slot, sample_idx, content_idx) in plan.iter() {
        if slot > cursor {
            out_instances.extend_from_slice(&base_instances[cursor..slot]);
            if let (Some(src), Some(dst)) = (base_marks, out_marks.as_deref_mut()) {
                let end = slot.min(src.len());
                let start = cursor.min(end);
                dst.extend_from_slice(&src[start..end]);
                if end - start < slot - cursor {
                    dst.resize(dst.len() + (slot - cursor) - (end - start), 0);
                }
            }
            cursor = slot;
        }
        let sample = &frame.layers[sample_idx];
        let content = &contents[content_idx];
        let inserted = append_sampled_layer_instances(
            sample,
            content,
            frame.viewport,
            frame.dpi_scale,
            out_instances,
            out_marks.as_deref_mut(),
        );
        if inserted > 0 {
            if let Some(caps) = spliced_captures.as_deref_mut() {
                caps.push((slot, content_idx, content.surface_slot, inserted));
            }
            shifts.push_merged(slot, content.surface_slot, inserted);
        }
    }
    if cursor < base_len {
        out_instances.extend_from_slice(&base_instances[cursor..base_len]);
        if let (Some(src), Some(dst)) = (base_marks, out_marks) {
            let end = base_len.min(src.len());
            let start = cursor.min(end);
            dst.extend_from_slice(&src[start..end]);
            if end - start < base_len - cursor {
                dst.resize(dst.len() + (base_len - cursor) - (end - start), 0);
            }
        }
    }
}
