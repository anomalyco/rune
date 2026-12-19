//! [`Renderer`] layer target rebinding after atlas, outline, or slab changes, and the per-page
//! image and secondary glyph bind group refresh against recorded `needed_*` pages.

use super::super::*;
use super::super::fx_ext::{
    LayersBlurAtlasRebindFxExt as _, LayersScrollFadeBlurGpuFxExt as _, LayersTilesGpuFxExt as _,
};
use super::{base_bind_group, drop_stale_slots, rebind_target};

impl LayersBindingsRebindFxExt for crate::Renderer {
    /// Makes every live target's bind groups again (a new atlas or outline texture), and starts a
    /// generation: the slots and retained caches bind it here, a parked target binds it when a
    /// layer takes it back, and a spare no layer takes again makes nothing.
    fn rebind_layers(&mut self, device: &rune_gpu::Device) {
        self.layers.bindings += 1;
        let generation = self.layers.bindings;
        let Some(layers) = self.layers.fx.layers_mut() else {
            return;
        };
        let slab_gen = layers.slabs.generation();
        let (layout, globals, spatial, outlines, atlas, stand_in, sampler, mip_sampler, slabs) = (
            &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &self.stand_in, &self.image_sampler, layers.mip_sampler.as_ref(), &layers.slabs,
        );
        for t in layers
            .targets
            .iter_mut()
            .flatten()
            .chain(&mut layers.retained)
            .chain(layers.tiled.all_targets_mut())
            .chain(layers.scroll_fade_blur.all_targets_mut())
        {
            rebind_target(device, layout, globals, spatial, outlines, atlas, stand_in, sampler, mip_sampler, slabs, t, generation, slab_gen);
            #[cfg(any(test, feature = "test-hooks"))]
            { layers.binds += 1; }
        }
        for page in &mut layers.blur_atlas.pages {
            page.capture.base = base_bind_group(
                device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                slabs.projection_binding(page.capture.slab_slot.index()),
            );
            page.capture.clear_bound_pages();
            page.capture.binding = generation;
            page.capture.slab_gen = slab_gen;
            for ts in page.tile_slots.iter_mut().flatten() {
                ts.base = base_bind_group(
                    device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                    slabs.projection_binding(ts.slab_slot.index()),
                );
                ts.clear_bound_images();
                ts.binding = generation;
                ts.slab_gen = slab_gen;
            }
        }
        layers.scroll_fade_blur.invalidate_render_reuse();
        layers.blur_atlas.invalidate_render_reuse();
        self.rebind_blur_atlas_composites(device);
        if let Some(layers) = self.layers.fx.layers_mut() {
            layers.forget_descriptors();
        }
    }

    /// Refreshes active layer composites (root, nested parent-slab, tiled, and scroll-fade-blur)
    /// after an out-of-frame atlas/outline shrink so a subsequent `layers_kept` or loop-only frame
    /// never draws a nested layer with a cleared `composite_parent` or stale texture binding.
    fn rebind_active_composites(&mut self, device: &rune_gpu::Device) {
        let Some((slab_gen, plan_len)) = self.layers.fx.layers_ref().map(|fx| (fx.slabs.generation(), fx.plan.len())) else {
            return;
        };
        for index in 0..plan_len {
            let Some((parent, fade_stops)) = self.layers.fx.layers_ref().and_then(|fx| {
                fx.targets.get(index).and_then(Option::as_ref)?;
                let l = &fx.plan[index];
                Some((l.parent, l.fade_stops.is_some()))
            }) else {
                continue;
            };
            let parent_key = self.layer_parent_key(parent);
            let fx = self.layers.fx.layers_mut().unwrap();
            let Some(t) = fx.targets.get(index).and_then(Option::as_ref) else { continue };
            let want_state = if fade_stops && t.composite_globals.is_some() {
                CompositeGlobalsState::Custom
            } else {
                CompositeGlobalsState::Main
            };
            if t.composite_parent == parent_key
                && (parent_key.is_none() || t.composite_slab_gen == slab_gen)
                && t.composite_globals_state == want_state
            {
                continue;
            }
            let parent_proj = parent_key
                .and_then(|(_, slot)| fx.slabs.projection_binding(slot))
                .or_else(|| {
                    (want_state == CompositeGlobalsState::Custom)
                        .then(|| (&*self.globals, self.globals.size() - slab::PROJ_BYTES))
                });
            let globals_buf = if want_state == CompositeGlobalsState::Custom {
                t.composite_globals.as_ref().map_or(&self.globals, |(b, _)| b)
            } else {
                &self.globals
            };
            let (composite, composite_mip0) = super::super::filter::composite_bind_groups(
                device, &self.bind_layout, globals_buf, &self.spatial_buf, self.uber.outlines(),
                &self.atlas, &t.texture, &self.image_sampler, fx.mip_sampler.as_ref(), parent_proj,
            );
            if let Some(t) = fx.targets.get_mut(index).and_then(Option::as_mut) {
                t.composite = composite;
                t.composite_mip0 = composite_mip0;
                t.composite_parent = parent_key;
                t.composite_slab_gen = slab_gen;
                t.composite_globals_state = want_state;
            }
        }
        if self.layers.fx.layers_ref().is_some_and(|fx| !fx.tiled.active.is_empty()) {
            self.rebind_tiled_composites(device);
        }
        self.rebind_scroll_fade_blur_composites(device);
        self.rebind_blur_atlas_composites(device);
    }

