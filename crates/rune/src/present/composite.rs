//! Pure composition of sampled [`PresentedFrame`] layers (`LayerSample` translation, rectangular
//! clip, and isolated group opacity) with the non-retained base [`Instance`] stream.

#[cfg(test)]
use rune_paint::NO_CLIP;
use rune_paint::{Blend, ClipCurve, Instance, Kind, LayerSpec};

use super::content::RetainedLayerContent;
use super::frame::{LayerSample, PresentedFrame};
use super::geom::PresentRect;
use super::types::{CompositingMode, sanitize_scale};

/// Tolerance (device pixels) when recognizing an outer ancestor clip edge during capture so
/// moving the layer later re-intersects cleanly against the live clip without chopping shifted edges.
#[cfg(test)]
const CLIP_MATCH_EPS_PX: f32 = 1e-2;

/// Any clip edge at or past this magnitude is open (`NO_CLIP`), matching `rune-paint`.
const OPEN_EDGE_PX: f32 = 1e6;

/// Summary of one [`composite_presented_instances`] pass, recording cumulative instance insertions
/// per `z_slot` so deferred index-bearing draw records (`SurfaceDraw::before_instance`,
/// `ElementShaderDraw::layer_instance`, `LayerMaskDraw::layer_instance`) remain exact.
/// Single non-empty retained splice recorded during [`composite_presented_instances`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CompositeShift {
    pub(crate) z_slot: usize,
    pub(crate) surface_slot: usize,
    pub(crate) inserted: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CompositeShifts {
    /// Sorted by `(z_slot, surface_slot)` for every non-empty retained splice.
    pub(crate) entries: Vec<CompositeShift>,
}

impl CompositeShifts {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    /// Shifts a base `Kind::Layer` instance index (`ElementShaderDraw` / `LayerMaskDraw`) by all
    /// retained instances spliced at or before `base_index`.
    #[inline]
    pub(crate) fn offset_for(&self, base_index: u32) -> u32 {
        let base = base_index as usize;
        let mut add = 0usize;
        for entry in &self.entries {
            if entry.z_slot <= base {
                add = add.saturating_add(entry.inserted);
            } else {
                break;
            }
        }
        base.saturating_add(add).min(u32::MAX as usize) as u32
    }

    /// Shifts `surfaces[surface_idx].before_instance` without inverting a native surface emitted
    /// immediately BEFORE a retained layer at the same `z_slot` (`surface_idx < surface_slot`).
    #[inline]
    pub(crate) fn surface_offset_for(&self, surface_idx: usize, base_before: u32) -> u32 {
        let base = base_before as usize;
        let mut add = 0usize;
        for entry in &self.entries {
            if entry.z_slot < base || (entry.z_slot == base && surface_idx >= entry.surface_slot) {
                add = add.saturating_add(entry.inserted);
            } else if entry.z_slot > base {
                break;
            }
        }
        base.saturating_add(add).min(u32::MAX as usize) as u32
    }
}

/// Normalizes outer ancestor clip edges on captured instances to `NO_CLIP` so translating a
/// retained layer never drags its old viewport/ancestor clip along with its children, while
/// preserving tighter inner rectangular clips authored inside the subtree.
#[cfg(test)]
pub(crate) fn normalize_outer_clip(instances: &mut [Instance], outer_clip_px: [f32; 4]) {
    for inst in instances {
        if matches!(inst.kind(), Some(Kind::LayerEnd)) {
            continue;
        }
        if inst.clip[0] <= outer_clip_px[0] + CLIP_MATCH_EPS_PX {
            inst.clip[0] = NO_CLIP[0];
        }
        if inst.clip[1] <= outer_clip_px[1] + CLIP_MATCH_EPS_PX {
            inst.clip[1] = NO_CLIP[1];
        }
        if inst.clip[2] >= outer_clip_px[2] - CLIP_MATCH_EPS_PX {
            inst.clip[2] = NO_CLIP[2];
        }
        if inst.clip[3] >= outer_clip_px[3] - CLIP_MATCH_EPS_PX {
            inst.clip[3] = NO_CLIP[3];
        }
    }
}

