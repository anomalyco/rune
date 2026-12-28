//! Stationary `ScrollFadeBlur` and elided `Tiled` layer-plan reuse checks for
//! `try_keep_translated_cached_layers`.

#![forbid(unsafe_code)]

use super::{clip_non_empty, floor_ceil_rect, intersect_clip, rect_covers};
use crate::hash_bits::{LayerContentSig, LayerHazards, hash_instances};
use crate::layers::cutout::InlineCutout;
use crate::layers::plan::{Disposition, rect_of};
use crate::layers::scroll_fade_blur::{StripLayout, compute_strip_render_sig};
use crate::layers::{Layers, policy};
use crate::{Blend, Instance, LAYER_SCROLL_FADE_BLUR_PARAM, layer_blur, unpack_u64_f32};

/// Deferred `LayerContentSig::Rendered` refresh for a kept `ScrollFadeBlur` scope whose interior
/// changed while every active strip signature stayed intact.
#[derive(Clone, Copy)]
pub(super) struct SfbHazardUpdate {
    hazard_index: usize,
    content: LayerContentSig,
}

/// Outcome of validating a stationary `Disposition::ScrollFadeBlur` scope.
#[derive(Clone, Copy)]
pub(super) enum ScrollFadeKeep {
    /// Entire `begin..=end` slice matches `renderer.layers.hazards`; nested children are also
    /// unchanged and may be skipped via `verified_end = l.end`.
    Unchanged,
    /// Every active strip's scoped `compute_strip_render_sig` matches `StripTarget::rendered_sig`
    /// while at least one interior-only instance changed. Callers must keep validating nested
    /// child layers and apply the deferred hazard refresh only after the full keep pass succeeds.
    InteriorChanged(SfbHazardUpdate),
}

const SFB_UPDATE_STACK: usize = 8;

/// Stack-backed buffer of deferred `ScrollFadeBlur` hazard refreshes (zero partial mutation if a
/// later layer fails validation and triggers a full rebuild).
pub(super) struct SfbHazardUpdates {
    stack: [SfbHazardUpdate; SFB_UPDATE_STACK],
    len: usize,
    overflow: Vec<SfbHazardUpdate>,
}

impl SfbHazardUpdates {
    #[inline]
    pub(super) fn new() -> Self {
        let empty = SfbHazardUpdate {
            hazard_index: 0,
            content: LayerContentSig::Rendered { len: 0, hash: (0, 0) },
        };
        Self { stack: [empty; SFB_UPDATE_STACK], len: 0, overflow: Vec::new() }
    }

    #[inline]
    pub(super) fn push(&mut self, update: SfbHazardUpdate) {
        if self.len < SFB_UPDATE_STACK {
            self.stack[self.len] = update;
            self.len += 1;
        } else {
            self.overflow.push(update);
        }
    }

    #[inline]
    pub(super) fn apply(self, hazards: &mut LayerHazards) {
        for u in self.stack[..self.len].iter().chain(&self.overflow) {
            hazards.entries[u.hazard_index].content = u.content;
        }
    }
}

