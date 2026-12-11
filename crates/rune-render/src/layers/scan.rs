//! Layer scope scanning and unchanged-plan reuse guards for `Renderer::prepare_layers_inner`.

use std::num::NonZeroU8;

use super::*;

mod reuse;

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
    hash: (u64, u64),
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<LayerRenderSig>() <= 80);
    assert!(std::mem::size_of::<Option<LayerRenderSig>>() <= 80);
};

impl LayerRenderSig {
    const FORMAT_SRGB_MASK: u8 = 0x1E;

    #[inline]
    const fn format_and_srgb_bits(format: wgpu::TextureFormat, srgb_blend: bool) -> u8 {
        ((srgb_blend as u8) << 1) | (super::policy::layer_format_tag(format) << 2)
    }

    #[inline]
    const fn matches_format_and_srgb(self, format: wgpu::TextureFormat, srgb_blend: bool) -> bool {
        (self.flags.get() & Self::FORMAT_SRGB_MASK)
            == Self::format_and_srgb_bits(format, srgb_blend)
    }
}

/// Snapshot of renderer and stream inputs a layer `plan` was built against.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PlanGuard {
    pub instance_len: usize,
    viewport: (u32, u32),
    format: wgpu::TextureFormat,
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
        && (std::ptr::eq(a.spec.source(), b.spec.source())
            || a.spec.source() == b.spec.source())
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

