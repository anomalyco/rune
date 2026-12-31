//! Cached layer closing, bounds/signature sealing, material capture/replay, and cache eviction
//! split from `cache_layer.rs`.

use std::hash::Hasher;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

impl PaintStateCacheLayerCloseExt for state::PaintState {
    #[allow(clippy::too_many_arguments)]
    fn close_cached_layer(
        &mut self, tree: &crate::runtime::types::TreeState, instances: &mut Vec<Instance>,
        surfaces: &mut [crate::render::PaintSurfaceDraw], marks: &mut Vec<u32>,
        track_marks: bool, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, commit_gen: u64, ac: ActiveCache,
        start: usize, surface_start: usize, glyph_count: &mut usize,
    ) {
        let layer_grow = (3.0 * crate::render::layer_blur::sigma(instances[start].params[2])).ceil();
        let glyph_start = match ac.pass {
            RasterPass::Paint { glyph_start } => glyph_start,
            RasterPass::Elide { glyphs } => {
                self.cache_pixels.reset();
                let entry = self.node_caches.get_mut().and_then(|m| m.get_mut(&ac.node_id)).expect("elided cache entry");
                entry.scale = ac.scale;
                entry.awaiting_elision = false;
                entry.elided = true;
                if !entry.pixels.is_empty() {
                    images.note_cached_pixels(&entry.pixels);
                }
                let k = if (ac.cur_scale - entry.raster_scale).abs() <= 1e-4 { 1.0 } else { ac.cur_scale / entry.raster_scale.max(1e-4) };
                let b0 = (ac.origin[0] + entry.rel_bounds[0] * k).floor();
                let b1 = (ac.origin[1] + entry.rel_bounds[1] * k).floor();
                let b2 = (ac.origin[0] + entry.rel_bounds[2] * k).ceil();
                let b3 = (ac.origin[1] + entry.rel_bounds[3] * k).ceil();
                let sig = entry.signature;
                // Replay recorded material draws translated to `ac.origin`, scaled by `k`, clipped
                // to the cache's outer clip/viewport, and scaled by outer opacity so
                // `Runtime::system_materials()` and `on_materials` stay complete with zero heap
                // allocations while reusing the cached raster.
                Self::replay_cached_materials(
                    &entry.materials, ac, k, self.max_native_materials, &mut self.materials, &mut self.material_fallbacks,
                    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
                    &mut self.windows_material_draws,
                );
                Self::seal_cache_marker(instances, marks, track_marks, start, [b0, b1, (b2 - b0).max(0.0), (b3 - b1).max(0.0)], ac.node_id, sig);
                *glyph_count += glyphs;
                return;
            }
        };

        let mut cached_materials = self.capture_and_filter_cached_materials(ac);
        let (cached_pixels, image_unready) = self.cache_pixels.take();

        if instances.len() == start + 1 && surfaces.len() == surface_start {
            instances.pop();
            if track_marks { marks.truncate(instances.len()); }
            self.truncate_effect_draws_from(start);
            self.evict_cache(text, ac.node_id);
            return;
        }

        let bounds = cached_bounds([ac.origin[0], ac.origin[1], ac.origin[0] + ac.size[0], ac.origin[1] + ac.size[1]], &instances[start + 1..]);
        let mut h = rune_motion::Fx::default();
        h.write_u64(ac.node_id.0);
        // Blur is baked into the target, unlike opacity and clipping on the composite.
        h.write_u32(instances[start].params[2].to_bits());
        h.write_u8(self.srgb_blend as u8 | (text.smoothing as u8) << 1);
        for bits in text.text_tuning().key_bits() {
            h.write_u32(bits);
        }
        if instances[start].layer_mips() {
            h.write_u8(0xA5);
        }
        h.write_u32(ac.cur_scale.to_bits());
        h.write_u32(ac.size[0].to_bits());
        h.write_u32(ac.size[1].to_bits());
        if let Some(key) = tree.node(ac.node_index).vis.cache_key {
            h.write_u8(1);
            h.write_u64(key);
        } else {
            h.write_u8(0);
        }
        if !cached_pixels.is_empty() {
            h.write_usize(cached_pixels.len());
            for (px, pgen) in &cached_pixels {
                h.write_u64(px.id());
                h.write_u64(*pgen);
            }
        }
        // Relative to the layer's origin, every point an instance places included, so a scrolled
        // subtree signs as it did and keeps its raster.
        for inst in &instances[start + 1..] {
            inst.hash_relative(ac.origin, &mut h);
        }
        let b0 = (bounds[0] - layer_grow).floor();
        let b1 = (bounds[1] - layer_grow).floor();
        let b2 = (bounds[2] + layer_grow).ceil();
        let b3 = (bounds[3] + layer_grow).ceil();
        let bw = (b2 - b0).max(0.0);
        let bh = (b3 - b1).max(0.0);
        let fits_mono = bw <= crate::render::MAX_CACHE_DIM as f32 && bh <= crate::render::MAX_CACHE_DIM as f32;
        let is_additive = instances[start].layer_blend() == crate::render::Blend::PlusLighter;
        let tileable = ac.allow_tiled && layer_grow == 0.0 && !is_additive
            && instances[start].layer_blend_mode().is_normal()
            && instances[start].layer_filter().is_linear()
            && !instances[start].layer_mips()
            && ac.outer_turn.is_none() && crate::render::can_tile_cache_bounds([b0, b1, b2, b3]);
        let fits_tiled = !fits_mono && tileable;
        let image_unready = image_unready
            || cached_pixels.iter().any(|(px, pgen)| px.cache_signature() != Some((px.id(), *pgen)));
        if (!fits_mono && !fits_tiled) || text.atlas.missed() != ac.atlas_missed || image_unready {
            self.evict_cache(text, ac.node_id);
            let before = instances.len();
            let primitives = before - start - 1;
            let opacity = instances[start].fill[3];
            crate::render::end_layer(instances, surfaces, marks, start, surface_start);
            if instances.len() < before {
                self.keep.or_insert().cycles.layer_folded(start, primitives, opacity);
                self.shift_selection_rect_indices_signed(start + 1, -1);
                crate::runtime::paint::slots::shift_effect_backdrops_folded(&mut self.effect_backdrops, start);
                crate::runtime::paint::slots::shift_backdrop_filters_folded(&mut self.backdrop_filters, instances, start);
            }
            return;
        }
        // Fold snapped-origin subpixel phase for every tile-eligible layer (including `<= 4096 px`
        // layers routed to tiling when over the remaining monolithic budget) so integer scrolls
        // stay warm while fractional phase shifts never mix adjacent tiles.
        if tileable {
            h.write_i64(((ac.origin[0] - b0) * 64.0).round() as i64);
            h.write_i64(((ac.origin[1] - b1) * 64.0).round() as i64);
        }
        let mut sig = h.finish();
        if sig == 0 { sig = 1; }
        let rel_bounds = [b0 - ac.origin[0], b1 - ac.origin[1], b2 - ac.origin[0], b3 - ac.origin[1]];
        let glyphs = *glyph_count - glyph_start;
        let is_tiled = fits_tiled || text.atlas.resident_cache_tiles.contains_key(&ac.node_id.0);
        let is_resident = text.atlas.resident_caches.get(&ac.node_id.0) == Some(&sig)
            && (!is_tiled || (ac.allow_tiled && crate::render::tiled_cache_resident(
                &text.atlas.resident_cache_tiles, ac.node_id.0, sig, [b0, b1, b2, b3], ac.outer_vis)));
        if cached_materials.is_empty() && let Some(prev) = self.node_caches.get_mut().and_then(|m| m.get_mut(&ac.node_id)) {
            cached_materials = std::mem::take(&mut prev.materials);
            cached_materials.clear();
        }
        let elided = is_resident && surfaces.len() == surface_start;
        let awaiting_elision = !is_resident && surfaces.len() == surface_start && !is_tiled;
        if !cached_pixels.is_empty() {
            images.note_cached_pixels(&cached_pixels);
        }
        self.node_caches.or_insert().insert(ac.node_id, NodeCache {
            signature: sig, raster_scale: ac.cur_scale, scale: ac.scale, env_scale: ac.env_scale,
            phase: RasterPhase::Raster { paint_hash: ac.paint_hash }, rel_bounds, glyphs,
            commit_gen, has_screen_units: ac.has_screen_units, awaiting_elision, elided,
            materials: cached_materials, pixels: cached_pixels,
        });
        if elided {
            instances.truncate(start + 1);
            self.truncate_selection_rects(start + 1);
            self.truncate_effect_draws_from(start + 1);
        }
        Self::seal_cache_marker(instances, marks, track_marks, start, [b0, b1, bw, bh], ac.node_id, sig);
    }

