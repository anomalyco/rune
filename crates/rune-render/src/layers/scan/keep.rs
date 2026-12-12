//! Unchanged layer-plan reuse validation (`Renderer::can_keep_unchanged_layers`).

use super::*;

impl Renderer {
    fn all_active_formats_satisfy(
        &self,
        mut check: impl FnMut(wgpu::TextureFormat) -> bool,
    ) -> bool {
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
        let [vw_bits, vh_bits] = [(viewport.0 as f32).to_bits(), (viewport.1 as f32).to_bits()];
        let srgb_bits = (self.srgb_blend as u8 as f32).to_bits();
        let stops_valid = |t: &Target, stops: Option<[f32; 2]>| match stops {
            None => t.composite_globals_state == CompositeGlobalsState::Main,
            Some(s) => {
                t.composite_globals_state == CompositeGlobalsState::Custom
                    && t.composite_globals.as_ref().is_some_and(|(_, c)| {
                        *c != [u32::MAX; 8]
                            && [c[0], c[1], c[4], c[6], c[7]]
                                == [vw_bits, vh_bits, srgb_bits, s[0].to_bits(), s[1].to_bits()]
                    })
            }
        };
        let mut any_target = false;
        let mut tiled_count = 0usize;
        let mut sfb_count = 0usize;
        for (i, l) in layers.plan.iter().enumerate() {
            if l.shader.is_some()
                || l.motion_blur.is_some()
                || l.drop_shadow.is_some()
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
                    if l.fade_stops.is_some()
                        || !cutout_cache.is_confirmed_for(ctx)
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
                    if l.fade_stops.is_some() || !self.can_keep_blur_atlas_layer(i) {
                        return false;
                    }
                    any_target = true;
                }
                Disposition::Tiled { .. } => {
                    if l.mask.is_some() || l.scroll_fade_blur.is_some() || l.fade_stops.is_some() {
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
                                && layers
                                    .slabs
                                    .quad_is_confirmed(tile.target.slab_slot.index(), ctx)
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
                    if l.mask.is_some() || l.fade_stops.is_some() || draw.layer_instance != l.begin
                    {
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
                        t.cache == Some(key)
                            && stops_valid(t, l.fade_stops)
                            && layers.slabs.quad_has_bytes(t.slab_slot.index())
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
                            && stops_valid(t, l.fade_stops)
                            && layers.slabs.projection_has_bytes(slot)
                            && layers.slabs.quad_has_bytes(slot)
                            && (l.blur == 0.0
                                || (t
                                    .blur
                                    .as_ref()
                                    .is_some_and(|bl| layers.blur_pool.ready_for(bl))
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
}