impl Renderer {
    /// Syncs per-frame shader, mask, motion-blur, scroll-fade-blur, and backdrop-filter slices
    /// into `self.layers`, skipping any slice whose pending records already match.
    pub fn sync_effect_slices(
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
            self.set_backdrop_filters(backdrop_filters);
        }
    }

    pub fn layer_plan_guard(&self, instance_len: usize, viewport: (u32, u32)) -> PlanGuard {
        let lost_gen = self
            .uploads
            .staging
            .as_ref()
            .map_or(0, rune_staging::Staging::lost);
        self.layer_plan_guard_with_lost(instance_len, viewport, lost_gen)
    }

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
        let has_retained_effects = !layers.pending_masks.is_empty()
            || !layers.pending_scroll_fade_blurs.is_empty()
            || !layers.tiled.active.is_empty()
            || !layers.inline_cutouts.is_empty();
        if has_retained_effects {
            if !layers.pending_masks.is_empty() {
                mix_u64(&mut h1, &mut h2, 0x4d41_534b);
                mix_u64(&mut h1, &mut h2, layers.pending_masks.len() as u64);
                for m in &layers.pending_masks {
                    mix_u64(&mut h1, &mut h2, pack_u32(m.layer_instance, u32::from(m.stop_count)));
                    mix_u64(&mut h1, &mut h2, pack_u32(m.box_rect[0].to_bits(), m.box_rect[1].to_bits()));
                    mix_u64(&mut h1, &mut h2, pack_u32(m.box_rect[2].to_bits(), m.box_rect[3].to_bits()));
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
                mix_u64(&mut h1, &mut h2, layers.pending_scroll_fade_blurs.len() as u64);
                for sfb in &layers.pending_scroll_fade_blurs {
                    mix_u64(&mut h1, &mut h2, pack_u32(sfb.layer_instance, sfb.exempt_ranges.len() as u32));
                    mix_u64(&mut h1, &mut h2, pack_u32(sfb.clip_rect[0].to_bits(), sfb.clip_rect[1].to_bits()));
                    mix_u64(&mut h1, &mut h2, pack_u32(sfb.clip_rect[2].to_bits(), sfb.clip_rect[3].to_bits()));
                    for e in sfb.edges {
                        mix_u64(&mut h1, &mut h2, pack_u32(e.strip_width_px.to_bits(), e.sigma_edge_px.to_bits()));
                    }
                    for ex in &sfb.exempt_ranges {
                        mix_u64(&mut h1, &mut h2, pack_u32(ex.start, ex.end));
                        mix_u64(&mut h1, &mut h2, u64::from(ex.edge_mask));
                    }
                    mix_u64(&mut h1, &mut h2, sfb.state_hash);
                }
                mix_u64(&mut h1, &mut h2, layers.atlas_content_gen);
                mix_u64(&mut h1, &mut h2, layers.image_content_gen);
                mix_u64(&mut h1, &mut h2, pack_u32(self.fade_stops[0].to_bits(), self.fade_stops[1].to_bits()));
                mix_u64(&mut h1, &mut h2, layers.slabs.generation());
            }
            if !layers.tiled.active.is_empty() {
                mix_u64(&mut h1, &mut h2, 0x5449_4c45);
                mix_u64(&mut h1, &mut h2, layers.tiled.active.len() as u64);
                mix_u64(&mut h1, &mut h2, layers.slabs.generation());
                for al in &layers.tiled.active {
                    mix_u64(&mut h1, &mut h2, pack_u32(al.layer_index as u32, al.tiles.len() as u32));
                    mix_u64(&mut h1, &mut h2, al.node);
                    mix_u64(&mut h1, &mut h2, al.sig);
                    mix_u64(&mut h1, &mut h2, pack_u32(al.tile_size, u32::from(al.complete)));
                    mix_u64(&mut h1, &mut h2, pack_u32(al.layer_size[0], al.layer_size[1]));
                    for tile in &al.tiles {
                        mix_u64(&mut h1, &mut h2, pack_u32(tile.key.col, tile.key.row));
                        mix_u64(&mut h1, &mut h2, pack_u32(tile.rect[0].to_bits(), tile.rect[1].to_bits()));
                        mix_u64(&mut h1, &mut h2, pack_u32(tile.rect[2].to_bits(), tile.rect[3].to_bits()));
                        mix_u64(&mut h1, &mut h2, tile.target.identity);
                        mix_u64(&mut h1, &mut h2, u64::from(tile.target.slab_slot.index()));
                    }
                }
            }
            mix_u64(&mut h1, &mut h2, lost_gen);
            mix_u64(&mut h1, &mut h2, self.host_hooks.as_ref().map_or(0, |h| h.error_gen()));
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

    fn all_active_formats_satisfy(&self, mut check: impl FnMut(wgpu::TextureFormat) -> bool) -> bool {
        check(self.layer_format())
            && check(self.format)
            && self.extra.iter().all(|(f, _)| check(*f))
            && self.layers.explicit_formats.iter().all(|f| check(*f))
    }

    /// Returns `true` when the cached layer plan, targets, and pipelines remain valid for a
    /// same-length frame whose changed instances did not touch any layer scope.
    pub fn can_keep_unchanged_layers(
        &self,
        instance_len: usize,
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
    ) -> bool {
        let layers = &self.layers;
        let ctx = self.descriptor_ctx(staging);
        let has_retained_effects = !layers.pending_masks.is_empty()
            || !layers.pending_scroll_fade_blurs.is_empty()
            || !layers.tiled.active.is_empty()
            || !layers.inline_cutouts.is_empty();
        if layers.plan.is_empty()
            || layers.targets.len() != layers.plan.len()
            || layers.planner.dispositions.len() != layers.plan.len()
            || !layers.pending_shaders.is_empty()
            || !layers.pending_motion_blurs.is_empty()
            || !layers.pending_drop_shadows.is_empty()
            || !layers.pending_masks.is_sorted_by_key(|m| m.layer_instance)
            || !layers
                .pending_scroll_fade_blurs
                .is_sorted_by_key(|m| m.layer_instance)
            || (has_retained_effects && ctx.device_lost)
            || self.breakers.checking()
            || layers
                .element_shaders
                .as_ref()
                .is_some_and(element_shader::Cache::checking)
            || layers.has_pending_cache_renders()
            || layers.plan_guard
                != Some(self.layer_plan_guard_with_lost(instance_len, viewport, staging.lost()))
        {
            return false;
        }
        let any_plus_lighter = layers.plan.iter().any(|l| l.blend == Blend::PlusLighter);
        let mut any_target = false;
        let mut tiled_count = 0usize;
        let mut sfb_count = 0usize;
        for (i, l) in layers.plan.iter().enumerate() {
            if l.shader.is_some()
                || l.motion_blur.is_some()
                || l.drop_shadow.is_some()
                || l.fade_stops.is_some()
                || (l.mask.is_some() && l.scroll_fade_blur.is_some())
            {
                return false;
            }
            let disp = layers.planner.dispositions[i];
            match disp {
                Disposition::Skip | Disposition::Inline => continue,
                Disposition::InlineCutout(slot) => {
                    let Some(cutout_cache) = layers.cutout.as_ref() else {
                        return false;
                    };
                    if !cutout_cache.is_confirmed_for(ctx)
                        || layers
                            .inline_cutouts
                            .get(slot as usize)
                            .is_none_or(|d| d.layer_instance != l.begin)
                        || !self.all_active_formats_satisfy(|fmt| cutout_cache.get(fmt).is_some())
                    {
                        return false;
                    }
                    continue;
                }
                Disposition::Render { cache: Some(_), .. }
                | Disposition::Cached { cache: None, .. } => return false,
                Disposition::BlurAtlas { .. } => {
                    if !self.can_keep_blur_atlas_layer(i) {
                        return false;
                    }
                    any_target = true;
                }
                Disposition::Tiled { .. } => {
                    if l.mask.is_some() || l.scroll_fade_blur.is_some() {
                        return false;
                    }
                    let Some(al) = layers.tiled.get(i) else {
                        return false;
                    };
                    if !al.complete
                        || al.tiles.is_empty()
                        || l.cache != Some((al.node, al.sig))
                        || !al.tiles.iter().all(|tile| {
                            !tile.needs_render
                                && tile.target.cache == Some((al.node, al.sig))
                                && tile.target.binding == layers.bindings
                                && layers.slabs.quad_has_bytes(tile.target.slab_slot.index())
                                && layers.slabs.quad_is_confirmed(tile.target.slab_slot.index(), ctx)
                        })
                    {
                        return false;
                    }
                    tiled_count += 1;
                    any_target = true;
                }
                Disposition::ScrollFadeBlur { .. } => {
                    let Some(sfb_idx) = l.scroll_fade_blur else {
                        return false;
                    };
                    let Some(draw) = layers.pending_scroll_fade_blurs.get(sfb_idx) else {
                        return false;
                    };
                    if l.mask.is_some() || draw.layer_instance != l.begin {
                        return false;
                    }
                    let Some(active) = layers.scroll_fade_blur.get(i) else {
                        return false;
                    };
                    if !active.strips.iter().any(Option::is_some)
                        || active.exempt_ranges != draw.exempt_ranges
                        || !active.strips.iter().flatten().all(|st| {
                            st.skip_render
                                && st.src.binding == layers.bindings
                                && st.encoded.load(std::sync::atomic::Ordering::Acquire)
                                && layers
                                    .slabs
                                    .projection_is_confirmed(st.src.slab_slot.index(), ctx)
                                && st.descriptors_confirmed(ctx)
                        })
                    {
                        return false;
                    }
                    let Some(pipelines) = layers.scroll_fade_blur.pipelines.as_ref() else {
                        return false;
                    };
                    if pipelines.get_pass1(self.layer_format()).is_none()
                        || !self.all_active_formats_satisfy(|fmt| {
                            pipelines.get_pass2(fmt, l.blend_mode).is_some()
                                && pipelines.get_pass2(fmt, BlendMode::Normal).is_some()
                                && (!any_plus_lighter
                                    || pipelines.get_pass2(fmt, BlendMode::PlusLighter).is_some())
                        })
                    {
                        return false;
                    }
                    sfb_count += 1;
                    any_target = true;
                }
                Disposition::Cached {
                    cache: Some(key), ..
                } => {
                    if l.scroll_fade_blur.is_some() {
                        return false;
                    }
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| {
                        t.cache == Some(key) && layers.slabs.quad_has_bytes(t.slab_slot.index())
                    }) {
                        return false;
                    }
                }
                Disposition::Render { cache: None, .. } => {
                    if l.scroll_fade_blur.is_some() {
                        return false;
                    }
                    any_target = true;
                    if !layers.targets[i].as_ref().is_some_and(|t| {
                        let slot = t.slab_slot.index();
                        t.cache.is_none()
                            && t.shader.is_none()
                            && layers.slabs.projection_has_bytes(slot)
                            && layers.slabs.quad_has_bytes(slot)
                            && (l.blur == 0.0
                                || (t.blur.as_ref().is_some_and(|bl| layers.blur_pool.ready_for(bl))
                                    && layers.slabs.projection_is_confirmed(slot, ctx)))
                    }) {
                        return false;
                    }
                }
            }
            if let Some(mask_idx) = l.mask {
                let Some(mask_cache) = layers.mask.as_ref() else {
                    return false;
                };
                if !mask_cache.is_confirmed_for(ctx)
                    || layers
                        .pending_masks
                        .get(mask_idx)
                        .is_none_or(|m| m.layer_instance != l.begin)
                    || !self.all_active_formats_satisfy(|fmt| {
                        mask_cache.get(fmt, l.blend_mode).is_some()
                            && mask_cache.get(fmt, BlendMode::Normal).is_some()
                            && (!any_plus_lighter
                                || mask_cache.get(fmt, BlendMode::PlusLighter).is_some())
                    })
                {
                    return false;
                }
            }
            let uses_standard_composite =
                l.mask.is_none() && !matches!(disp, Disposition::ScrollFadeBlur { .. });
            if (l.blend == Blend::PlusLighter && layers.additive.is_none())
                || (l.blur > 0.0 && layers.blur.is_none())
                || (uses_standard_composite
                    && matches!(
                        l.turn,
                        Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))
                    )
                    && layers.affine.is_none())
                || (uses_standard_composite
                    && !l.blend_mode.is_normal()
                    && layers.blend_pipelines.is_empty())
            {
                return false;
            }
        }
        if tiled_count != layers.tiled.active.len()
            || sfb_count != layers.scroll_fade_blur.active.len()
        {
            return false;
        }
        if !any_target {
            return true;
        }
        let has_fmt = |f| layers.pipelines.iter().any(|(pf, _)| *pf == f);
        has_fmt(self.layer_format())
            && has_fmt(self.format)
            && self.extra.iter().all(|(f, _)| has_fmt(*f))
    }

    pub fn scan_layer_instance(
        &mut self,
        index: usize,
        i: &Instance,
        viewport: (u32, u32),
        record_top_scopes: bool,
    ) {
        if i.kind() == Some(Kind::Layer) {
            let parent = self.layers.stack.last().copied();
            let parent_cached_hit = parent.is_some_and(|p| self.layers.plan[p].cached_hit);
            let opacity = i.fill[3].clamp(0.0, 1.0);
            let empty_clip = !(i.clip[2] > i.clip[0] && i.clip[3] > i.clip[1]);
            let planned = match parent.map(|p| self.layers.plan[p].planned) {
                _ if opacity == 0.0 || empty_clip => Planned::Hidden,
                Some(Planned::Hidden) => Planned::Hidden,
                Some(Planned::Covered) => Planned::Covered,
                _ if parent_cached_hit => Planned::Covered,
                _ => Planned::Inline,
            };
            // Bound storage by the ancestor's required input, including filter support.
            // Keep the actual clip separate so rounded corners never move.
            let limit = parent.map_or(NO_CLIP, |p| {
                let p = &self.layers.plan[p];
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
                [eff[0] - grow - dsr, eff[1] - grow - dsb, eff[2] + grow + dsl, eff[3] + grow + dst]
            });
            let blur = layer_blur::sigma(i.params[2]);
            let cache =
                (i.params[3] == 1.0).then(|| (unpack_u64_f32(i.radii), unpack_u64_f32(i.uv)));
            let cached_hit =
                cache.is_some_and(|key| self.layers.retained.iter().any(|t| t.cache == Some(key)));
            let shader = (i.params[3] == LAYER_SHADER_PARAM)
                .then(|| {
                    self.layers
                        .pending_shaders
                        .binary_search_by_key(&(index as u32), |s| s.layer_instance)
                        .ok()
                })
                .flatten();
            let mask = (i.params[3] == LAYER_MASK_PARAM)
                .then(|| {
                    self.layers
                        .pending_masks
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let motion_blur = (i.params[3] == LAYER_MOTION_BLUR_PARAM)
                .then(|| {
                    self.layers
                        .pending_motion_blurs
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let scroll_fade_blur = (i.params[3] == LAYER_SCROLL_FADE_BLUR_PARAM)
                .then(|| {
                    self.layers
                        .pending_scroll_fade_blurs
                        .binary_search_by_key(&(index as u32), |m| m.layer_instance)
                        .ok()
                })
                .flatten();
            let drop_shadow = (i.params[3] == LAYER_DROP_SHADOW_PARAM)
                .then(|| {
                    self.layers
                        .pending_drop_shadows
                        .binary_search_by_key(&(index as u32), |d| d.layer_instance)
                        .ok()
                })
                .flatten();
            let motion_blur_reach = motion_blur
                .and_then(|idx| self.layers.pending_motion_blurs.get(idx))
                .map_or([0.0; 2], |d| d.reach_px);
            let drop_shadow_reach = drop_shadow
                .and_then(|idx| self.layers.pending_drop_shadows.get(idx))
                .map_or([0.0; 4], |d| d.reach_px);
            let turn = i.layer_transform();
            let planned = if turn.is_some_and(LayerTransform::is_singular) {
                Planned::Hidden
            } else {
                planned
            };
            let parent_free = parent.is_some_and(|p| self.layers.plan[p].free);
            let free = turn.is_some() || parent_free;
            let frame = if free {
                let outer = match parent {
                    Some(p) if parent_free => self.layers.plan[p].frame,
                    _ => {
                        let support = parent.map_or(0.0, |p| self.layers.plan[p].support);
                        [
                            -support,
                            -support,
                            viewport.0 as f32 + support,
                            viewport.1 as f32 + support,
                        ]
                    }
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
            self.layers.stack.push(self.layers.plan.len());
            self.layers.plan.push(Layer {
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
                blur,
                blur_atlas: false,
                shader,
                mask,
                motion_blur,
                motion_blur_reach,
                scroll_fade_blur,
                drop_shadow,
                drop_shadow_reach,
                fade_stops: i.layer_fade_stops(),
                support: parent.map_or(0.0, |p| self.layers.plan[p].support)
                    + (3.0 * blur).ceil()
                    + motion_blur_reach[0].max(motion_blur_reach[1]).ceil()
                    + drop_shadow_reach[0].max(drop_shadow_reach[1]).max(drop_shadow_reach[2]).max(drop_shadow_reach[3]).ceil(),
                cache,
                cached_hit,
                planned,
                turn,
                free, hw_bilinear: i.is_affine_layer() && i.fill[0] == 1.0,
                frame,
                // A cached scope's `radii` name its node instead.
                hole: if cache.is_some() { [0.0; 4] } else { i.radii },
                inline_cutout: cutout::InlineCutout::None,
            });
        } else if i.kind() == Some(Kind::LayerEnd) {
            let Some(at) = self.layers.stack.pop() else {
                return;
            }; // A stray end closes nothing.
            let l = &mut self.layers.plan[at];
            l.end = index as u32;
            if record_top_scopes && l.parent.is_none() {
                self.layers.top_scopes.push((l.begin, l.end));
            }
            let grow = (3.0 * l.blur).ceil();
            let rx = l.motion_blur_reach[0].ceil();
            let ry = l.motion_blur_reach[1].ceil();
            let [dsl, dst, dsr, dsb] = l.drop_shadow_reach.map(f32::ceil);
            // Retain off-viewport sources that can contribute through this or an ancestor's
            // filter. Clipping to the destination viewport before filtering loses those taps.
            let e = l.edges;
            let raw_vis = if l.planned == Planned::Hidden {
                [0.0; 4]
            } else if l.free {
                if !(l.frame[2] > l.frame[0] && l.frame[3] > l.frame[1]) {
                    [0.0; 4]
                } else {
                    let clamped = [
                        (e[0] - grow).max(l.frame[0] - grow - rx - dsr),
                        (e[1] - grow).max(l.frame[1] - grow - ry - dsb),
                        (e[2] + grow).min(l.frame[2] + grow + rx + dsl),
                        (e[3] + grow).min(l.frame[3] + grow + ry + dst),
                    ];
                    if clamped[2] > clamped[0] && clamped[3] > clamped[1]
                        && grow == 0.0 && rx == 0.0 && ry == 0.0 && dsl == 0.0 && dst == 0.0 && dsr == 0.0 && dsb == 0.0
                        && e[0] >= 0.0 && e[1] >= 0.0 && e[2] <= viewport.0 as f32 && e[3] <= viewport.1 as f32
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
                        (e[0] - grow).max(c[0] - grow - rx - dsr).max(-l.support),
                        (e[1] - grow).max(c[1] - grow - ry - dsb).max(-l.support),
                        (e[2] + grow)
                            .min(c[2] + grow + rx + dsl)
                            .min(viewport.0 as f32 + l.support),
                        (e[3] + grow)
                            .min(c[3] + grow + ry + dst)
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
            if edges[2] > edges[0] && edges[3] > edges[1] && (rx > 0.0 || ry > 0.0 || dsl > 0.0 || dst > 0.0 || dsr > 0.0 || dsb > 0.0) {
                edges = [edges[0] - rx - dsl, edges[1] - ry - dst, edges[2] + rx + dsr, edges[3] + ry + dsb];
            }
            if let Some(parent) = l.parent.filter(|&p| self.layers.plan[p].cache.is_none()) {
                union(&mut self.layers.plan[parent].edges, edges);
            }
        } else if let Some(&at) = self.layers.stack.last() {
            if self.layers.plan[at].cache.is_some() {
                return;
            }
            let (x0, y0, x1, y1) = i.layer_bounds_non_scope();
            union(&mut self.layers.plan[at].edges, [x0, y0, x1, y1]);
        }
    }
}