    /// Drops effect side-table entries targeting instance indices `>= from` when a cached layer
    /// drops its empty marker or truncates its body back to a resident raster. All seven tables
    /// are appended in ascending instance order during live paint (and layer folds preserve that
    /// order), so popping from the tail is `O(1)` when nothing is pruned and `O(k)` for `k`
    /// trailing entries removed.
    #[inline]
    fn truncate_effect_draws_from(&mut self, from: usize) {
        let Ok(cut) = u32::try_from(from) else { return };
        while self.element_shaders.last().is_some_and(|d| d.layer_instance >= cut) {
            self.element_shaders.pop();
        }
        while self.spatial.rigid.motion_quads.last().is_some_and(|d| d.inst_idx >= cut) { self.spatial.rigid.motion_quads.pop(); }
        while self.layer_masks.last().is_some_and(|d| d.layer_instance >= cut) {
            self.layer_masks.pop();
        }
        while self.layer_motion_blurs.last().is_some_and(|d| d.layer_instance >= cut) {
            self.layer_motion_blurs.pop();
        }
        while self.layer_scroll_fade_blurs.last().is_some_and(|d| d.layer_instance >= cut) {
            self.layer_scroll_fade_blurs.pop();
        }
        while self.layer_drop_shadows.last().is_some_and(|d| d.layer_instance >= cut) {
            self.layer_drop_shadows.pop();
        }
        while self.layer_render_effects.last().is_some_and(|d| d.layer_instance >= cut) {
            self.layer_render_effects.pop();
        }
        while self.backdrop_filters.last().is_some_and(|d| d.instance >= cut) {
            self.backdrop_filters.pop();
        }
        while self.effect_backdrops.last().is_some_and(|d| d.at >= cut) {
            self.effect_backdrops.pop();
        }
    }

