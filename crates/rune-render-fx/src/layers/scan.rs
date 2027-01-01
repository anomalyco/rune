//! Layer scope scanning and unchanged-plan reuse guards for `Renderer::prepare_layers_inner`.

use std::num::NonZeroU8;

use super::*;

pub(crate) mod keep;
pub(crate) mod reuse;

/// Whether `i` is a `Kind::Layer` record requiring `LAYER_SHADER_EFFECTS_HOOK` (blur, mask,
/// motion blur, scroll-fade blur, drop shadow, circular cutout, affine, or perspective).
#[inline]
pub(super) fn instance_needs_layer_shaders(i: &Instance) -> bool {
    i.kind() == Some(Kind::Layer)
        && (layer_blur::sigma(i.params[2]) > 0.0
            || i.params[3] == LAYER_MASK_PARAM
            || i.params[3] == LAYER_MOTION_BLUR_PARAM
            || i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM
            || i.params[3] == LAYER_DROP_SHADOW_PARAM
            || i.params[3] == LAYER_RENDER_EFFECT_PARAM
            || (i.params[3] != 1.0 && i.radii != [0.0; 4])
            || i.is_affine_layer()
            || i.is_perspective_layer()
            || !i.layer_filter().is_linear()
            || i.layer_mips())
}

/// Content fingerprint of an uncached isolated layer's encoded offscreen target.
///
/// When a live slot target already encoded this exact fingerprint and no backing glyph,
/// outline, or image atlas dependency mutated, `encode_layers_timed` skips re-rendering its
/// offscreen pass while `paint_layers` still updates the composite quad (opacity, clip, turn).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerRenderSig {
    rect_bits: [u32; 4],
    blur_bits: u32,
    /// Packed `0x80 | blend(bit 0) | srgb_blend(bit 1) | (layer_format_tag << 2)`.
    /// Non-zero sentinel preserves the `Option<LayerRenderSig>` niche (80 B).
    flags: NonZeroU8,
    fade_stops: [u32; 2],
    bindings: u64,
    atlas_gen: u64,
    image_gen: u64,
    len: u32,
    /// Fold of `(sid, slot_gen[sid])` for referenced spatial slots (`0` when none; fills padding).
    pub(crate) spatial_hash: u32,
    hash: (u64, u64),
}

const _: () = {
    assert!(std::mem::size_of::<LayerRenderSig>() == 80);
    assert!(std::mem::size_of::<Option<LayerRenderSig>>() == 80);
};

impl LayerRenderSig {
    const FORMAT_SRGB_MASK: u8 = 0x1E;
    /// Marks a signature hashed relative to `rect[0..2]` (with `rect_bits` storing `[0, 0, w, h]`)
    /// so translating flat, non-spatial isolated groups reuse their encoded offscreen texture.
    const RELATIVE_BIT: u8 = 1 << 6;

    #[inline]
    const fn format_and_srgb_bits(format: rune_gpu::TextureFormat, srgb_blend: bool) -> u8 {
        ((srgb_blend as u8) << 1) | (super::policy::layer_format_tag(format) << 2)
    }

    #[inline]
    const fn matches_format_and_srgb(self, format: rune_gpu::TextureFormat, srgb_blend: bool) -> bool {
        (self.flags.get() & Self::FORMAT_SRGB_MASK)
            == Self::format_and_srgb_bits(format, srgb_blend)
    }

    #[inline]
    const fn is_relative(self) -> bool {
        (self.flags.get() & Self::RELATIVE_BIT) != 0
    }

    #[inline]
    fn matches_rect(self, rect: [f32; 4]) -> bool {
        let expected = if self.is_relative() {
            [0.0, 0.0, rect[2], rect[3]]
        } else {
            rect
        };
        self.rect_bits == crate::hash_bits::f32x4_bits(expected)
    }
}