/// Intersects an instance's axis-aligned clip rectangle `[x0, y0, x1, y1]` with `outer_clip_px`,
/// honoring open `NO_CLIP` edges.
#[inline]
pub(crate) fn intersect_instance_clip(inner: [f32; 4], outer_clip_px: [f32; 4]) -> [f32; 4] {
    let x0 = if inner[0].abs() >= OPEN_EDGE_PX {
        outer_clip_px[0]
    } else {
        inner[0].max(outer_clip_px[0])
    };
    let y0 = if inner[1].abs() >= OPEN_EDGE_PX {
        outer_clip_px[1]
    } else {
        inner[1].max(outer_clip_px[1])
    };
    let x1 = if inner[2].abs() >= OPEN_EDGE_PX {
        outer_clip_px[2]
    } else {
        inner[2].min(outer_clip_px[2])
    };
    let y1 = if inner[3].abs() >= OPEN_EDGE_PX {
        outer_clip_px[3]
    } else {
        inner[3].min(outer_clip_px[3])
    };
    [x0, y0, x1.max(x0), y1.max(y0)]
}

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
        ((dx_pt * s).round(), (dy_pt * s).round())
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
pub(crate) fn sample_outer_clip_px(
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

/// Emits one visible retained layer's translated, clipped GPU instances into `out`.
///
/// Sub-unit group opacity (`CompositingMode::IsolatedGroup`) ALWAYS wraps the unmodified full-alpha
/// children in `Instance::begin_layer` .. `Instance::end_layer` so overlapping children rasterize
/// into an isolated offscreen target and composite once at `group_opacity` instead of naively
/// multiplying child alphas.
pub fn append_sampled_layer_instances(
    sample: &LayerSample,
    content: &RetainedLayerContent,
    viewport: PresentRect,
    dpi_scale: f32,
    out: &mut Vec<Instance>,
    out_marks: Option<&mut Vec<u32>>,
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
    let src_marks = content.marks.as_deref();
    let mut out_marks = out_marks;

    match sample.compositing {
        CompositingMode::Direct => {
            for (idx, &raw) in content.instances.iter().enumerate() {
                let mut inst = raw;
                if !matches!(inst.kind(), Some(Kind::LayerEnd)) {
                    inst.translate(dx_px, dy_px);
                    inst.clip = intersect_instance_clip(inst.clip, outer_clip_px);
                }
                out.push(inst);
                if let Some(marks) = out_marks.as_deref_mut() {
                    marks.push(src_marks.and_then(|m| m.get(idx).copied()).unwrap_or(0));
                }
            }
        }
        CompositingMode::IsolatedGroup { group_opacity } => {
            if group_opacity <= 0.0 {
                return 0;
            }
            let bounds_px = if !sample.has_active_motion {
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
            };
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
            let root_mark = src_marks.and_then(|m| m.first().copied()).unwrap_or(0);
            out.push(begin);
            if let Some(marks) = out_marks.as_deref_mut() {
                marks.push(root_mark);
            }
            for (idx, &raw) in content.instances.iter().enumerate() {
                let mut inst = raw;
                if !matches!(inst.kind(), Some(Kind::LayerEnd)) {
                    inst.translate(dx_px, dy_px);
                    inst.clip = intersect_instance_clip(inst.clip, outer_clip_px);
                }
                // Preserve full authored child opacity (`sample.child_opacity_scale() == 1.0`).
                out.push(inst);
                if let Some(marks) = out_marks.as_deref_mut() {
                    marks.push(src_marks.and_then(|m| m.get(idx).copied()).unwrap_or(0));
                }
            }
            out.push(Instance::end_layer());
            if let Some(marks) = out_marks {
                marks.push(root_mark);
            }
        }
    }

    out.len() - start
}

/// Rebuilds `out_overlay_hits` by splicing each visible retained layer's `.hit()` rectangles at
/// their live presented screen positions into `base_overlay_hits` at `content.overlay_slot`, so
/// `Runtime::hit_regions()` (and `OverlayInput::Regions`) stays accurate with zero click-through.
pub(crate) fn splice_presented_overlay_hits(
    base_overlay_hits: &[[f32; 4]],
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_overlay_hits: &mut Vec<[f32; 4]>,
) {
    out_overlay_hits.clear();
    let has_any = contents.iter().any(|c| !c.overlay_local_rects.is_empty());
    if !has_any || frame.layers.is_empty() {
        out_overlay_hits.extend_from_slice(base_overlay_hits);
        return;
    }
    let base_len = base_overlay_hits.len();
    let mut plan: Vec<(usize, usize, usize)> = Vec::with_capacity(contents.len());
    for (sample_idx, sample) in frame.layers.iter().enumerate() {
        if let Some(content_idx) = contents.iter().position(|c| c.layer_id == sample.id) {
            let content = &contents[content_idx];
            if sample.is_visible() && !content.overlay_local_rects.is_empty() {
                plan.push((content.overlay_slot.min(base_len), sample_idx, content_idx));
            }
        }
    }
    plan.sort_unstable_by_key(|&(slot, sample_idx, _)| (slot, sample_idx));

    let mut cursor = 0usize;
    for (slot, sample_idx, content_idx) in plan {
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
pub(crate) fn composite_presented_instances(
    base_instances: &[Instance],
    base_marks: Option<&[u32]>,
    frame: &PresentedFrame,
    contents: &[RetainedLayerContent],
    out_instances: &mut Vec<Instance>,
    mut out_marks: Option<&mut Vec<u32>>,
    shifts: &mut CompositeShifts,
) {
    out_instances.clear();
    if let Some(marks) = out_marks.as_deref_mut() {
        marks.clear();
    }
    shifts.clear();

    if contents.is_empty() || frame.layers.is_empty() {
        out_instances.extend_from_slice(base_instances);
        if let (Some(src), Some(dst)) = (base_marks, out_marks) {
            dst.extend_from_slice(src);
        }
        return;
    }

    // Collect `(clamped_z_slot, frame_order, content_index, sample_index)` sorted by `z_slot` then
    // `frame.layers` back-to-front painter order.
    let base_len = base_instances.len();
    let mut plan: Vec<(usize, usize, usize)> = Vec::with_capacity(contents.len());
    let mut extra_cap = 0usize;
    for (sample_idx, sample) in frame.layers.iter().enumerate() {
        if let Some(content_idx) = contents.iter().position(|c| c.layer_id == sample.id) {
            let content = &contents[content_idx];
            if sample.is_visible() && !content.instances.is_empty() {
                let slot = content.z_slot.min(base_len);
                plan.push((slot, sample_idx, content_idx));
                let wrap = usize::from(sample.requires_isolation_target()) * 2;
                extra_cap = extra_cap.saturating_add(content.instances.len() + wrap);
            }
        }
    }
    plan.sort_unstable_by_key(|&(slot, sample_idx, _)| (slot, sample_idx));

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
    for (slot, sample_idx, content_idx) in plan {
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
            if let Some(last) = shifts.entries.last_mut()
                && last.z_slot == slot
                && last.surface_slot == content.surface_slot
            {
                last.inserted = last.inserted.saturating_add(inserted);
            } else {
                shifts.entries.push(CompositeShift {
                    z_slot: slot,
                    surface_slot: content.surface_slot,
                    inserted,
                });
            }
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