    /// Finishes a cached layer's marker at `rect`, naming its cache entry and signature, and
    /// closes the layer.
    fn seal_cache_marker(instances: &mut Vec<Instance>, marks: &mut Vec<u32>, track_marks: bool, start: usize, rect: [f32; 4], id: NodeId, sig: u64) {
        let marker = &mut instances[start];
        marker.rect = rect;
        marker.params[3] = 1.0;
        marker.radii = crate::render::pack_u64_f32(id.0);
        marker.uv = crate::render::pack_u64_f32(sig);
        instances.push(Instance::end_layer());
        if track_marks {
            let mark = marks.get(start).copied().unwrap_or(0);
            marks.resize(instances.len(), mark);
        }
    }

    /// Captures materials emitted during a cache's paint pass in cache-local coordinates, then
    /// replays only those whose own box reaches into the cache's outer clip and viewport under the
    /// per-window material cap.
    fn capture_and_filter_cached_materials(&mut self, ac: ActiveCache) -> Vec<CachedMaterial> {
        if self.materials.len() == ac.material_start { return Vec::new(); }
        let mut cached = self.node_caches.get_mut().and_then(|m| m.get_mut(&ac.node_id)).map_or_else(Vec::new, |prev| std::mem::take(&mut prev.materials));
        cached.clear();
        let inv_opacity = if ac.effective_opacity > 1e-6 { 1.0 / ac.effective_opacity } else { 0.0 };
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        let win_slice = &self.windows_material_draws[ac.windows_material_start..];
        for draw in &self.materials[ac.material_start..] {
            cached.push(CachedMaterial {
                id: draw.id, material: draw.material, params: draw.params,
                rel_rect: [draw.rect[0] - ac.origin[0], draw.rect[1] - ac.origin[1], draw.rect[2], draw.rect[3]],
                radius: draw.radius, continuous: draw.continuous,
                rel_opacity: (draw.opacity * inv_opacity).clamp(0.0, 1.0),
                #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
                windows_backdrop: win_slice.iter().any(|w| w.id == draw.id),
            });
        }
        self.materials.truncate(ac.material_start);
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        self.windows_material_draws.truncate(ac.windows_material_start);
        Self::replay_cached_materials(
            &cached, ac, 1.0, self.max_native_materials, &mut self.materials, &mut self.material_fallbacks,
            #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
            &mut self.windows_material_draws,
        );
        cached
    }

