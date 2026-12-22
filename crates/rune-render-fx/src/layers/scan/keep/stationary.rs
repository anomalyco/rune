//! Stationary `ScrollFadeBlur` and elided `Tiled` layer-plan reuse checks for
//! `try_keep_translated_cached_layers`.

#![forbid(unsafe_code)]

use super::{clip_non_empty, floor_ceil_rect, intersect_clip};
use crate::hash_bits::{LayerContentSig, hash_instances};
use crate::layers::cutout::InlineCutout;
use crate::layers::plan::{Disposition, rect_of};
use crate::layers::scroll_fade_blur::StripLayout;
use crate::layers::{Layers, policy};
use crate::{Blend, Instance, LAYER_SCROLL_FADE_BLUR_PARAM, layer_blur, unpack_u64_f32};

/// Returns `true` when an active, confirmed `Disposition::ScrollFadeBlur` scope overlapping
/// `first_changed..` still has an unchanged opening marker, matching strip layout and textures,
/// no nested effects, native surfaces, or spatial-node bindings, and a matching `begin..=end`
/// `LayerContentSig::Rendered` hash in `renderer.layers.hazards`.
///
/// Interior-only edits (even outside active strip `cap_rect`s) fail closed here because
/// `StripTarget::rendered_sig` is private to `scroll_fade_blur::gpu` and
/// `compute_strip_render_sig` hashes the full `begin + 1..end` slice without `cap_rect`
/// filtering. When `first_changed` falls inside an unpatched shadow diff's `begin..=end`, this
/// exits in `O(1)` without rehashing the scope.
pub(super) fn can_keep_stationary_scroll_fade_blur(
    renderer: &crate::Renderer,
    layers: &Layers,
    index: usize,
    rect: [f32; 4],
    instances: &[Instance],
    vp_clip: [f32; 4],
    first_changed: usize,
) -> bool {
    let l = layers.plan[index];
    let start = l.begin as usize;
    let end = l.end as usize;
    // `first_changed` is exact on unpatched `Baseline::Shadow` diffs (`0` may also be the
    // conservative fallback in `prepare_frame_layers_impl`, so only fast-reject when `> 0`).
    if !renderer.uploads.patched && first_changed > 0 && first_changed >= start {
        return false;
    }
    let Some(sfb_idx) = l.scroll_fade_blur else {
        return false;
    };
    let Some(draw) = renderer.layers.pending_scroll_fade_blurs.get(sfb_idx) else {
        return false;
    };
    let Some(active) = layers.scroll_fade_blur.get(index) else {
        return false;
    };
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
        return false;
    }
    let r = inst.rect;
    let r_box = [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    if !r.iter().all(|v| v.is_finite())
        || !r_box[2].is_finite()
        || !r_box[3].is_finite()
        || !(r[2] >= 0.0 && r[3] >= 0.0)
    {
        return false;
    }
    let c = intersect_clip(l.clip, l.limit);
    let eff = intersect_clip(c, vp_clip);
    if !clip_non_empty(c)
        || !clip_non_empty(eff)
        || !clip_non_empty(l.vis)
        || l.vis.map(f32::to_bits) != l.edges.map(f32::to_bits)
        || rect_of(l.vis).map(f32::to_bits) != rect.map(f32::to_bits)
    {
        return false;
    }
    let layout = StripLayout::from_draw(draw);
    if layout.active_count() == 0 || active.layout != layout {
        return false;
    }
    let layer_fmt = renderer.layer_format();
    for edge in 0..4 {
        match (layout.strips[edge], active.strips[edge].as_ref()) {
            (None, None) => {}
            (Some(geom), Some(st))
                if st.geom == geom
                    && st.skip_render
                    && st.src.texture.format() == layer_fmt
                    && st.src.texture.width() > 0
                    && st.src.texture.height() > 0
                    && st.tmp.format() == layer_fmt
                    && st.tmp.width() > 0
                    && st.tmp.height() > 0 => {}
            _ => return false,
        }
    }
    let ef = renderer.effects.partition_point(|(at, _)| *at <= l.begin);
    if renderer.effects.get(ef).is_some_and(|(at, _)| *at < l.end) {
        return false;
    }
    #[cfg(feature = "media")]
    if let Some(s) = &renderer.surfaces
        && (0..s.len()).any(|k| {
            let before = s.before_instance(k);
            before > l.begin && before <= l.end
        })
    {
        return false;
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
            || child.scroll_fade_blur.is_some()
            || child.fade_stops.is_some()
        {
            return false;
        }
        let Some(disp) = layers.planner.dispositions.get(child_idx).copied() else {
            return false;
        };
        match disp {
            Disposition::Skip | Disposition::Inline | Disposition::InlineCutout(_) => {}
            Disposition::Render { cache: None, .. }
                if layers
                    .targets
                    .get(child_idx)
                    .and_then(Option::as_ref)
                    .is_some_and(|t| t.skip_render && t.encode_sync.is_confirmed()) => {}
            _ => return false,
        }
    }
    let hazards = &renderer.layers.hazards;
    if hazards.has_shader || hazards.non_finite || hazards.scopes.len() != hazards.entries.len() {
        return false;
    }
    let Ok(h_idx) = hazards.scopes.binary_search_by_key(&l.begin, |&(b, _)| b) else {
        return false;
    };
    if hazards.scopes[h_idx] != (l.begin, l.end) {
        return false;
    }
    let LayerContentSig::Rendered { len, hash } = hazards.entries[h_idx].content else {
        return false;
    };
    let Some(slice) = instances.get(start..=end) else {
        return false;
    };
    u64::from(len) == slice.len() as u64
        && slice.iter().all(|item| item.spatial_id() == 0)
        && hash_instances(slice) == hash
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
