//! Paint records that keep a place in the painter stream for pixels Rune doesn't paint itself:
//! effect slots a compositor fills (`El::effect`) and backdrop blurs (`El::backdrop_blur`).
use super::intersect;
use crate::render::{EffectBackdropDraw, Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, Kind, LayerSpec, NO_CLIP};

/// Overlays any presented `El::live_effect_data` lanes from `scene` onto `data`.
#[inline]
#[doc(hidden)] pub fn resolve_effect_data(
    scene: &rune_motion::Scene,
    id: rune_motion::NodeId,
    mut data: [f32; 4],
) -> [f32; 4] {
    if scene.store().track_len() == 0 {
        return data;
    }
    for (lane, &prop) in crate::runtime::motion::props::P_EFFECT_DATA.iter().enumerate() {
        if let Some(v) = crate::runtime::motion::scene_access::get_custom(scene, id, prop) {
            data[lane] = v;
        }
    }
    data
}

#[inline]
fn pack_slot_fallback(effect: &crate::el::effect::EffectSlot, s: f32, sc: f32) -> ([f32; 3], f32) {
    let Some(fb) = effect.fallback else {
        return ([0.0; 3], 0.0);
    };
    let bw = if fb.border_width > 0.0 {
        super::pixel_snap::line_width(fb.border_width * s) * sc
    } else {
        0.0
    };
    Instance::pack_effect_fallback(fb.fill, bw, fb.border_color)
}

#[inline]
fn push_effect_backdrop_draw(
    effect_backdrops: &mut Vec<EffectBackdropDraw>,
    at: u32,
    effect: &crate::el::effect::EffectSlot,
    rect: [f32; 4],
    k_px: f32,
) {
    if !effect.backdrop || !effect.backdrop_bounded {
        return;
    }
    let rect_px = effect.backdrop_rect.map(|[lx, ly, lw, lh]| {
        if !(lw > 0.0 && lh > 0.0) {
            let x = rect[0] + lx * k_px;
            let y = rect[1] + ly * k_px;
            return [x, y, x, y];
        }
        let bleed_px = effect.bleed * k_px;
        let x0 = rect[0] + lx * k_px - bleed_px;
        let y0 = rect[1] + ly * k_px - bleed_px;
        let x1 = rect[0] + (lx + lw) * k_px + bleed_px;
        let y1 = rect[1] + (ly + lh) * k_px + bleed_px;
        [x0, y0, x1, y1]
    });
    effect_backdrops.push(EffectBackdropDraw::new(at, rect_px, effect.backdrop_coalesce));
}

/// Adjusts `EffectBackdropDraw::at` indices after `end_layer` folds a scope at `start` (removing
/// the opening `Kind::Layer` instance and shifting every instance at `> start` down by 1).
#[inline]
#[doc(hidden)] pub fn shift_effect_backdrops_folded(
    draws: &mut [EffectBackdropDraw],
    start: usize,
) {
    for draw in draws {
        if draw.at as usize > start {
            draw.at = draw.at.saturating_sub(1);
        }
    }
}

/// Adjusts `BackdropFilterDraw::instance` indices after `end_layer` folds a scope at `start`
/// (removing the opening `Kind::Layer` instance and shifting its folded body at `start..` down by
/// 1). Matches post-fold `instances[start..]` from the tail of `draws` so isolated paint walks
/// (`PaintCarry`) that retain the live frame's `backdrop_filters` prefix before their own entries
/// never shift live indices when folding an isolated layer.
#[inline]
#[doc(hidden)] pub fn shift_backdrop_filters_folded(
    draws: &mut [crate::render::BackdropFilterDraw],
    instances: &[Instance],
    start: usize,
) {
    if draws.is_empty() {
        return;
    }
    for (new_idx, inst) in instances.iter().enumerate().skip(start) {
        if inst.kind() != Some(Kind::BackdropBlur)
            || inst.params[2] != crate::render::BACKDROP_FILTER_PARAM
        {
            continue;
        }
        let Some(old_idx) = new_idx.checked_add(1).and_then(|i| u32::try_from(i).ok()) else {
            break;
        };
        if let Some(draw) = draws.iter_mut().rev().find(|draw| {
            draw.instance == old_idx && inst.uv == crate::render::pack_u64_f32(draw.state_hash)
        }) {
            draw.instance = old_idx - 1;
        }
    }
}