    /// Drops stale texture views held by warm spare layer targets after an atlas/outline shrink
    /// during `trim_unused`, without changing `t.binding` or `layers.binds`, so the old oversized
    /// texture is released immediately rather than pinned by parked spares.
    fn rebind_spare_targets_for_shrink(&mut self, device: &rune_gpu::Device) {
        let Some(layers) = self.layers.fx.layers_mut() else { return };
        let (layout, globals, spatial, outlines, atlas, stand_in, sampler, mip_sampler, slabs) = (
            &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &self.stand_in, &self.image_sampler, layers.mip_sampler.as_ref(), &layers.slabs,
        );
        for t in &mut layers.spare {
            t.base = base_bind_group(
                device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                slabs.projection_binding(t.slab_slot.index()),
            );
            let (composite, composite_mip0) = super::super::filter::composite_bind_groups(device, layout, globals, spatial, outlines, atlas, &t.texture, sampler, mip_sampler, None);
            t.composite = composite;
            t.composite_mip0 = composite_mip0;
            t.composite_parent = Some((0, 0));
            t.composite_globals_state = CompositeGlobalsState::Main;
            t.clear_bound_pages();
        }
    }

    /// Drops `LayerSlabs` once zero layer targets remain in any pool, or releases CPU upload
    /// scratch and shrinks oversized GPU slabs (4× hysteresis with 2× headroom), uploading
    /// surviving slab bytes and rebinding targets so the old slab buffers free immediately and
    /// an immediate `draw()` without another `prepare()` renders accurately.
    #[inline]
    fn trim_layer_slabs(&mut self) {
        if let Some(h) = super::super::hooks::get() {
            (h.trim_layer_slabs)(self);
        }
    }

    fn trim_layer_slabs_impl(&mut self) {
        if !self.layers.has_any_targets() {
            if let Some(fx) = self.layers.fx.layers_mut() {
                fx.slabs.clear();
            }
            return;
        }
        let Some(staging) = self.uploads.staging.clone() else {
            if let Some(fx) = self.layers.fx.layers_mut() {
                fx.slabs.shrink_scratch(None);
            }
            return;
        };
        let Some(device) = self.live_device_for_trim() else {
            if let Some(fx) = self.layers.fx.layers_mut() {
                fx.slabs.shrink_scratch(None);
            }
            return;
        };
        let Some(fx) = self.layers.fx.layers_mut() else { return };
        let compacted = fx.compact_spare_slots();
        if fx.slabs.shrink_scratch(Some(&device)) {
            fx.slabs.upload_surviving(&staging);
            staging.submit();
            self.rebind_stale_slab_targets(&device);
            self.rebind_active_composites(&device);
            self.refresh_layer_bindings(&device);
        } else if compacted {
            self.rebind_stale_slab_targets(&device);
            self.rebind_active_composites(&device);
        }
    }

    /// Rebinds every live and parked target whose `base`, page, or parented-`composite` bind
    /// groups still reference a pre-growth projection slab buffer so the old slab frees at once.
    fn rebind_stale_slab_targets(&mut self, device: &rune_gpu::Device) {
        let Some(layers) = self.layers.fx.layers_mut() else { return };
        let slab_gen = layers.slabs.generation();
        let (layout, globals, spatial, outlines, atlas, stand_in, sampler, mip_sampler, slabs) = (
            &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &self.stand_in, &self.image_sampler, layers.mip_sampler.as_ref(), &layers.slabs,
        );
        for t in layers
            .targets
            .iter_mut()
            .flatten()
            .chain(&mut layers.retained)
            .chain(&mut layers.spare)
            .chain(layers.tiled.all_targets_mut())
            .chain(layers.scroll_fade_blur.all_targets_mut())
        {
            if t.slab_gen == slab_gen { continue; }
            t.base = base_bind_group(
                device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                slabs.projection_binding(t.slab_slot.index()),
            );
            if t.composite_parent.is_some() {
                let (composite, composite_mip0) = super::super::filter::composite_bind_groups(
                    device, layout, globals, spatial, outlines, atlas, &t.texture, sampler, mip_sampler, None,
                );
                t.composite = composite;
                t.composite_mip0 = composite_mip0;
                t.composite_parent = Some((0, 0));
                t.composite_slab_gen = slab_gen;
                t.composite_globals_state = CompositeGlobalsState::Main;
            }
            t.clear_bound_pages();
            t.slab_gen = slab_gen;
        }
        for page in &mut layers.blur_atlas.pages {
            if page.capture.slab_gen != slab_gen {
                page.capture.base = base_bind_group(
                    device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                    slabs.projection_binding(page.capture.slab_slot.index()),
                );
                page.capture.clear_bound_pages();
                page.capture.slab_gen = slab_gen;
            }
            for ts in page.tile_slots.iter_mut().flatten() {
                if ts.slab_gen == slab_gen { continue; }
                ts.base = base_bind_group(
                    device, layout, globals, spatial, outlines, atlas, stand_in, sampler,
                    slabs.projection_binding(ts.slab_slot.index()),
                );
                ts.clear_bound_images();
                ts.slab_gen = slab_gen;
            }
        }
    }

