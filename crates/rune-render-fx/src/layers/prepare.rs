//! Prepare the layer plan, commit its target moves, and paint the planned layers.

mod cold;

use super::drop_shadow::gpu::LayersDropShadowGpuLayerFxExt as _;
use super::fx_ext::{
    LayersBindingsRebindFxExt as _, LayersBlurAtlasGpuFxExt as _, LayersBlurAtlasPlanFxExt as _,
    LayersBlurAtlasRebindFxExt as _, LayersCutoutFxExt as _, LayersDescriptorFxExt as _,
    LayersDropShadowGpuFxExt as _, LayersMaskFxExt as _,
    LayersMotionBlurGpuFxExt as _, LayersScanFxExt as _, LayersScanKeepFxExt as _,
    LayersScanReuseFxExt as _, LayersScrollFadeBlurGpuFxExt as _, LayersTilesGpuFxExt as _,
};
use super::*;

impl LayersPrepareFxExt for crate::Renderer {
    /// Entry point from `Renderer::prepare` for the entire per-frame layer scan/keep/reuse/sync
    /// block, dispatched through `LAYER_EFFECTS_HOOK` so plain flat frames never root `layers/**`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn prepare_frame_layers(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        atlas: &mut dyn GlyphAtlas,
        layers_touched: bool,
        same_layer_structure: bool,
        first_changed: Option<usize>,
        atlas_changed: bool,
        bindings_before: u64,
    ) {
        if let Some(h) = super::hooks::get() {
            (h.prepare_frame_layers)(
                self,
                device,
                queue,
                instances,
                viewport,
                staging,
                atlas,
                layers_touched,
                same_layer_structure,
                first_changed,
                atlas_changed,
                bindings_before,
            );
        } else {
            debug_assert!(
                !self.uploads.has_layers
                    && self.layers.plan_is_empty()
                    && self.layers.blur_cohort.is_empty(),
                "Kind::Layer instances prepared without LAYER_EFFECTS_HOOK registered"
            );
            self.layers.viewport = viewport;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_frame_layers_impl(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        instances: &[Instance],
        viewport: (u32, u32),
        staging: &rune_staging::Staging,
        atlas: &mut dyn GlyphAtlas,
        layers_touched: bool,
        same_layer_structure: bool,
        first_changed: Option<usize>,
        atlas_changed: bool,
        bindings_before: u64,
    ) {
        let has_layers = self.uploads.has_layers;
        let no_stale_img_cache = !self.layers.fx.layers_ref().is_some_and(|fx| fx.has_invalidated_image_cache)
            && !encode::shader_in_place::has_stale_stand_in(self);
        let layers_kept = no_stale_img_cache && ((self.uploads.patched
            && self.cycle_leaves_layers()
            && self.can_keep_blur_atlas_pages_on_loop(staging))
            || (has_layers
                && if !layers_touched {
                    self.can_keep_unchanged_layers(instances.len(), viewport, staging)
                        || (same_layer_structure
                            && self.layers.viewport != viewport
                            && self.try_keep_inline_only_layers(instances, viewport, staging, instances.len()))
                } else {
                    same_layer_structure
                        && self.try_keep_touched_layers(
                            instances,
                            viewport,
                            staging,
                            first_changed.unwrap_or(0),
                        )
                }));
        if !layers_kept {
            let scoped = has_layers && same_layer_structure;
            self.prepare_layers_inner_impl(
                device,
                queue,
                if has_layers { instances } else { &[] },
                viewport,
                scoped,
            );
        } else {
            self.tick_retained_age_and_expire_spares(device);
            self.tick_drop_shadow_idle();
            if atlas_changed || self.layers.binding_generation() != bindings_before {
                self.refresh_layer_bindings_impl(device);
            }
            #[cfg(feature = "media")]
            if self.surfaces.is_some() {
                self.position_layer_surfaces(queue);
            }
            self.sync_kept_layer_reuse(instances, staging);
            encode::shader_in_place::refresh_shader_seen(self, instances, viewport);
        }
        self.sync_resident_caches(atlas.resident_caches_mut());
        self.sync_resident_cache_tiles(atlas.resident_cache_tiles_mut());
    }

    #[cfg(any(test, feature = "test-hooks"))]
    fn prepare_layers(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance], viewport: (u32, u32)) {
        if super::hooks::shader_effects().is_none()
            && (instances.iter().any(|i| i.kind() == Some(Kind::Layer))
                || !self.layers.plan_is_empty()
                || !self.layers.blur_cohort.is_empty())
        {
            super::hooks::register_layer_effects();
        }
        self.prepare_layers_inner(device, queue, instances, viewport, false);
    }

    #[inline]
    fn prepare_layers_inner(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance], viewport: (u32, u32), scoped_scan: bool) {
        if let Some(h) = super::hooks::get() {
            if super::hooks::shader_effects().is_none()
                && (!self.layers.blur_cohort.is_empty()
                    || instances.iter().any(super::scan::instance_needs_layer_shaders))
            {
                super::hooks::register_layer_shader_effects();
            }
            (h.prepare_layers_inner)(self, device, queue, instances, viewport, scoped_scan);
        } else {
            self.layers.viewport = viewport;
        }
    }

    fn prepare_layers_inner_impl(&mut self, device: &rune_gpu::Device, queue: &rune_gpu::Queue, instances: &[Instance], viewport: (u32, u32), scoped_scan: bool) {
        self.layers.viewport = viewport;
        #[cfg(not(any(test, feature = "test-hooks")))]
        if self.layers.fx.is_none()
            && self.layers.blur_cohort.is_empty()
            && !self.breakers.checking()
            && !instances.iter().any(|i| i.kind() == Some(Kind::Layer))
        {
            self.layers.plan.clear();
            self.layers.top_scopes.clear();
            self.layers.hazards.clear();
            if let Some(cache) = &mut self.layers.element_shaders {
                #[cfg(target_arch = "wasm32")]
                let _ = cache.poll_checks();
                #[cfg(not(target_arch = "wasm32"))]
                let _ = cache.poll_worker(&mut self.element_shader_worker);
            }
            let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
            if let Some(next) = step_budget_sync(&mut self.layers.budget_sync, self.layers.cache_budget, bpp) {
                self.layers.cache_budget = next;
            }
            self.sync_layers_and_staging_gauges();
            return;
        }
        let staging = self.uploads.staging(device, queue);
        let had_top_scopes = scoped_scan && self.layers.top_scopes_for(instances.len()).is_some();
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        let spare_policy = self.layers.spare_policy;
        let spare_cap = spare_policy.max_bytes_for_bpp(bpp);
        let max_targets = spare_policy.max_targets;
        let fx = self.layers.fx.layers_or_init();
        #[cfg(any(test, feature = "test-hooks"))]
        {
            fx.peak = 0;
            fx.prepares += 1;
        }
        let before = fx.plan.len();
        super::filter::retain_cached_targets(fx);
        self.layers.frame_seq = fx.tiled.park_active_to_retained_at(self.layers.frame_seq);
        let had_stale_img = fx.resolve_invalidated_image_caches(instances, spare_cap, max_targets);
        let use_scoped = had_top_scopes && !had_stale_img;
        fx.plan.clear();
        fx.stack.clear();
        self.layers.plan.clear();
        if !self.layers.pending_shaders.is_sorted_by_key(|s| s.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_shaders, |a, b| a.layer_instance < b.layer_instance); }
        if !self.layers.pending_masks.is_sorted_by_key(|m| m.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_masks, |a, b| a.layer_instance < b.layer_instance); }
        if !self.layers.pending_motion_blurs.is_sorted_by_key(|m| m.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_motion_blurs, |a, b| a.layer_instance < b.layer_instance); }
        if !self.layers.pending_scroll_fade_blurs.is_sorted_by_key(|m| m.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_scroll_fade_blurs, |a, b| a.layer_instance < b.layer_instance); }
        if !self.layers.pending_drop_shadows.is_sorted_by_key(|m| m.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_drop_shadows, |a, b| a.layer_instance < b.layer_instance); }
        if !self.layers.pending_render_effects.is_sorted_by_key(|m| m.layer_instance) { rune_core::sort::small_sort_unstable_by(&mut self.layers.pending_render_effects, |a, b| a.layer_instance < b.layer_instance); }
        if use_scoped {
            #[cfg(any(test, feature = "test-hooks"))]
            { self.layers.fx.layers_mut().unwrap().scoped_scans += 1; }
            for s in 0..self.layers.top_scopes.len() {
                let (begin, end) = self.layers.top_scopes[s];
                for index in begin as usize..=(end as usize).min(instances.len().saturating_sub(1)) {
                    self.scan_layer_instance_inner(index, &instances[index], viewport, false);
                }
            }
        } else {
            self.layers.top_scopes.clear();
            for (index, i) in instances.iter().enumerate() { self.scan_layer_instance_inner(index, i, viewport, true); }
        }
        let had_unclosed = {
            let fx = self.layers.fx.layers_mut().unwrap();
            let had = !fx.stack.is_empty();
            debug_assert!(!use_scoped || !had, "scoped layer scan encountered unclosed layer");
            hide_unclosed(&mut fx.plan, &mut fx.stack, instances.len());
            had
        };
        if super::hooks::shader_effects().is_some() {
            self.detect_inline_cutouts(instances);
        } else {
            self.layers.fx.layers_mut().unwrap().inline_cutouts.clear();
        }
        let (isolate, shader_waiting_isolation) = cold::check_layer_features(self, device);
        if isolate {
            self.detect_inline_erases(device, instances);
        }
        if !self.layers.fx.layers_ref().unwrap().inline_cutouts.is_empty() {
            super::hooks::ensure_inline_cutout_pipelines(self, device);
        }
        if let Some(next) = step_budget_sync(&mut self.layers.budget_sync, self.layers.cache_budget, bpp) {
            self.layers.cache_budget = next;
        }
        let cache_budget = self.layers.cache_budget;
        let plan_empty = {
            let fx = self.layers.fx.layers_mut().unwrap();
            while fx.targets.len() > fx.plan.len() {
                if let Some(t) = fx.targets.pop().flatten() {
                    fx.park(t, spare_cap, max_targets);
                }
            }
            fx.targets.resize_with(fx.plan.len(), || None);
            if !fx.plan.is_empty()
                || !fx.retained.is_empty()
                || !fx.tiled.retained.is_empty()
                || !fx.spare.is_empty()
            {
                fx.frame_stamp += 1;
            }
            fx.plan.is_empty()
        };
        let max_dim = self.max_texture_dim.min(MAX_CACHE_DIM);
        if plan_empty && self.layers.blur_cohort.is_empty() {
            cold::release_empty_plan_targets(self, cache_budget);
        } else {
            let (tiled_plan, reserved_targets) = cold::plan_tiled_and_over_budget(self, isolate, max_dim, bpp, spare_cap, max_targets);
            let mono_budget = self.layers.cache_budget.saturating_sub(tiled_plan.reserved_bytes);
            let mono_targets = MAX_RETAINED_TARGETS.saturating_sub(reserved_targets);
            let blur_atlas_plan = self.plan_blur_atlas(isolate);
            let (atlas_primary, atlas_work) = blur_atlas_plan.scratch_needs();
            let has_own_target_blur = {
                let fx = self.layers.fx.layers_mut().unwrap();
                if blur_atlas_plan.is_empty() && fx.blur_atlas.has_targets() {
                    fx.blur_atlas.release_targets();
                }
                // One disposition per layer, and every change to the target pools it needs, decided on
                // the pools as they are: `commit` then carries the moves out and `paint_layers` draws them.
                let pools = Pools { slots: &fx.targets, retained: &fx.retained, spare: &fx.spare, bpp };
                fx.planner.decide_with_target_cap(
                    &fx.plan,
                    &pools,
                    mono_budget,
                    mono_targets,
                    spare_policy,
                    isolate,
                    max_dim,
                    self.max_texture_dim,
                );
                // Release shared blur scratch before committing new targets when no layer needs scratch
                // this frame (including Small-sigma-only frames) so peak residency stays tight.
                let has_own = fx.plan.iter().enumerate().any(|(i, l)| {
                    (l.blur > 0.0 || l.render_effect.is_some())
                        && matches!(fx.planner.dispositions.get(i), Some(Disposition::Render { .. }))
                });
                if atlas_primary.is_none() && !has_own {
                    fx.release_blur_pool();
                }
                has_own
            };
            self.commit(device);
            self.update_layer_render_reuse(instances, &staging);
            self.paint_layers(device, &staging, atlas_primary, atlas_work);
            encode::opaque::refresh_monolithic_opaque_rects(self, instances);
            self.prepare_blur_atlas(device, &staging, instances, blur_atlas_plan, has_own_target_blur);
            self.upload_layer_masks(device, &staging);
            self.upload_inline_cutouts(device, &staging);
            self.upload_layer_motion_blurs(device, &staging);
            if self.layers.fx.layers_ref().is_some_and(|fx| fx.plan.iter().any(|l| l.fade_stops.is_some())) {
                cold::sync_fade_stop_globals(self, device, &staging);
            }
            self.prepare_scroll_fade_blurs(device, &staging, instances);
            self.prepare_drop_shadows(device, &staging, instances);
            crate::render_effect::prepare_layer_render_effects(self, device, &staging);
            cold::finish_tiled_and_trim(self, device, &staging, instances, tiled_plan, spare_cap, max_targets);
            self.rebind_stale_slab_targets(device);
            let ctx = self.descriptor_ctx(&staging);
            self.layers.fx.layers_mut().unwrap().slabs.flush_cached(&staging, ctx, &mut self.layers.descriptor_commit);
        }
        let _ = self.maybe_expire_aged_spares(device);
        let (slab_gen, plan_len) = {
            let core = &mut self.layers;
            let fx = core.fx.layers_mut().unwrap();
            for t in &mut fx.retained {
                t.clear_page_bindings();
            }
            for rt in &mut fx.tiled.retained {
                rt.target.clear_page_bindings();
            }
            // A frame whose layers fell gives back what a burst grew the plan's scratch to; a frame
            // that keeps its layers, or stays empty, leaves it alone.
            if fx.plan.len() < before {
                fx.planner.settle(fx.plan.len(), fx.retained.len(), fx.spare.len());
                core.page_bindings.settle(fx.plan.len());
                fx.tiled.shrink_scratch(fx.plan.len());
                let keep = core.top_scopes.len().max(32);
                if core.top_scopes.capacity() > keep * 4 { core.top_scopes.shrink_to(keep); }
            }
            (fx.slabs.generation(), fx.plan.len())
        };
        if plan_len > 0 { cold::rebind_layer_composites(self, device, slab_gen, plan_len); }
        if !self.layers.fx.layers_ref().unwrap().tiled.active.is_empty() {
            self.rebind_tiled_composites(device);
        }
        self.rebind_scroll_fade_blur_composites(device);
        self.rebind_blur_atlas_composites(device);
        let layer_fmt = self.layer_format();
        if self.layers.fx.layers_ref().is_some_and(|fx| {
            fx.targets.iter().any(Option::is_some)
                || !fx.tiled.active.is_empty()
                || fx.scroll_fade_blur.has_targets()
                || fx.blur_atlas.has_targets()
        }) {
            self.add_layer_target_format(device, layer_fmt);
            self.add_layer_format(device, self.format);
            for index in 0..self.extra.len() { self.add_layer_format(device, self.extra[index].0); }
        }
        #[cfg(feature = "media")]
        if self.layers.fx.layers_ref().is_some_and(|fx| fx.plan.iter().any(|l| l.blend == Blend::PlusLighter))
            && let Some(s) = &mut self.surfaces
        {
            s.add_plus_lighter(device, layer_fmt);
        }
        let fx_plan_empty = {
            let core = &mut self.layers;
            let fx = core.fx.layers_mut().unwrap();
            debug_assert!(fx.planner.dispositions.iter().zip(&fx.targets)
                .all(|(d, t)| t.is_some() == matches!(d, Disposition::Render { .. } | Disposition::Cached { .. })),
                "only Render and Cached layers hold a target");
            let pending_cache = fx.tiled.has_pending_renders() || fx.plan.iter().enumerate().any(|(i, _)| {
                matches!(fx.planner.dispositions.get(i), Some(Disposition::Render { cache: Some(_), .. }))
                    && fx.targets.get(i).is_some_and(Option::is_some)
            });
            fx.cache_render_pending.store(pending_cache, std::sync::atomic::Ordering::Relaxed);
            fx.record_pages(&mut core.page_bindings, instances);
            let pending = crate::layers_core::PendingEffectSlices {
                shaders: &core.pending_shaders,
                masks: &core.pending_masks,
                motion_blurs: &core.pending_motion_blurs,
                drop_shadows: &core.pending_drop_shadows,
                render_effects: &core.pending_render_effects,
                scroll_fade_blurs: &core.pending_scroll_fade_blurs,
            };
            fx.record_hazards(
                &mut core.hazards,
                core.viewport,
                core.element_shaders.as_ref(),
                &core.page_bindings,
                core.image_content_gen,
                pending,
                instances,
                shader_waiting_isolation,
            );
            super::sync_core_plan(&fx.plan, &mut core.plan);
            fx.plan.is_empty()
        };
        self.refresh_layer_bindings(device);
        #[cfg(feature = "media")]
        if before > 0 || !fx_plan_empty { self.position_layer_surfaces(queue); }
        let guard = if had_unclosed || fx_plan_empty {
            None
        } else {
            Some(self.layer_plan_guard(instances.len(), viewport))
        };
        self.layers.fx.layers_mut().unwrap().plan_guard = guard;
        encode::shader_in_place::refresh_shader_seen(self, instances, viewport);
        self.sync_layers_and_staging_gauges();
    }

    fn prepare_layer_shader_impl(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging, index: usize, shader_idx: usize, rect: [f32; 4]) {
        cold::prepare_layer_shader(self, device, staging, index, shader_idx, rect);
    }

    fn check_layer_shaders_impl(&mut self, device: &rune_gpu::Device) {
        cold::check_layer_shaders(self, device);
    }

    /// Pre-checks the lazy layer pipelines (`Isolation`, `PlusLighter`, `LayerBlur`) that
    /// `instances` require without acquiring a canvas texture or encoding a GPU frame.
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    #[inline]
    fn precheck_layer_features(&mut self, device: &rune_gpu::Device, instances: &[Instance]) {
        #[cfg(any(test, feature = "test-hooks"))]
        if super::hooks::shader_effects().is_none()
            && instances.iter().any(|i| i.kind() == Some(Kind::Layer))
        {
            super::hooks::register_layer_effects();
        }
        if let Some(h) = super::hooks::get() {
            (h.precheck_layer_features)(self, device, instances);
        } else {
            debug_assert!(
                !instances.iter().any(|i| i.kind() == Some(Kind::Layer)),
                "precheck_layer_features called with Kind::Layer without LAYER_EFFECTS_HOOK registered"
            );
        }
    }

    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    fn precheck_layer_features_impl(&mut self, device: &rune_gpu::Device, instances: &[Instance]) {
        let (isolation, plus_lighter, blur_wanted) = needed_layer_features(instances);
        let blur = blur_wanted && super::hooks::shader_effects().is_some();
        debug_assert!(!blur_wanted || blur, "blur layer prechecked without LAYER_SHADER_EFFECTS_HOOK registered");
        if !isolation && !plus_lighter && !blur && !self.breakers.checking() { return; }
        self.check_features_inner(device, |feature| match feature {
            breaker::Feature::Isolation => isolation,
            breaker::Feature::PlusLighter => plus_lighter,
            breaker::Feature::LayerBlur => blur,
        });
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersPrepareFxExt {
    fn prepare_frame_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: &rune_staging::Staging, p5: &mut dyn GlyphAtlas, p6: bool, p7: bool, p8: Option<usize>, p9: bool, p10: u64);
    fn prepare_frame_layers_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: &rune_staging::Staging, p5: &mut dyn GlyphAtlas, p6: bool, p7: bool, p8: Option<usize>, p9: bool, p10: u64);
    #[cfg(any(test, feature = "test-hooks"))]
    fn prepare_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32));
    fn prepare_layers_inner(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool);
    fn prepare_layers_inner_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_gpu::Queue, p2: &[Instance], p3: (u32, u32), p4: bool);
    fn prepare_layer_shader_impl(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: usize, p3: usize, p4: [f32; 4]);
    fn check_layer_shaders_impl(&mut self, p0: &rune_gpu::Device);
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    fn precheck_layer_features(&mut self, p0: &rune_gpu::Device, p1: &[Instance]);
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    fn precheck_layer_features_impl(&mut self, p0: &rune_gpu::Device, p1: &[Instance]);
}