/// Snapshot of renderer and stream inputs a layer `plan` was built against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PlanGuard {
    pub instance_len: usize,
    viewport: (u32, u32),
    format: rune_gpu::TextureFormat,
    cache_budget: u64,
    extra_len: u32,
    /// Packed `breaker_mask(bits 0..=5) | (srgb_blend << 6)`.
    breaker_and_blend: u8,
    /// Packed `0x80 | layer_format_tag(bits 0..=2) | uber_key(bits 3..=4)`.
    /// Non-zero sentinel preserves the `Option<PlanGuard>` niche (72 B).
    layer_and_uber: NonZeroU8,
    bindings: u64,
    surface_count: u32,
    surface_hash: [u64; 2],
}

impl PlanGuard {
    #[inline]
    pub(super) fn matches_ignoring_viewport(self, other: Self) -> bool {
        Self { viewport: other.viewport, ..self } == other
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<PlanGuard>() <= 72);
    assert!(std::mem::size_of::<Option<PlanGuard>>() <= 72);
};

#[inline]
fn mix_u64(h1: &mut u64, h2: &mut u64, v: u64) {
    *h1 = (*h1 ^ v).wrapping_mul(0x0000_0100_0000_01b3);
    *h2 = h2
        .wrapping_add(v.wrapping_mul(0xbf58_476d_1ce4_e5b9))
        .rotate_left(27);
}

#[inline]
const fn pack_u32(lo: u32, hi: u32) -> u64 {
    (lo as u64) | ((hi as u64) << 32)
}