    /// Binds `t` to the atlas, stand-in image, and outline texture this frame draws with, if it
    /// was made or parked against an earlier generation.
    fn rebind_if_stale(&mut self, device: &rune_gpu::Device, t: &mut Target) {
        let generation = self.layers.bindings;
        if t.binding == generation { return; }
        let Some(fx) = self.layers.fx.layers_mut() else { return };
        let slab_gen = fx.slabs.generation();
        rebind_target(
            device, &self.bind_layout, &self.globals, &self.spatial_buf, self.uber.outlines(), &self.atlas, &self.stand_in, &self.image_sampler,
            fx.mip_sampler.as_ref(), &fx.slabs, t, generation, slab_gen,
        );
        fx.slabs.invalidate_slot(t.slab_slot.index());
        #[cfg(any(test, feature = "test-hooks"))]
        { fx.binds += 1; }
    }

    /// Synchronizes each live layer target's image and secondary glyph bind groups against the
    /// exact pages recorded in `needed_images` / `needed_glyphs` and their per-page texture
    /// versions.
    ///
    /// - Drops any binding whose backing texture changed, was cleared/truncated, or is no longer
    ///   drawn by the target.
    /// - Creates bind groups only for needed pages that are currently live and unbound.
    /// - Leaves unaffected targets untouched when an unrelated image or glyph page changes.
    #[inline]
    fn refresh_layer_bindings(&mut self, device: &rune_gpu::Device) {
        if let Some(h) = super::super::hooks::get() {
            (h.refresh_layer_bindings)(self, device);
        }
    }