impl LayersPreparePrivFxExt for crate::Renderer {

    /// Carries out the moves the plan decided, in its order: the one place a target changes pool.
    fn commit(&mut self, device: &rune_gpu::Device) {
        let Some(move_len) = self.layers.fx.layers_ref().map(|fx| fx.planner.moves.len()) else {
            return;
        };
        for i in 0..move_len {
            let mv = self.layers.fx.layers_ref().unwrap().planner.moves[i];
            match mv {
                Move::Park(slot) => {
                    let fx = self.layers.fx.layers_mut().unwrap();
                    // The plan's `Drop`s trim the spares; nothing trims here.
                    if let Some(mut t) = fx.targets[slot].take() {
                        fx.slabs.reset_slot(t.slab_slot.index());
                        t.recycle();
                        fx.spare.push(t);
                    }
                }
                Move::DropSlot(slot) => { self.layers.fx.layers_mut().unwrap().targets[slot] = None; }
                Move::Swap(a, b) => self.layers.fx.layers_mut().unwrap().targets.swap(a, b),
                Move::Set { slot, from } => {
                    let mut t = {
                        let fx = self.layers.fx.layers_mut().unwrap();
                        let preserve_cached_sync = matches!(from, Kept::Retained(_))
                            && matches!(
                                fx.planner.dispositions.get(slot),
                                Some(Disposition::Cached { .. })
                            );
                        let mut t = match from {
                            Kept::Retained(at) => fx.retained.swap_remove(at),
                            Kept::Spare(at) => {
                                let s = fx.spare.swap_remove(at);
                                fx.slabs.reset_slot(s.slab_slot.index());
                                crate::build_obs::emit_layer_target_allocated(
                                    [s.texture.width(), s.texture.height()],
                                    s.texture.format(),
                                    true,
                                );
                                s
                            }
                        };
                        if preserve_cached_sync {
                            t.clear_uncached_render_reuse();
                        } else {
                            t.opaque_rect = None;
                            t.invalidate_render_reuse();
                        }
                        t
                    };
                    // A target parked before the atlas or outline texture changed binds it now,
                    // once; a spare no layer takes again never makes a bind group at all.
                    self.rebind_if_stale(device, &mut t);
                    self.layers.fx.layers_mut().unwrap().targets[slot] = Some(t);
                }
                Move::Create { slot, size } => {
                    let mips = self.layers.fx.layers_ref().unwrap().plan[slot].mips;
                    let t = if !mips && encode::shader_in_place::shader_needs_no_target(self, slot) {
                        let mut t = self.make_target(device, [1, 1]);
                        t.stands_for = Some(size);
                        t
                    } else {
                        self.make_target_with_mips(device, size, mips)
                    };
                    self.layers.fx.layers_mut().unwrap().targets[slot] = Some(t);
                }
                Move::Unblur(slot) => {
                    if let Some(t) = self.layers.fx.layers_mut().unwrap().targets[slot].as_mut() {
                        if t.blur.take().is_some() { t.invalidate_render_reuse(); }
                    }
                }
                Move::Unshader(slot) => {
                    if let Some(t) = self.layers.fx.layers_mut().unwrap().targets[slot].as_mut() {
                        if t.shader.take().is_some() { t.invalidate_render_reuse(); }
                    }
                }
                Move::Drop(Kept::Retained(at)) => { self.layers.fx.layers_mut().unwrap().retained.swap_remove(at); }
                Move::Drop(Kept::Spare(at)) => { self.layers.fx.layers_mut().unwrap().spare.swap_remove(at); }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            self.layers.fx.layers_mut().unwrap().watch_peak();
        }
        // Upgrade any 1×1 stand-in whose slot is drawn into after all (for example, opacity
        // dropped below 1.0 or another layer claimed the slot).
        if element_shader::abi::IN_PLACE_ENABLED {
            let target_len = self.layers.fx.layers_ref().map_or(0, |fx| fx.targets.len());
            for slot in 0..target_len {
                let Some((size, mips)) = self.layers.fx.layers_ref().and_then(|fx| {
                    let size = fx.targets[slot].as_ref()?.stands_for?;
                    Some((size, fx.plan[slot].mips))
                }) else {
                    continue;
                };
                if !mips && encode::shader_in_place::shader_needs_no_target(self, slot) {
                    continue;
                }
                let t = self.make_target_with_mips(device, size, mips);
                if let Some(fx) = self.layers.fx.layers_mut() {
                    fx.targets[slot] = Some(t);
                    #[cfg(any(test, feature = "test-hooks"))]
                    fx.watch_peak();
                }
            }
        }
    }

    /// Draws what each layer's disposition says: its target's descriptor, its blur, and the quad
    /// that composites it.
    fn paint_layers(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        blur_atlas_primary: Option<[u32; 2]>,
        blur_atlas_work: Option<[u32; 2]>,
    ) {
        let ctx = self.descriptor_ctx(staging);
        let layer_fmt = self.layer_format();
        let srgb_blend = self.srgb_blend;
        let pending_re = &self.layers.pending_render_effects;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        let stamp = fx.frame_stamp;
        let plan_len = fx.plan.len();
        let cap_for = |sz: [u32; 2], existing: Option<[u32; 2]>| -> ([f32; 2], [u32; 2]) {
            let sz_area = u64::from(sz[0]).saturating_mul(u64::from(sz[1]));
            let cap = match existing {
                Some(have)
                    if have[0] >= sz[0]
                        && have[1] >= sz[1]
                        && u64::from(have[0]).saturating_mul(u64::from(have[1])) <= sz_area.saturating_mul(2) =>
                {
                    have
                }
                _ => sz,
            };
            ([sz[0] as f32, sz[1] as f32], cap)
        };
        let mut blur_primary: Option<([f32; 2], [u32; 2])> =
            blur_atlas_primary.map(|sz| cap_for(sz, fx.blur_pool.primary_extent()));
        let mut blur_work: Option<([f32; 2], [u32; 2])> =
            blur_atlas_work.map(|sz| cap_for(sz, fx.blur_pool.work_extent()));
        for index in 0..plan_len {
            let l = fx.plan[index];
            if l.blur <= 0.0 && l.render_effect.is_none() {
                continue;
            }
            let Disposition::Render { rect, .. } = fx.planner.dispositions[index] else {
                continue;
            };
            let Some(t) = fx.targets[index].as_ref() else {
                continue;
            };
            if t.skip_render {
                continue;
            }
            let size = [rect[2], rect[3]];
            let cap = [t.texture.width(), t.texture.height()];
            let merge = |slot: &mut Option<([f32; 2], [u32; 2])>, need: [f32; 2]| {
                *slot = Some(match *slot {
                    Some((n, c)) => ([n[0].max(need[0]), n[1].max(need[1])], [c[0].max(cap[0]), c[1].max(cap[1])]),
                    None => (need, cap),
                });
            };
            if l.blur > 0.0 {
                let sigma = l.blur.clamp(0.001, layer_blur::MAX_SIGMA);
                let reduced = layer_blur::reduced_extent(size, sigma);
                merge(&mut blur_primary, reduced);
                if reduced != size {
                    merge(&mut blur_work, reduced);
                }
            }
            if let Some(re_idx) = l.render_effect
                && let Some(draw) = pending_re.get(re_idx)
            {
                let sz = [rect[2].round().max(0.0) as u32, rect[3].round().max(0.0) as u32];
                let (np, nw) = crate::render_effect::scratch_needs_in_place(sz, &draw.effect, srgb_blend);
                let need = [sz[0] as f32, sz[1] as f32];
                if np || nw { merge(&mut blur_primary, need); }
                if nw { merge(&mut blur_work, need); }
            }
        }
        if let Some((primary_need, primary_cap)) = blur_primary {
            let (allocs, invalidated) = match fx.blur.as_ref() {
                Some(pipeline) => fx.blur_pool.prepare(device, pipeline, primary_need, primary_cap, blur_work),
                None => fx.blur_pool.prepare_for_format(device, layer_fmt, primary_need, primary_cap, blur_work),
            };
            fx.allocations += u64::from(allocs);
            if invalidated {
                fx.clear_stale_blur_pool_bindings();
            }
            #[cfg(any(test, feature = "test-hooks"))]
            fx.watch_peak();
        }
        for index in 0..plan_len {
            let (l, disp) = {
                let fx = self.layers.fx.layers_ref().unwrap();
                (fx.plan[index], fx.planner.dispositions[index])
            };
            match disp {
                Disposition::Skip | Disposition::Inline | Disposition::InlineCutout(_) | Disposition::InlineErase | Disposition::Tiled { .. } | Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. } => {}
                Disposition::Cached { rect, cache } => {
                    let mut drop_cache = false;
                    {
                        let fx = self.layers.fx.layers_mut().unwrap();
                        let t = fx.targets[index].as_mut().expect("a claimed cache has its target");
                        if t.image_invalidated {
                            t.cache = None;
                            t.clear_cached_images();
                            drop_cache = true;
                            fx.planner.dispositions[index] = Disposition::Cached { rect, cache: None };
                        } else {
                            t.cache = cache;
                            if cache.is_some() { t.last_used = stamp; }
                        }
                    }
                    if drop_cache && let Some(wake) = &self.frame_wake {
                        wake.notify();
                    }
                    self.write_layer_quad(index, rect, true, ctx);
                }
                Disposition::Render { rect, cache } => {
                    let (slot, skip_render) = {
                        let t = self.layers.fx.layers_mut().unwrap().targets[index].as_mut().expect("a rendering layer has its target");
                        t.image_invalidated = false;
                        t.cache = cache;
                        t.last_used = stamp;
                        t.content_size = [rect[2], rect[3]];
                        (t.slab_slot.index(), t.skip_render)
                    };
                    // A scratch the layer no longer wants was dropped by `Move::Unshader` /
                    // `Move::Unblur`, before any later layer's texture existed.
                    if let Some(shader_idx) = l.shader
                        && let Some(sh) = element_shader::hooks::get()
                    {
                        (sh.prepare_layer_shader)(self, device, staging, index, shader_idx, rect);
                    }
                    if !skip_render {
                        let fx = self.layers.fx.layers_mut().unwrap();
                        if l.blur > 0.0 {
                            let pipeline = fx.blur.as_ref().expect("prepared layer blur");
                            let pool = &fx.blur_pool;
                            let t = fx.targets[index].as_mut().expect("a rendering layer has its target");
                            if t.blur.is_none() {
                                t.blur = Some(pipeline.scratch(device, &t.texture, pool));
                            }
                            t.blur.as_mut().unwrap().prepare(
                                device, pipeline, staging, pool, [rect[2], rect[3]], l.blur, l.blend == Blend::PlusLighter,
                            );
                        }
                        fx.slabs.write_projection_cached(slot, rect, ctx, &mut self.layers.descriptor_commit);
                    }
                    self.write_layer_quad(index, rect, false, ctx);
                    // An in-place shader leaves its own offscreen target undrawn, so later frames
                    // must not reuse it if the layer stops qualifying.
                    if encode::shader_in_place::shader_draws_in_place(self, index)
                        && let Some(t) = self
                            .layers
                            .fx
                            .layers_mut()
                            .and_then(|fx| fx.targets.get_mut(index))
                            .and_then(Option::as_mut)
                    {
                        t.invalidate_render_reuse();
                    }
                }
            }
            #[cfg(any(test, feature = "test-hooks"))]
            self.layers.fx.layers_mut().unwrap().watch_peak();
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersPreparePrivFxExt {
    fn commit(&mut self, p0: &rune_gpu::Device);
    fn paint_layers(&mut self, p0: &rune_gpu::Device, p1: &rune_staging::Staging, p2: Option<[u32; 2]>, p3: Option<[u32; 2]>);
}