#[inline]
fn element_shader_eq(
    a: &element_shader::ElementShaderDraw,
    b: &element_shader::ElementShaderDraw,
) -> bool {
    a.layer_instance == b.layer_instance
        && a.state_hash == b.state_hash
        && a.param_count == b.param_count
        && a.pending == b.pending
        && a.scale.to_bits() == b.scale.to_bits()
        && a.time.to_bits() == b.time.to_bits()
        && a.logical_size.map(f32::to_bits) == b.logical_size.map(f32::to_bits)
        && a.element_rect.map(f32::to_bits) == b.element_rect.map(f32::to_bits)
        && a.spec.content_hash() == b.spec.content_hash()
        && (std::ptr::eq(a.spec.entry_point(), b.spec.entry_point())
            || a.spec.entry_point() == b.spec.entry_point())
        && (std::ptr::eq(a.spec.source(), b.spec.source()) || a.spec.source() == b.spec.source())
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

impl LayersScanFxExt for crate::Renderer {
    /// Syncs per-frame shader, mask, motion-blur, scroll-fade-blur, and backdrop-filter slices
    /// into `self.layers`, skipping any slice whose pending records already match.
    fn sync_effect_slices(
        &mut self,
        shaders: &[element_shader::ElementShaderDraw],
        masks: &[mask::LayerMaskDraw],
        motion_blurs: &[motion_blur::LayerMotionBlurDraw],
        scroll_fade_blurs: &[scroll_fade_blur::LayerScrollFadeBlurDraw],
        drop_shadows: &[drop_shadow::LayerDropShadowDraw],
        backdrop_filters: &[backdrop_blur::BackdropFilterDraw],
    ) {
        if self.layers.pending_shaders.len() != shaders.len()
            || !self
                .layers
                .pending_shaders
                .iter()
                .zip(shaders)
                .all(|(a, b)| element_shader_eq(a, b))
        {
            self.set_element_shaders(shaders);
        }
        if self.layers.pending_masks.as_slice() != masks {
            self.set_layer_masks(masks);
        }
        if self.layers.pending_motion_blurs.as_slice() != motion_blurs {
            self.set_layer_motion_blurs(motion_blurs);
        }
        if self.layers.pending_scroll_fade_blurs.as_slice() != scroll_fade_blurs {
            self.set_layer_scroll_fade_blurs(scroll_fade_blurs);
        }
        if self.layers.pending_drop_shadows.as_slice() != drop_shadows {
            self.set_layer_drop_shadows(drop_shadows);
        }
        if self.layers.pending_backdrop_filters.as_slice() != backdrop_filters {
            debug_assert!(
                backdrop_filters.is_empty() || backdrop_blur::hooks::get().is_some(),
                "BackdropFilterDraw synced without BACKDROP_BLUR_HOOK registered"
            );
            self.set_backdrop_filters(backdrop_filters);
        }
    }

    fn layer_plan_guard(&self, instance_len: usize, viewport: (u32, u32)) -> PlanGuard {
        let lost_gen = self
            .uploads
            .staging
            .as_ref()
            .map_or(0, rune_staging::Staging::lost);
        self.layer_plan_guard_with_lost(instance_len, viewport, lost_gen)
    }

    /// Scans one instance into `self.layers.plan`, registering `LAYER_EFFECTS_HOOK` (or
    /// `LAYER_SHADER_EFFECTS_HOOK` for shader-backed layers) when a `Kind::Layer` is pushed.
    #[inline]
    fn scan_layer_instance(
        &mut self,
        index: usize,
        i: &Instance,
        viewport: (u32, u32),
        record_top_scopes: bool,
    ) {
        if i.kind() == Some(Kind::Layer) {
            if instance_needs_layer_shaders(i) {
                super::hooks::register_layer_effects();
            } else {
                super::hooks::register_layer_isolation();
            }
        }
        self.scan_layer_instance_impl(index, i, viewport, record_top_scopes);
    }

    /// Internal non-registering form called from `prepare_layers_inner_impl` (already behind
    /// `LAYER_EFFECTS_HOOK`) so isolation-only paths never root `register_layer_effects()`.
    #[inline]
    fn scan_layer_instance_inner(
        &mut self,
        index: usize,
        i: &Instance,
        viewport: (u32, u32),
        record_top_scopes: bool,
    ) {
        self.scan_layer_instance_impl(index, i, viewport, record_top_scopes);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersScanFxExt {
    fn sync_effect_slices(&mut self, p0: &[element_shader::ElementShaderDraw], p1: &[mask::LayerMaskDraw], p2: &[motion_blur::LayerMotionBlurDraw], p3: &[scroll_fade_blur::LayerScrollFadeBlurDraw], p4: &[drop_shadow::LayerDropShadowDraw], p5: &[backdrop_blur::BackdropFilterDraw]);
    fn layer_plan_guard(&self, p0: usize, p1: (u32, u32)) -> PlanGuard;
    fn scan_layer_instance(&mut self, p0: usize, p1: &Instance, p2: (u32, u32), p3: bool);
    fn scan_layer_instance_inner(&mut self, p0: usize, p1: &Instance, p2: (u32, u32), p3: bool);
}

impl LayersScanSuperFxExt for crate::Renderer {

    fn layer_plan_guard_with_lost(
        &self,
        instance_len: usize,
        viewport: (u32, u32),
        lost_gen: u64,
    ) -> PlanGuard {
        let bits = |feature| match self.breakers.health(feature) {
            breaker::Health::Untried => 0u8,
            breaker::Health::Checking { .. } => 1,
            breaker::Health::Working => 2,
            breaker::Health::Broken => 3,
        };
        let breaker_mask = bits(breaker::Feature::Isolation)
            | (bits(breaker::Feature::PlusLighter) << 2)
            | (bits(breaker::Feature::LayerBlur) << 4);
        let breaker_and_blend = breaker_mask | (u8::from(self.srgb_blend) << 6);
        let uber_bits = match self.uber_key {
            super::super::pipelines::cache::UberKey::Classic { precompiled } => {
                u8::from(precompiled) << 4
            }
            super::super::pipelines::cache::UberKey::Windfoil { precompiled } => {
                (1 << 3) | (u8::from(precompiled) << 4)
            }
        };
        let layer_and_uber =
            NonZeroU8::new(0x80 | super::policy::layer_format_tag(self.layer_format()) | uber_bits)
                .expect("0x80 sentinel is non-zero");
        #[cfg(feature = "media")]
        let (surface_count, mut h1, mut h2) = match &self.surfaces {
            Some(s) => {
                let count = s.len();
                let (mut h1, mut h2) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
                for idx in 0..count {
                    mix_u64(&mut h1, &mut h2, u64::from(s.before_instance(idx)));
                }
                (count as u32, h1, h2)
            }
            None => (0, 0, 0),
        };
        #[cfg(not(feature = "media"))]
        let (surface_count, mut h1, mut h2) = (0u32, 0u64, 0u64);
        let layers = &self.layers;
        let fx = layers.fx.layers_ref();
        let ba_bits = match self.breakers.blur_atlas {
            breaker::Health::Untried => 0u64,
            breaker::Health::Checking { .. } => 1,
            breaker::Health::Working => 2,
            breaker::Health::Broken => 3,
        };
        if ba_bits != 0 {
            mix_u64(&mut h1, &mut h2, 0x4241_5f48 ^ ba_bits);
        }
        let has_retained_effects = !layers.pending_masks.is_empty()
            || !layers.pending_scroll_fade_blurs.is_empty()
            || fx.is_some_and(|fx| !fx.tiled.active.is_empty() || !fx.inline_cutouts.is_empty() || fx.blur_atlas.has_active());
        if has_retained_effects {
            if !layers.pending_masks.is_empty() {
                mix_u64(&mut h1, &mut h2, 0x4d41_534b);
                mix_u64(&mut h1, &mut h2, layers.pending_masks.len() as u64);
                for m in &layers.pending_masks {
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(m.layer_instance, u32::from(m.stop_count)),
                    );
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(m.box_rect[0].to_bits(), m.box_rect[1].to_bits()),
                    );
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(m.box_rect[2].to_bits(), m.box_rect[3].to_bits()),
                    );
                    mix_u64(&mut h1, &mut h2, u64::from(m.angle.to_bits()));
                    mix_u64(&mut h1, &mut h2, m.state_hash);
                    let count = usize::from(m.stop_count).min(MAX_MASK_STOPS);
                    for &[t, a] in &m.stops[..count] {
                        mix_u64(&mut h1, &mut h2, pack_u32(t.to_bits(), a.to_bits()));
                    }
                }
            }
            if !layers.pending_scroll_fade_blurs.is_empty() {
                mix_u64(&mut h1, &mut h2, 0x5346_4231);
                mix_u64(
                    &mut h1,
                    &mut h2,
                    layers.pending_scroll_fade_blurs.len() as u64,
                );
                for sfb in &layers.pending_scroll_fade_blurs {
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(sfb.layer_instance, sfb.exempt_ranges.len() as u32),
                    );
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(sfb.clip_rect[0].to_bits(), sfb.clip_rect[1].to_bits()),
                    );
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(sfb.clip_rect[2].to_bits(), sfb.clip_rect[3].to_bits()),
                    );
                    for e in sfb.edges {
                        mix_u64(
                            &mut h1,
                            &mut h2,
                            pack_u32(e.strip_width_px.to_bits(), e.sigma_edge_px.to_bits()),
                        );
                    }
                    for ex in &sfb.exempt_ranges {
                        mix_u64(&mut h1, &mut h2, pack_u32(ex.start, ex.end));
                        mix_u64(&mut h1, &mut h2, u64::from(ex.edge_mask));
                    }
                    mix_u64(&mut h1, &mut h2, sfb.state_hash);
                }
                mix_u64(&mut h1, &mut h2, layers.atlas_content_gen);
                mix_u64(&mut h1, &mut h2, layers.image_content_gen);
                mix_u64(
                    &mut h1,
                    &mut h2,
                    pack_u32(self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()),
                );
                mix_u64(&mut h1, &mut h2, fx.map_or(0, |fx| fx.slabs.generation()));
            }
            if let Some(fx) = fx && !fx.tiled.active.is_empty() {
                mix_u64(&mut h1, &mut h2, 0x5449_4c45);
                mix_u64(&mut h1, &mut h2, fx.tiled.active.len() as u64);
                mix_u64(&mut h1, &mut h2, fx.slabs.generation());
                for al in &fx.tiled.active {
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(al.layer_index as u32, al.tiles.len() as u32),
                    );
                    mix_u64(&mut h1, &mut h2, al.node);
                    mix_u64(&mut h1, &mut h2, al.sig);
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(al.tile_size, u32::from(al.complete)),
                    );
                    mix_u64(
                        &mut h1,
                        &mut h2,
                        pack_u32(al.layer_size[0], al.layer_size[1]),
                    );
                    for tile in &al.tiles {
                        mix_u64(&mut h1, &mut h2, pack_u32(tile.key.col, tile.key.row));
                        mix_u64(
                            &mut h1,
                            &mut h2,
                            pack_u32(tile.rect[0].to_bits(), tile.rect[1].to_bits()),
                        );
                        mix_u64(
                            &mut h1,
                            &mut h2,
                            pack_u32(tile.rect[2].to_bits(), tile.rect[3].to_bits()),
                        );
                        mix_u64(&mut h1, &mut h2, tile.target.identity);
                        mix_u64(&mut h1, &mut h2, u64::from(tile.target.slab_slot.index()));
                    }
                }
            }
            mix_u64(&mut h1, &mut h2, lost_gen);
            mix_u64(
                &mut h1,
                &mut h2,
                self.host_hooks.as_ref().map_or(0, |h| h.error_gen()),
            );
        }
        PlanGuard {
            instance_len,
            viewport,
            format: self.format,
            cache_budget: self.layers.cache_budget,
            extra_len: self.extra.len().min(u32::MAX as usize) as u32,
            breaker_and_blend,
            layer_and_uber,
            bindings: self.layers.binding_generation(),
            surface_count,
            surface_hash: [h1, h2],
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(super) trait LayersScanSuperFxExt {
    fn layer_plan_guard_with_lost(&self, p0: usize, p1: (u32, u32), p2: u64) -> PlanGuard;
}

impl LayersScanPrivFxExt for crate::Renderer {

    #[inline(never)]
    fn scan_layer_instance_impl(
        &mut self,
        index: usize,
        i: &Instance,
        viewport: (u32, u32),
        record_top_scopes: bool,
    ) {
        if i.kind() == Some(Kind::Layer) {
            let core = &mut self.layers;
            let fx = core.fx.layers_or_init();
            let parent = fx.stack.last().copied();
            let parent_cached_hit = parent.is_some_and(|p| fx.plan[p].cached_hit);
            let opacity = super::policy::sanitize_layer_opacity(i.fill[3]);
            let empty_clip = !(i.clip[2] > i.clip[0] && i.clip[3] > i.clip[1]);
            let planned = match parent.map(|p| fx.plan[p].planned) {
                _ if opacity == 0.0 || empty_clip => Planned::Hidden,
                Some(Planned::Hidden) => Planned::Hidden,
                Some(Planned::Covered) => Planned::Covered,
                _ if parent_cached_hit => Planned::Covered,
                _ => Planned::Inline,
            };
            // Bound storage by the ancestor's required input, including filter support.
            // Keep the actual clip separate so rounded corners never move.
            let limit = parent.map_or(NO_CLIP, |p| {
                let p = &fx.plan[p];
                let eff = [
                    p.clip[0].max(p.limit[0]),
                    p.clip[1].max(p.limit[1]),
                    p.clip[2].min(p.limit[2]),
                    p.clip[3].min(p.limit[3]),
                ];
                if !(eff[2] > eff[0] && eff[3] > eff[1]) {
                    return [0.0; 4];
                }
                let grow = (3.0 * p.blur).ceil()
                    + p.motion_blur_reach[0].max(p.motion_blur_reach[1]).ceil();
                let [dsl, dst, dsr, dsb] = p.drop_shadow_reach.map(f32::ceil);
                let [rel, ret, rer, reb] = p.render_effect_reach.map(f32::ceil);
                [
                    eff[0] - grow - dsr - rer,
                    eff[1] - grow - dsb - reb,
                    eff[2] + grow + dsl + rel,
                    eff[3] + grow + dst + ret,
                ]
            });
            let blur = layer_blur::sigma(i.params[2]);
            let cache =
                (i.params[3] == 1.0).then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
            let cached_hit =
                cache.is_some_and(|key| fx.retained.iter().any(|t| t.cache == Some(key)));
            let shader = (i.params[3] == LAYER_SHADER_PARAM)
                .then(|| {
                    core.pending_shaders
                        .binary_search_by_key(&(index as u32), |s| s.layer_instance)
                        .ok()
                })
                .flatten();
            let mask = (i.params[3] == LAYER_MASK_PARAM)
                .then(|| {
                    core.pending_masks
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let motion_blur = (i.params[3] == LAYER_MOTION_BLUR_PARAM)
                .then(|| {
                    core.pending_motion_blurs
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let scroll_fade_blur = (i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM)
                .then(|| {
                    core.pending_scroll_fade_blurs
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let drop_shadow = (i.params[3] == LAYER_DROP_SHADOW_PARAM)
                .then(|| {
                    core.pending_drop_shadows
                        .binary_search_by_key(&(index as u32), |d| d.layer_instance)
                        .ok()
                })
                .flatten();
            let render_effect = (i.params[3] == LAYER_RENDER_EFFECT_PARAM)
                .then(|| {
                    core.pending_render_effects
                        .binary_search_by_key(&(index as u32), |d| d.layer_instance)
                        .ok()
                })
                .flatten();
            let motion_blur_reach = motion_blur
                .and_then(|idx| core.pending_motion_blurs.get(idx))
                .map_or([0.0; 2], |d| d.reach_px);
            let drop_shadow_reach = drop_shadow
                .and_then(|idx| core.pending_drop_shadows.get(idx))
                .map_or([0.0; 4], |d| d.reach_px);
            let render_effect_reach = render_effect
                .and_then(|idx| core.pending_render_effects.get(idx))
                .map_or([0.0; 4], |d| d.reach_px);
            let turn = i.layer_transform();
            let planned = if turn.is_some_and(LayerTransform::is_singular) {
                Planned::Hidden
            } else {
                planned
            };
            let parent_free = parent.is_some_and(|p| fx.plan[p].free);
            let free = turn.is_some() || parent_free;
            let frame = if free {
                // A cached layer's raster outlives its outer clip and viewport, so bound
                // free descendants by its full sealed rect rather than the visible frame.
                let outer = match parent {
                    Some(p) if fx.plan[p].cache.is_some() => fx.plan[p].edges,
                    Some(p) if parent_free => fx.plan[p].frame,
                    _ => match fx.stack.iter().rev().find(|&&p| fx.plan[p].cache.is_some()) {
                        Some(&p) => fx.plan[p].edges,
                        None => {
                            let support = parent.map_or(0.0, |p| fx.plan[p].support);
                            [-support, -support, viewport.0 as f32 + support, viewport.1 as f32 + support]
                        }
                    },
                };
                let shown = [
                    outer[0].max(i.clip[0]),
                    outer[1].max(i.clip[1]),
                    outer[2].min(i.clip[2]),
                    outer[3].min(i.clip[3]),
                ];
                if !(shown[2] > shown[0] && shown[3] > shown[1]) {
                    [0.0; 4]
                } else if let Some(lt) = turn {
                    lt.inverse_bounds(shown).unwrap_or([0.0; 4])
                } else {
                    shown
                }
            } else {
                [0.0; 4]
            };
            let planned = if free && !(frame[2] > frame[0] && frame[3] > frame[1]) {
                Planned::Hidden
            } else {
                planned
            };
            let limit = if parent_free { NO_CLIP } else { limit };
            fx.stack.push(fx.plan.len());
            fx.plan.push(Layer {
                begin: index as u32,
                end: 0,
                parent,
                edges: [
                    i.rect[0],
                    i.rect[1],
                    i.rect[0] + i.rect[2],
                    i.rect[1] + i.rect[3],
                ],
                vis: [0.0; 4],
                clip: i.clip,
                limit,
                fade: i.fade,
                opacity,
                blend: i.layer_blend(),
                blend_mode: i.layer_blend_mode(),
                isolated: i.layer_isolated(),
                filter: i.layer_filter(),
                mips: i.layer_mips(),
                blur,
                blur_atlas: false,
                shader,
                mask,
                motion_blur,
                motion_blur_reach,
                scroll_fade_blur,
                drop_shadow,
                drop_shadow_reach,
                render_effect,
                render_effect_reach,
                fade_stops: i.layer_fade_stops(),
                support: parent.map_or(0.0, |p| fx.plan[p].support)
                    + (3.0 * blur).ceil()
                    + motion_blur_reach[0].max(motion_blur_reach[1]).ceil()
                    + drop_shadow_reach[0]
                        .max(drop_shadow_reach[1])
                        .max(drop_shadow_reach[2])
                        .max(drop_shadow_reach[3])
                        .ceil()
                    + render_effect_reach[0]
                        .max(render_effect_reach[1])
                        .max(render_effect_reach[2])
                        .max(render_effect_reach[3])
                        .ceil(),
                cache,
                cached_hit,
                planned,
                turn,
                free,
                hw_bilinear: i.is_affine_layer() && i.fill[0] == 1.0,
                frame,
                // A cached scope's `radii` name its node instead.
                hole: if cache.is_some() { [0.0; 4] } else { i.radii },
                inline_cutout: cutout::InlineCutout::None,
                dither: if blur > 0.0 { rune_paint::dither::LayerDither::Full } else { rune_paint::dither::LayerDither::None },
            });
        } else if i.kind() == Some(Kind::LayerEnd) {
            let core = &mut self.layers;
            let Some(fx) = core.fx.layers_mut() else {
                return;
            };
            let Some(at) = fx.stack.pop() else {
                return;
            }; // A stray end closes nothing.
            let l = &mut fx.plan[at];
            l.end = index as u32;
            if record_top_scopes && l.parent.is_none() {
                core.top_scopes.push((l.begin, l.end));
            }
            let grow = (3.0 * l.blur).ceil();
            let rx = l.motion_blur_reach[0].ceil();
            let ry = l.motion_blur_reach[1].ceil();
            let [dsl, dst, dsr, dsb] = l.drop_shadow_reach.map(f32::ceil);
            let [rel, ret, rer, reb] = l.render_effect_reach.map(f32::ceil);
            // Retain off-viewport sources that can contribute through this or an ancestor's
            // filter. Clipping to the destination viewport before filtering loses those taps.
            let e = l.render_effect.and_then(|idx| core.pending_render_effects.get(idx)).and_then(LayerRenderEffectDraw::tight_tile_edges).unwrap_or(l.edges);
            let raw_vis = if l.planned == Planned::Hidden {
                [0.0; 4]
            } else if l.free {
                if !(l.frame[2] > l.frame[0] && l.frame[3] > l.frame[1]) {
                    [0.0; 4]
                } else {
                    let clamped = [
                        (e[0] - grow - rel).max(l.frame[0] - grow - rer - rx - dsr),
                        (e[1] - grow - ret).max(l.frame[1] - grow - reb - ry - dsb),
                        (e[2] + grow + rer).min(l.frame[2] + grow + rel + rx + dsl),
                        (e[3] + grow + reb).min(l.frame[3] + grow + ret + ry + dst),
                    ];
                    let pad = super::plan::BUCKET as f32;
                    if clamped[2] > clamped[0]
                        && clamped[3] > clamped[1]
                        && grow == 0.0
                        && rx == 0.0
                        && ry == 0.0
                        && dsl == 0.0
                        && dst == 0.0
                        && dsr == 0.0
                        && dsb == 0.0
                        && rel == 0.0
                        && ret == 0.0
                        && rer == 0.0
                        && reb == 0.0
                        && e[0] >= -pad
                        && e[1] >= -pad
                        && e[2] <= viewport.0 as f32 + pad
                        && e[3] <= viewport.1 as f32 + pad
                    {
                        e
                    } else {
                        clamped
                    }
                }
            } else {
                let c = [
                    l.clip[0].max(l.limit[0]),
                    l.clip[1].max(l.limit[1]),
                    l.clip[2].min(l.limit[2]),
                    l.clip[3].min(l.limit[3]),
                ];
                if !(c[2] > c[0] && c[3] > c[1]) {
                    [0.0; 4]
                } else {
                    [
                        (e[0] - grow - rel).max(c[0] - grow - rer - rx - dsr).max(-l.support),
                        (e[1] - grow - ret).max(c[1] - grow - reb - ry - dsb).max(-l.support),
                        (e[2] + grow + rer)
                            .min(c[2] + grow + rel + rx + dsl)
                            .min(viewport.0 as f32 + l.support),
                        (e[3] + grow + reb)
                            .min(c[3] + grow + ret + ry + dst)
                            .min(viewport.1 as f32 + l.support),
                    ]
                }
            };
            let vis = if raw_vis[2] > raw_vis[0] && raw_vis[3] > raw_vis[1] {
                [
                    raw_vis[0].floor(),
                    raw_vis[1].floor(),
                    raw_vis[2].ceil(),
                    raw_vis[3].ceil(),
                ]
            } else {
                [0.0; 4]
            };
            l.vis = vis;
            if vis[2] <= vis[0] || vis[3] <= vis[1] {
                l.planned = Planned::Hidden;
            }
            if l.cache.is_some() {
                l.edges = if e[2] > e[0] && e[3] > e[1] {
                    [e[0].floor(), e[1].floor(), e[2].ceil(), e[3].ceil()]
                } else {
                    [0.0; 4]
                };
            } else {
                l.edges = vis;
            }
            let mut edges = if l.planned == Planned::Hidden {
                [0.0; 4]
            } else {
                match l.turn {
                    Some(lt) if l.edges[2] > l.edges[0] && l.edges[3] > l.edges[1] => {
                        lt.forward_bounds(l.edges)
                    }
                    _ => l.edges,
                }
            };
            if edges[2] > edges[0]
                && edges[3] > edges[1]
                && (rx > 0.0 || ry > 0.0 || dsl > 0.0 || dst > 0.0 || dsr > 0.0 || dsb > 0.0)
            {
                edges = [
                    edges[0] - rx - dsl,
                    edges[1] - ry - dst,
                    edges[2] + rx + dsr,
                    edges[3] + ry + dsb,
                ];
            }
            let child_dither = if l.planned == Planned::Hidden { rune_paint::dither::LayerDither::None } else { l.dither };
            if let Some(parent) = l.parent {
                fx.plan[parent].dither = fx.plan[parent].dither.union(child_dither);
                if fx.plan[parent].cache.is_none() {
                    union(&mut fx.plan[parent].edges, edges);
                }
            }
        } else if let Some(fx) = self.layers.fx.layers_mut()
            && let Some(&at) = fx.stack.last()
        {
            fx.plan[at].dither = fx.plan[at].dither.union(rune_paint::dither::LayerDither::of_instance(i));
            if fx.plan[at].cache.is_some() {
                return;
            }
            let (x0, y0, x1, y1) = i.layer_bounds_non_scope();
            union(&mut fx.plan[at].edges, [x0, y0, x1, y1]);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersScanPrivFxExt {
    fn scan_layer_instance_impl(&mut self, p0: usize, p1: &Instance, p2: (u32, u32), p3: bool);
}