    fn refresh_layer_bindings_impl(&mut self, device: &rune_gpu::Device) {
        let core = &mut self.layers;
        let pb = &mut core.page_bindings;
        let Some(layers) = core.fx.layers_mut() else { return };
        let slabs = &layers.slabs;
        debug_assert_eq!(pb.image_versions.len(), self.images.len());
        debug_assert_eq!(pb.glyph_versions.len(), self.atlas_pages.len());
        let outlines = self.uber.outlines();
        #[cfg(any(test, feature = "test-hooks"))]
        let mut page_binds = 0u64;
        for t in layers.targets.iter_mut().flatten().chain(layers.tiled.active_targets_mut()).chain(layers.scroll_fade_blur.all_targets_mut()) {
            drop_stale_slots(&mut t.images, &mut t.bound_images, &pb.image_versions, Some(&t.needed_images), &mut pb.image_bits);
            for &page in &t.needed_images {
                if t.images.get(page).is_some_and(Option::is_some) { continue; }
                let Some(Some((texture, _))) = self.images.get(page) else { continue };
                let ver = pb.image_versions[page];
                debug_assert_ne!(ver, 0, "live image page must have a non-zero version");
                if t.images.len() <= page {
                    t.images.resize_with(page + 1, || None);
                }
                let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
                t.images[page] = Some(slab::image_bind_group_mip(
                    device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, &self.atlas, texture, &self.image_sampler,
                    slabs.projection_binding(t.slab_slot.index()), mip,
                ));
                t.bound_images.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            drop_stale_slots(&mut t.glyphs, &mut t.bound_glyphs, &pb.glyph_versions, Some(&t.needed_glyphs), &mut pb.glyph_bits);
            for &page in &t.needed_glyphs {
                if t.glyphs.get(page).is_some_and(Option::is_some) { continue; }
                let Some((texture, _)) = self.atlas_pages.get(page) else { continue };
                let ver = pb.glyph_versions[page];
                debug_assert_ne!(ver, 0, "live glyph page must have a non-zero version");
                if t.glyphs.len() <= page {
                    t.glyphs.resize_with(page + 1, || None);
                }
                t.glyphs[page] = Some(slab::bind_group(
                    device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, texture, texture, &self.image_sampler,
                    slabs.projection_binding(t.slab_slot.index()),
                ));
                t.bound_glyphs.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            debug_assert!(t.images.len() <= self.images.len());
            debug_assert!(t.glyphs.len() <= self.atlas_pages.len());
        }
        for ap in layers.blur_atlas.active_pages_mut() {
            let slot = &mut ap.capture;
            drop_stale_slots(&mut slot.images, &mut slot.bound_images, &pb.image_versions, Some(&slot.needed_images), &mut pb.image_bits);
            for &page in &slot.needed_images {
                if slot.images.get(page).is_some_and(Option::is_some) { continue; }
                let Some(Some((texture, _))) = self.images.get(page) else { continue };
                let ver = pb.image_versions[page];
                debug_assert_ne!(ver, 0, "live image page must have a non-zero version");
                if slot.images.len() <= page {
                    slot.images.resize_with(page + 1, || None);
                }
                let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
                slot.images[page] = Some(slab::image_bind_group_mip(
                    device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, &self.atlas, texture, &self.image_sampler,
                    slabs.projection_binding(slot.slab_slot.index()), mip,
                ));
                slot.bound_images.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            drop_stale_slots(&mut slot.glyphs, &mut slot.bound_glyphs, &pb.glyph_versions, Some(&slot.needed_glyphs), &mut pb.glyph_bits);
            for &page in &slot.needed_glyphs {
                if slot.glyphs.get(page).is_some_and(Option::is_some) { continue; }
                let Some((texture, _)) = self.atlas_pages.get(page) else { continue };
                let ver = pb.glyph_versions[page];
                debug_assert_ne!(ver, 0, "live glyph page must have a non-zero version");
                if slot.glyphs.len() <= page {
                    slot.glyphs.resize_with(page + 1, || None);
                }
                slot.glyphs[page] = Some(slab::bind_group(
                    device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, texture, texture, &self.image_sampler,
                    slabs.projection_binding(slot.slab_slot.index()),
                ));
                slot.bound_glyphs.push((page, ver));
                #[cfg(any(test, feature = "test-hooks"))]
                { page_binds += 1; }
            }
            debug_assert!(slot.images.len() <= self.images.len());
            debug_assert!(slot.glyphs.len() <= self.atlas_pages.len());
            for ts in ap.tile_slots.iter_mut().flatten() {
                drop_stale_slots(&mut ts.images, &mut ts.bound_images, &pb.image_versions, Some(&ts.needed_images), &mut pb.image_bits);
                for &page in &ts.needed_images {
                    if ts.images.get(page).is_some_and(Option::is_some) { continue; }
                    let Some(Some((texture, _))) = self.images.get(page) else { continue };
                    let ver = pb.image_versions[page];
                    debug_assert_ne!(ver, 0, "live image page must have a non-zero version");
                    if ts.images.len() <= page { ts.images.resize_with(page + 1, || None); }
                    let mip = self.uploads.block_images.mip_levels.get(page).copied().unwrap_or(0);
                    ts.images[page] = Some(slab::image_bind_group_mip(
                        device, &self.bind_layout, &self.globals, &self.spatial_buf, outlines, &self.atlas, texture, &self.image_sampler,
                        slabs.projection_binding(ts.slab_slot.index()), mip,
                    ));
                    ts.bound_images.push((page, ver));
                    #[cfg(any(test, feature = "test-hooks"))]
                    { page_binds += 1; }
                }
            }
        }
        if let Some(cache) = core.element_shaders.as_ref() {
            let staging = self.uploads.staging.as_ref();
            let pending_shaders = &core.pending_shaders;
            for t in layers.targets.iter_mut().flatten() {
                if let Some(sh) = &mut t.shader {
                    sh.sync_image_bindings(device, cache, staging, pending_shaders, &self.images, pb);
                }
            }
        }
        #[cfg(any(test, feature = "test-hooks"))]
        { layers.page_binds += page_binds; }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersBindingsRebindFxExt {
    fn rebind_layers(&mut self, p0: &rune_gpu::Device);
    fn rebind_active_composites(&mut self, p0: &rune_gpu::Device);
    fn rebind_spare_targets_for_shrink(&mut self, p0: &rune_gpu::Device);
    fn trim_layer_slabs(&mut self);
    fn trim_layer_slabs_impl(&mut self);
    fn rebind_stale_slab_targets(&mut self, p0: &rune_gpu::Device);
    fn rebind_if_stale(&mut self, p0: &rune_gpu::Device, p1: &mut Target);
    fn refresh_layer_bindings(&mut self, p0: &rune_gpu::Device);
    fn refresh_layer_bindings_impl(&mut self, p0: &rune_gpu::Device);
}