    #[allow(clippy::too_many_arguments)]
    fn replay_cached_materials(
        cached: &[CachedMaterial], ac: ActiveCache, k: f32, max_native_materials: usize,
        materials: &mut Vec<crate::system_material::MaterialDraw>, material_fallbacks: &mut Vec<NodeId>,
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        windows_material_draws: &mut Vec<crate::system_material::MaterialDraw>,
    ) {
        for m in cached {
            let opacity = (m.rel_opacity * ac.effective_opacity).clamp(0.0, 1.0);
            if opacity <= 0.001 { continue; }
            let (x, y, rw, rh) = (ac.origin[0] + m.rel_rect[0] * k, ac.origin[1] + m.rel_rect[1] * k, m.rel_rect[2] * k, m.rel_rect[3] * k);
            let edges = [x, y, x + rw, y + rh];
            let in_view = match ac.outer_turn {
                None => helpers::box_reaches_clip(edges, ac.outer_clip, ac.vp),
                Some(t) => helpers::box_reaches_clip(edges, ac.outer_clip, NO_CLIP) && helpers::box_reaches_clip(t.bbox(edges), t.outer_clip, ac.vp),
            };
            if !in_view { continue; }
            if materials.len() < max_native_materials {
                let replayed = crate::system_material::MaterialDraw::new(
                    m.id, m.material, [x, y, rw, rh],
                    m.radius * k, m.continuous, opacity, m.params,
                );
                materials.push(replayed);
                #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
                if m.windows_backdrop { windows_material_draws.push(replayed); }
            } else {
                material_fallbacks.push(m.id);
            }
        }
    }

    fn evict_cache(&mut self, text: &mut TextSystem, id: NodeId) {
        if let Some(caches) = self.node_caches.get_mut() { caches.remove(&id); }
        text.atlas.resident_caches.remove(&id.0);
        text.atlas.resident_cache_tiles.remove(&id.0);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateCacheLayerCloseExt {
    fn close_cached_layer(&mut self, tree: &crate::runtime::types::TreeState, instances: &mut Vec<Instance>, surfaces: &mut [crate::render::PaintSurfaceDraw], marks: &mut Vec<u32>, track_marks: bool, text: &mut TextSystem, images: &mut crate::pixels::ImageAtlas, commit_gen: u64, ac: ActiveCache, start: usize, surface_start: usize, glyph_count: &mut usize);
    fn truncate_effect_draws_from(&mut self, from: usize);
    fn seal_cache_marker(instances: &mut Vec<Instance>, marks: &mut Vec<u32>, track_marks: bool, start: usize, rect: [f32; 4], id: NodeId, sig: u64);
    fn capture_and_filter_cached_materials(&mut self, ac: ActiveCache) -> Vec<CachedMaterial>;
    fn replay_cached_materials(cached: &[CachedMaterial], ac: ActiveCache, k: f32, max_native_materials: usize, materials: &mut Vec<crate::system_material::MaterialDraw>, material_fallbacks: &mut Vec<NodeId>, #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))] windows_material_draws: &mut Vec<crate::system_material::MaterialDraw>);
    fn evict_cache(&mut self, text: &mut TextSystem, id: NodeId);
}