/// Validates an active, confirmed `Disposition::ScrollFadeBlur` scope overlapping
/// `first_changed..`, returning `Some(ScrollFadeKeep::Unchanged)` when `begin..=end` matches its
/// recorded `LayerContentSig::Rendered` hash, or `Some(ScrollFadeKeep::InteriorChanged(_))` when
/// only interior instances outside every active strip's `cap_rect` changed and the scope's opening
/// marker covers `eff` so `vis`/`edges` remain invariant.
pub(super) fn can_keep_stationary_scroll_fade_blur(
    renderer: &crate::Renderer,
    layers: &Layers,
    index: usize,
    rect: [f32; 4],
    instances: &[Instance],
    vp_clip: [f32; 4],
    first_changed: usize,
) -> Option<ScrollFadeKeep> {
    let l = layers.plan[index];
    let start = l.begin as usize;
    let end = l.end as usize;
    let sfb_idx = l.scroll_fade_blur?;
    let draw = renderer.layers.pending_scroll_fade_blurs.get(sfb_idx)?;
    let active = layers.scroll_fade_blur.get(index)?;
    let inst = &instances[start];
    if l.cache.is_some()
        || l.free
        || l.turn.is_some()
        || l.blur != 0.0
        || l.blur_atlas
        || l.hw_bilinear
        || l.support != 0.0
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.drop_shadow.is_some()
        || l.render_effect.is_some()
        || l.fade_stops.is_some()
        || l.inline_cutout != InlineCutout::None
        || draw.layer_instance != l.begin
        || !l
            .parent
            .is_none_or(|p| p < index && layers.planner.dispositions[p] == Disposition::Inline)
        || inst.params[3].to_bits() != LAYER_SCROLL_FADE_BLUR_PARAM.to_bits()
        || inst.is_affine_layer()
        || inst.is_perspective_layer()
        || inst.layer_transform().is_some()
        || inst.layer_fade_stops().is_some()
        || inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits)
        || inst.fade != l.fade
        || inst.radii.map(f32::to_bits) != l.hole.map(f32::to_bits)
        || policy::sanitize_layer_opacity(inst.fill[3]).to_bits() != l.opacity.to_bits()
        || inst.layer_blend() != l.blend
        || inst.layer_blend_mode() != l.blend_mode
        || inst.layer_isolated() != l.isolated
        || inst.layer_filter() != l.filter
        || inst.layer_mips() != l.mips
        || layer_blur::sigma(inst.params[2]) != 0.0
    {
        return None;
    }
    let r = inst.rect;
    let r_box = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    if !r.iter().all(|v| v.is_finite())
        || !r_box[2].is_finite()
        || !r_box[3].is_finite()
        || !(r[2] >= 0.0 && r[3] >= 0.0)
    {
        return None;
    }
    let c = intersect_clip(l.clip, l.limit);
    let eff = intersect_clip(c, vp_clip);
    if !clip_non_empty(c)
        || !clip_non_empty(eff)
        || !clip_non_empty(l.vis)
        || l.vis.map(f32::to_bits) != l.edges.map(f32::to_bits)
        || rect_of(l.vis).map(f32::to_bits) != rect.map(f32::to_bits)
    {
        return None;
    }
    let layout = StripLayout::from_draw(draw);
    if layout.active_count() == 0 || active.layout != layout {
        return None;
    }
    let layer_fmt = renderer.layer_format();
    for edge in 0..4 {
        match (layout.strips[edge], active.strips[edge].as_ref()) {
            (None, None) => {}
            (Some(geom), Some(st))
                if st.geom == geom
                    && st.skip_render
                    && st.rendered_sig.is_some()
                    && st.src.texture.format() == layer_fmt
                    && st.src.texture.width() > 0
                    && st.src.texture.height() > 0
                    && st.tmp.format() == layer_fmt
                    && st.tmp.width() > 0
                    && st.tmp.height() > 0 => {}
            _ => return None,
        }
    }
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return None;
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return None;
    }
    for (child_idx, child) in layers.plan.iter().enumerate().skip(index + 1) {
        if child.begin >= l.end {
            break;
        }
        if child.end >= l.end
            || child.cache.is_some()
            || child.shader.is_some()
            || child.mask.is_some()
            || child.motion_blur.is_some()
            || child.drop_shadow.is_some()
            || child.render_effect.is_some()
            || child.scroll_fade_blur.is_some()
            || child.fade_stops.is_some()
        {
            return None;
        }
        let disp = layers.planner.dispositions.get(child_idx).copied()?;
        match disp {
            Disposition::Skip | Disposition::Inline | Disposition::InlineCutout(_) => {}
            Disposition::Render { cache: None, .. }
                if layers
                    .targets
                    .get(child_idx)
                    .and_then(Option::as_ref)
                    .is_some_and(|t| t.skip_render && t.encode_sync.is_confirmed()) => {}
            _ => return None,
        }
    }
    let hazards = &renderer.layers.hazards;
    if hazards.has_shader || hazards.non_finite || hazards.scopes.len() != hazards.entries.len() {
        return None;
    }
    let h_idx = hazards.scopes.binary_search_by_key(&l.begin, |&(b, _)| b).ok()?;
    if hazards.scopes[h_idx] != (l.begin, l.end) {
        return None;
    }
    let LayerContentSig::Rendered { len, hash } = hazards.entries[h_idx].content else {
        return None;
    };
    let slice = instances.get(start..=end)?;
    if u64::from(len) != slice.len() as u64 || !slice.iter().all(|item| item.spatial_id() == 0) {
        return None;
    }
    let bounds_stable = || {
        rect_covers(r_box, eff)
            && floor_ceil_rect(eff).map(f32::to_bits) == l.vis.map(f32::to_bits)
    };
    let strips_match = || {
        (0..4).all(|edge| match (layout.strips[edge], active.strips[edge].as_ref()) {
            (None, None) => true,
            (Some(geom), Some(st)) => {
                let valid_bounds = geom.pass1_uniforms(draw.clip_rect).valid_bounds;
                let cur = compute_strip_render_sig(
                    renderer,
                    index,
                    &geom,
                    valid_bounds,
                    &draw.exempt_ranges,
                    instances,
                );
                cur.is_some() && cur == st.rendered_sig
            }
            _ => false,
        })
    };
    let interior_update = |new_hash| SfbHazardUpdate {
        hazard_index: h_idx,
        content: LayerContentSig::Rendered { len, hash: new_hash },
    };
    if first_changed > 0 && first_changed < start {
        let new_hash = hash_instances(slice);
        if new_hash == hash {
            return Some(ScrollFadeKeep::Unchanged);
        }
        return (bounds_stable() && strips_match())
            .then_some(ScrollFadeKeep::InteriorChanged(interior_update(new_hash)));
    }
    // Check scoped strip signatures before hashing `start..=end` so scroll and strip-dirty edits
    // reject without running a full-slice hash.
    if !strips_match() {
        return None;
    }
    let new_hash = hash_instances(slice);
    if new_hash == hash {
        return Some(ScrollFadeKeep::Unchanged);
    }
    bounds_stable().then_some(ScrollFadeKeep::InteriorChanged(interior_update(new_hash)))
}