/// Pushes the effect slot `effect` tagged `mark` over `rect` with corner `radii`, clipped by
/// `clip` and the packed `fade`, at window scale `s`, element scale `sc` (`k_px = sc * s`),
/// and paint opacity `o`.
/// A compositor paints whatever it likes at a slot, so by default a faded slot gets its own layer
/// that applies the opacity, instead of a factor it could forget. When `effect.applies_opacity`
/// is set, the slot skips that layer and carries `o` in `fill[3]` (`EffectSite::opacity`).
/// Returns the index of the slot when wrapped in an isolated layer.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn push_effect(
    instances: &mut Vec<Instance>,
    effect_backdrops: &mut Vec<EffectBackdropDraw>,
    (effect, mark): (crate::el::effect::EffectSlot, u32),
    (rect, radii, clip, fade): ([f32; 4], [f32; 4], [f32; 4], [u32; 4]),
    (s, sc): (f32, f32),
    o: f32,
    slant: f32,
) -> Option<usize> {
    let o = o.clamp(0.0, 1.0);
    if effect.applies_opacity && o <= 0.001 {
        return None;
    }
    let k_px = sc * s;
    let (fb_rgb, fb_bw) = pack_slot_fallback(&effect, s, sc);
    let slot = Instance {
        rect,
        radii,
        fill: [fb_rgb[0], fb_rgb[1], fb_rgb[2], if effect.applies_opacity { o } else { 1.0 }],
        border: [(mark & 0xFFFF) as f32, (mark >> 16) as f32, slant, fb_bw],
        params: [if effect.backdrop { 1.0 } else { 0.0 }, KIND_EFFECT, effect.bleed * k_px, k_px],
        uv: effect.data,
        clip,
        fade,
    };
    if o >= 1.0 || effect.applies_opacity {
        let slot_at = instances.len() as u32;
        instances.push(slot);
        push_effect_backdrop_draw(effect_backdrops, slot_at, &effect, rect, k_px);
        return None;
    }
    let mut marker = Instance::begin_layer(rect, clip, LayerSpec { opacity: o, ..Default::default() });
    marker.fade = fade;
    instances.push(marker);
    let slot_at = instances.len() as u32;
    instances.push(Instance { clip: NO_CLIP, ..slot });
    push_effect_backdrop_draw(effect_backdrops, slot_at, &effect, rect, k_px);
    instances.push(Instance::end_layer());
    Some(instances.len() - 2)
}

/// Pushes a backdrop effect slot that applies its own opacity (`El::effect_backdrop(true)` and
/// `El::effect_applies_opacity(true)`) ahead of the element's own opacity-only layer, so the
/// compositor samples the backdrop behind the element while applying `o` (`EffectSite::opacity`).
/// Returns the signed corner radius an outer shadow leaves clear over the slot.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn push_backdrop_effect(
    instances: &mut Vec<Instance>,
    effect_backdrops: &mut Vec<EffectBackdropDraw>,
    (effect, mark): (crate::el::effect::EffectSlot, u32),
    (rect, radii, continuous): ([f32; 4], [f32; 4], bool),
    (clip, fade, fade_origin): ([f32; 4], [f32; 4], [f32; 4]),
    rounded: Option<([f32; 4], [f32; 4])>,
    (s, sc, o, slant): (f32, f32, f32, f32),
) -> f32 {
    let k_px = sc * s;
    let (fb_rgb, fb_bw) = pack_slot_fallback(&effect, s, sc);
    let mut slot = Instance {
        rect,
        radii: if continuous { radii.map(|v| -v) } else { radii },
        fill: [fb_rgb[0], fb_rgb[1], fb_rgb[2], o.clamp(0.0, 1.0)],
        border: [(mark & 0xFFFF) as f32, (mark >> 16) as f32, slant, fb_bw],
        params: [1.0, KIND_EFFECT, effect.bleed * k_px, k_px],
        uv: effect.data,
        clip,
        fade: crate::render::pack_fade(fade, fade_origin, clip),
    };
    if let Some((_, round_radii)) = rounded {
        slot.round_clip_corners(round_radii);
    }
    let slot_at = instances.len() as u32;
    instances.push(slot);
    push_effect_backdrop_draw(effect_backdrops, slot_at, &effect, rect, k_px);
    let radius = crate::system_material::clamp_radius(radii, rect[2], rect[3]);
    if continuous { -radius } else { radius }
}

/// Pushes a backdrop blur record (`El::backdrop_blur`) of `sigma` points over `rect` with corner
/// `radii` (continuous when `continuous`), cut by `clip`, the soft edges `fade` from
/// `fade_origin` and an ancestor's rounded clip `rounded`, at `k_px` device pixels per point and
/// opacity `o`. Returns the signed corner radius an outer shadow leaves clear over the blur.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn push_backdrop_blur(instances: &mut Vec<Instance>, backdrop_filters: &mut Vec<crate::render::BackdropFilterDraw>, sigma: f32, filter: Option<crate::color_matrix::ColorMatrix>, (rect, radii, continuous): ([f32; 4], [f32; 4], bool),
    (clip, fade, fade_origin): ([f32; 4], [f32; 4], [f32; 4]), rounded: Option<([f32; 4], [f32; 4])>, k_px: f32, o: f32) -> f32 {
    // One clip rectangle fits the packed ABI: a rounded clip cut by `clip` keeps only the cut.
    let (clip, round) = match rounded {
        Some((mask, radii)) if intersect(clip, mask) == mask => (mask, Some(radii)),
        Some((mask, _)) => (intersect(clip, mask), None),
        None => (clip, None),
    };
    let (filter_param, uv) = match filter.filter(|m| m.is_finite() && !m.is_identity()) {
        Some(matrix) => {
            let draw = crate::render::BackdropFilterDraw::new(instances.len() as u32, matrix);
            let hash = draw.state_hash;
            backdrop_filters.push(draw);
            (crate::render::BACKDROP_FILTER_PARAM, crate::render::pack_u64_f32(hash))
        }
        None => (0.0, [0.0; 4]),
    };
    let mut record = Instance {
        rect,
        radii: if continuous { radii.map(|v| -v) } else { radii },
        fill: [0.0, 0.0, 0.0, o],
        border: [0.0; 4],
        params: [sigma * k_px, KIND_BACKDROP_BLUR, filter_param, k_px],
        uv,
        clip,
        fade: crate::render::pack_fade(fade, fade_origin, clip),
    };
    if let Some(radii) = round { super::content::clip::apply_rounded_clip_to_instance(&mut record, radii); }
    instances.push(record);
    let radius = crate::system_material::clamp_radius(radii, rect[2], rect[3]);
    if continuous { -radius } else { radius }
}