/// Returns `true` when an elided (`begin + 1 == end`), confirmed `Disposition::Tiled` layer
/// overlapping `first_changed..` still carries an unchanged opening marker, `(node, sig)` key,
/// clip/fade/opacity/blend flags, zero `spatial_id`, and exact `edges`/`vis` bounds.
pub(super) fn can_keep_stationary_tiled_layer(
    renderer: &crate::Renderer,
    layers: &Layers,
    index: usize,
    rect: [f32; 4],
    inst: &Instance,
    vp_clip: [f32; 4],
) -> bool {
    let l = layers.plan[index];
    if l.begin + 1 != l.end {
        return false;
    }
    let Some(al) = layers.tiled.get(index) else {
        return false;
    };
    let key = (al.node, al.sig);
    if !al.complete
        || al.tiles.is_empty()
        || l.cache != Some(key)
        || l.free
        || l.turn.is_some()
        || l.blur != 0.0
        || l.blur_atlas
        || l.hw_bilinear
        || l.support != 0.0
        || l.hole != [0.0; 4]
        || l.shader.is_some()
        || l.mask.is_some()
        || l.motion_blur.is_some()
        || l.scroll_fade_blur.is_some()
        || l.drop_shadow.is_some()
        || l.render_effect.is_some()
        || l.fade_stops.is_some()
        || l.inline_cutout != InlineCutout::None
        || l.blend != Blend::SourceOver
        || !l.blend_mode.is_normal()
        || !l.filter.is_linear()
        || l.mips
        || !l
            .parent
            .is_none_or(|p| p < index && layers.planner.dispositions[p] == Disposition::Inline)
        || inst.params[3] != 1.0
        || inst.spatial_id() != 0
        || (unpack_u64_f32(inst.radii), unpack_u64_f32(inst.uv)) != key
        || inst.clip.map(f32::to_bits) != l.clip.map(f32::to_bits)
        || inst.fade != l.fade
        || policy::sanitize_layer_opacity(inst.fill[3]).to_bits() != l.opacity.to_bits()
        || inst.layer_blend() != l.blend
        || inst.layer_blend_mode() != l.blend_mode
        || inst.layer_isolated() != l.isolated
        || inst.layer_filter() != l.filter
        || inst.layer_mips() != l.mips
        || layer_blur::sigma(inst.params[2]) != 0.0
        || inst.is_affine_layer()
        || inst.is_perspective_layer()
        || inst.layer_transform().is_some()
        || inst.layer_fade_stops().is_some()
    {
        return false;
    }
    let layer_fmt = renderer.layer_format();
    if !al.tiles.iter().all(|tile| {
        !tile.needs_render
            && tile.target.cache == Some(key)
            && tile.target.encode_sync.is_confirmed()
            && tile.target.texture.format() == layer_fmt
            && tile.target.texture.mip_level_count() == 1
    }) {
        return false;
    }
    let r = inst.rect;
    if !r.iter().all(|v| v.is_finite()) {
        return false;
    }
    let e = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    if !e[2].is_finite() || !e[3].is_finite() || !(e[2] > e[0] && e[3] > e[1]) {
        return false;
    }
    let new_edges = floor_ceil_rect(e);
    if new_edges.map(f32::to_bits) != l.edges.map(f32::to_bits) {
        return false;
    }
    let c = intersect_clip(l.clip, l.limit);
    if !clip_non_empty(c) {
        return false;
    }
    let raw_vis = intersect_clip(intersect_clip(e, c), vp_clip);
    if !clip_non_empty(raw_vis) {
        return false;
    }
    let new_vis = floor_ceil_rect(raw_vis);
    clip_non_empty(new_vis)
        && new_vis.map(f32::to_bits) == l.vis.map(f32::to_bits)
        && rect_of(new_vis).map(f32::to_bits) == rect.map(f32::to_bits)
}
