//! Layer pool memory reporting, rest/trim reclamation, backdrop sizing, and cache stats.

mod hazards;
pub(crate) mod residency;
pub(crate) mod spare;

use super::plan::Disposition;
use super::*;
use crate::pipelines::cache::ShaderEffect;
pub use spare::{
    IGPU_WARM_SPARE_TARGETS, LAYERS_CPU_GAUGE, SPARE_TRIM_GRACE_FRAMES, STAGING_CPU_GAUGE,
    WARM_SPARE_BYTES, WARM_SPARE_TARGETS, warm_spare_bytes,
};

/// Drawn frames an unshown `El::cache` target stays warm before a periodic active soft trim drops it.
const RETAINED_TRIM_GRACE_FRAMES: u64 = 4;

impl Layers {
    /// Kept textures get the budget left after this frame's visible caches (and at most `MAX_RETAINED_TARGETS`).
    pub fn trim_retained(&mut self, active_bytes: u64, cache_budget: u64) {
        self.trim_retained_with_count(active_bytes, 0, cache_budget);
    }

    /// Keeps `t` for a later layer of its size, within `limit`; targets larger than `limit`
    /// drop directly without evicting smaller warm spares, then the least recently used go.
    pub fn park(&mut self, mut t: Target, limit: u64, max_targets: usize) {
        if <Renderer as crate::layers::LayersFxExt>::target_bytes(&t) > limit {
            return;
        }
        self.slabs.reset_slot(t.slab_slot.index());
        t.recycle();
        self.spare.push(t);
        self.trim_spare(limit, max_targets);
    }

    pub(crate) fn trim_spare_impl(&mut self, limit: u64, max_targets: usize) {
        self.spare.retain(|t| <Renderer as crate::layers::LayersFxExt>::target_bytes(t) <= limit);
        let mut bytes: u64 = self.spare.iter().map(<Renderer as crate::layers::LayersFxExt>::target_bytes).sum();
        while bytes > limit || self.spare.len() > max_targets {
            let oldest = self
                .spare
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
                .unwrap()
                .0;
            bytes -= <Renderer as crate::layers::LayersFxExt>::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub(crate) fn clear_all_impl(&mut self) {
        self.plan.clear();
        self.inline_cutouts.clear();
        self.targets.clear();
        self.retained.clear();
        self.tiled.clear();
        self.scroll_fade_blur.release_targets();
        self.drop_shadow.release_targets();
        if let Some(re) = self.render_effect.as_mut() { re.release(); }
        self.blur_atlas.release_targets();
        self.release_blur_pool();
        self.spare.clear();
        self.slabs.clear();
        self.plan_guard = None;
        self.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
        self.has_invalidated_image_cache = false;
    }

    /// Makes every blurred or shaded layer write its uniforms again on its next prepare.
    pub fn forget_blur_uniforms(&mut self) {
        let targets = self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare);
        for t in targets {
            if let Some(blur) = t.blur.as_mut() {
                blur.forget_uniforms();
            }
            if let Some(shader) = t.shader.as_mut() {
                shader.forget_uniforms();
            }
        }
    }
}

impl LayersRestFxExt for crate::Renderer {
    /// Maximum bytes of offscreen textures retained for `El::cache` subtrees
    /// before least-recently-used entries are evicted. Defaults to 16 MiB on 4 B/px SDR and
    /// 32 MiB on 8 B/px HDR/10-bit surfaces.
    fn set_cache_budget(&mut self, bytes: u64) {
        self.layers.budget_sync = BudgetSync::Explicit;
        self.layers.cache_budget = bytes;
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.trim_retained(0, bytes);
        }
    }

    /// Current `El::cache` texture memory budget in bytes.
    fn cache_budget(&self) -> u64 {
        match self.layers.budget_sync {
            BudgetSync::Default(applied) if self.layers.cache_budget == applied => {
                let bpp = self.layer_format().block_copy_size(None).map_or(BUDGET_REF_BPP, u64::from);
                default_cache_budget_for_bpp(bpp)
            }
            _ => self.layers.cache_budget,
        }
    }

    fn drop_layer_pipelines_impl(&mut self, targets: bool) {
        self.layers.core_composites.clear();
        if targets { self.layers.scaled_pad = None; }
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.pipelines.clear();
            fx.blend_pipelines.clear();
            fx.affine = None;
            fx.filtered_affine = None;
            fx.difference = None;
            fx.mipmap_gen = None;
            fx.mask = None;
            fx.cutout = None;
            fx.motion_blur = None;
            fx.scroll_fade_blur.pipelines = None;
            fx.drop_shadow.pipelines = None;
            fx.render_effect = None;
            fx.blur_atlas.pipelines = None;
            if targets {
                fx.targets.clear();
                fx.retained.clear();
                fx.tiled.clear();
                fx.scroll_fade_blur.release_targets();
                fx.drop_shadow.release_targets();
                fx.blur_atlas.release_targets();
                fx.release_blur_pool();
                fx.spare.clear();
                fx.slabs.clear();
                fx.mip_sampler = None;
            }
        }
        if self.breakers.blur_atlas.working() {
            self.breakers.blur_atlas = breaker::Health::Untried;
        }
        self.sync_layers_and_staging_gauges();
    }

    /// Clears `cache` identity tags on all live and retained layer targets while keeping their GPU
    /// textures allocated and warm (`window::warm_frame`), so a CPU-elided cached scope drawn offscreen
    /// during warm-up cannot poison the GPU cache with an empty texture.
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))]
    fn clear_layer_cache_tags(&mut self) {
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        let policy = self.layers.spare_policy;
        let Some(fx) = self.layers.fx.layers_mut() else {
            return;
        };
        for t in fx.targets.iter_mut().flatten().chain(&mut fx.retained) {
            t.cache = None;
            t.invalidate_render_reuse();
        }
        fx.forget_descriptors();
        fx.clear_tiled_cache_tags(policy.max_bytes_for_bpp(bpp), policy.max_targets);
    }

    fn drop_layer_blur_impl(&mut self) {
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.blur = None;
            fx.blur_atlas.clear_all();
            fx.release_blur_pool();
            for t in fx.targets.iter_mut().flatten().chain(&mut fx.retained).chain(&mut fx.spare) {
                t.blur = None;
            }
        }
        if self.breakers.blur_atlas.working() {
            self.breakers.blur_atlas = breaker::Health::Untried;
        }
    }

    /// Drops pooled layer targets, blur pyramids, and format-dependent effect pipelines after a
    /// surface-format or `srgb_blend` switch changed `self.layer_format()` from `old_layer_fmt`.
    fn invalidate_layer_format(&mut self, old_layer_fmt: rune_gpu::TextureFormat) {
        self.layers.core_composites.clear();
        self.layers.scaled_pad = None;
        if let Some(h) = super::hooks::get() {
            (h.invalidate_layer_format_layers)(self);
        }
        self.layers.element_shaders = None;
        self.element_shader_worker.cancel_pending();
        if !self.layers.is_explicit_format(old_layer_fmt) {
            self.extra.retain(|(f, _)| *f != old_layer_fmt);
            if old_layer_fmt != self.format {
                self.backdrops.retain(|bd| bd.format != old_layer_fmt);
            }
        }
        self.invalidate_damage();
        self.backdrop_blur = None;
        self.effect_warm.shader_changed();
        self.breakers.reset_all();
        self.sync_layers_and_staging_gauges();
    }



    /// With `alloc-sites` (a measuring build), the heap dump's `rune-gpu` section lists what this
    /// renderer's pools hold after its latest frame or rest, as `<pool> <count> <bytes>` followed
    /// by the structured per-owner residency breakdown.
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    fn report_pools(&self) {
        static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        static ONCE: std::sync::Once = std::sync::Once::new();
        let texture_bytes = super::residency::texture_logical_bytes;
        let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
            let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
            format!("{name} {n} {bytes}\n")
        };
        let layer_lines = if let Some(l) = self.layers.fx.layers_ref() {
            [
                pool("layer-live", &mut l.targets.iter().flatten().filter(|t| t.cache.is_none()).map(<Renderer as crate::layers::LayersFxExt>::target_bytes)),
                pool(
                    "layer-cache-live",
                    &mut l
                        .targets
                        .iter()
                        .flatten()
                        .filter(|t| t.cache.is_some())
                        .chain(l.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|t| &t.target)))
                        .map(<Renderer as crate::layers::LayersFxExt>::target_bytes),
                ),
                pool(
                    "layer-retained",
                    &mut l.retained.iter().chain(l.tiled.retained.iter().map(|rt| &rt.target)).map(<Renderer as crate::layers::LayersFxExt>::target_bytes),
                ),
                pool("layer-spare", &mut l.spare.iter().map(<Renderer as crate::layers::LayersFxExt>::target_bytes)),
            ]
        } else {
            [
                "layer-live 0 0\n".into(),
                "layer-cache-live 0 0\n".into(),
                "layer-retained 0 0\n".into(),
                "layer-spare 0 0\n".into(),
            ]
        };
        let [live_s, cache_live_s, retained_s, spare_s] = layer_lines;
        let out = [
            live_s,
            cache_live_s,
            retained_s,
            spare_s,
            pool("backdrops", &mut self.backdrops.iter().map(|b| texture_bytes(&b.texture))),
            pool(
                "glyph-atlas",
                &mut std::iter::once(self.atlas.as_ref()).chain(self.atlas_pages.iter().map(|p| p.0.as_ref())).map(texture_bytes),
            ),
            {
                let mut n = 0usize;
                let mut bytes = 0u64;
                self.for_each_unique_image_texture(|_, t| {
                    n += 1;
                    bytes += texture_bytes(t);
                });
                format!("image-pages {n} {bytes}\n")
            },
            self.format_residency_pools(),
        ]
        .concat();
        *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = out;
        ONCE.call_once(|| {
            procwatch::alloc::sites::contribute("rune-gpu", || POOLS.lock().unwrap_or_else(|e| e.into_inner()).clone())
        });
    }

    /// Where this frame's pooled backdrop copies sit in the window and their size, in device
    /// pixels. An effect that reads what is below it reads a copy of the whole target, at the
    /// target's own size. Blurs alone read only their regions: the copies hold those, in whole
    /// steps so a region that grows or moves by a few pixels makes no texture, and a texture
    /// stays while it holds them and isn't four times their area. (A frosted pill in a
    /// 2560x1440 window keeps kilobytes where two copies of the window were 43 MB.)
    fn backdrop_frame(&self, (vw, vh): (u32, u32), cull_root_blurs: bool) -> ([u32; 2], [u32; 2]) {
        if super::difference::has_backdrop_blend(self) { return ([0, 0], [vw.max(1), vh.max(1)]); }
        let mut reads: Option<[u32; 4]> = None;
        for (at, i) in &self.effects {
            let is_blur = i.kind() == Some(Kind::BackdropBlur);
            if !is_blur && i.params[0] == 0.0 {
                continue;
            }
            let Some((target, _)) = self.effect_target(*at) else { continue };
            if is_blur && target.is_none() && self.root_blur_occluded(*at, cull_root_blurs) { continue; }
            let rect = if is_blur {
                let Some(plan) = backdrop_blur::plan_region(i, (vw, vh)) else { continue };
                let r = plan.region;
                [
                    r[0].floor().max(0.0) as u32,
                    r[1].floor().max(0.0) as u32,
                    (r[2].ceil().max(0.0) as u32).min(vw),
                    (r[3].ceil().max(0.0) as u32).min(vh),
                ]
            } else {
                return ([0, 0], [vw.max(1), vh.max(1)]);
            };
            reads = Some(match reads {
                Some(b) => [b[0].min(rect[0]), b[1].min(rect[1]), b[2].max(rect[2]), b[3].max(rect[3])],
                None => rect,
            });
        }
        let b = reads.unwrap_or([0, 0, 1, 1]);
        let need = [b[2].saturating_sub(b[0]), b[3].saturating_sub(b[1])]
            .map(|v| v.max(1).next_multiple_of(pass::BACKDROP_STEP));
        let area = |s: [u32; 2]| s[0] as u64 * s[1] as u64;
        let existing = self
            .backdrops
            .iter()
            .find(|bd| bd.format == self.format && bd.retention == pass::BackdropRetention::Active)
            .or_else(|| self.backdrops.iter().find(|bd| bd.retention == pass::BackdropRetention::Active))
            .or_else(|| self.backdrops.iter().find(|bd| bd.format == self.format))
            .or_else(|| self.backdrops.first())
            .map(|bd| [bd.texture.width(), bd.texture.height()]);
        let size = match existing {
            Some(have) if have[0] >= need[0] && have[1] >= need[1] && area(have) <= area(need).saturating_mul(4) => {
                have
            }
            _ => need,
        };
        ([b[0], b[1]], size)
    }

    /// Ensures pooled backdrop copies exist only for target formats that have an active, visible
    /// backdrop-reading effect this frame (`effect_target` skips effects inside hidden or cached
    /// layers, and off-viewport `BackdropBlur` records are ignored). The isolated layer format
    /// (`Renderer::layer_format`) is pooled separately only when an effect renders inside an
    /// isolated layer, when `self.format == layer_format`, or when a caller explicitly registered
    /// it via `add_format` / `set_format` — not merely because an isolated layer ran earlier and
    /// left it in `self.extra`. Unused copies age out via [`pass::BackdropRetention`], unbinding
    /// their `BackdropBlur` source bind groups so `wgpu` releases the GPU textures.
    fn prepare_backdrops(&mut self, device: &rune_gpu::Device, viewport: (u32, u32), cull_root_blurs: bool) {
        let (diff_main, diff_layer) = super::difference::backdrop_usage(self);
        if self.effects.is_empty() && self.backdrops.is_empty() && !diff_main && !diff_layer {
            self.backdrop_used = false;
            return;
        }
        let bb_hooked = backdrop_blur::hooks::get().is_some();
        let (mut main_used, mut layer_used) = (diff_main, diff_layer);
        for &(at, ref i) in &self.effects {
            let is_blur = i.kind() == Some(Kind::BackdropBlur);
            if !is_blur && i.params[0] == 0.0 {
                continue;
            }
            if is_blur && (!bb_hooked || backdrop_blur::plan_region(i, viewport).is_none()) {
                continue;
            }
            match self.effect_target(at) {
                Some((Some(_), _)) => layer_used = true,
                Some((None, _)) if !(is_blur && self.root_blur_occluded(at, cull_root_blurs)) => main_used = true,
                _ => {}
            }
        }
        self.backdrop_used = main_used || layer_used;
        let main_format = self.format;
        let layer_fmt = self.layer_format();
        let explicit_layer_target = self.layers.is_explicit_format(layer_fmt);
        if self.backdrop_used {
            // Every active pooled copy holds the same part of the window, so a backdrop reads the
            // same texels whichever format its pass draws in.
            let (origin, size) = self.backdrop_frame(viewport, cull_root_blurs);
            if main_used {
                self.ensure_backdrop(device, main_format, origin, size);
                for index in 0..self.extra.len() {
                    let fmt = self.extra[index].0;
                    if fmt != layer_fmt || explicit_layer_target {
                        self.ensure_backdrop(device, fmt, origin, size);
                    }
                }
            }
            if layer_used {
                self.ensure_backdrop(device, layer_fmt, origin, size);
            }
        }
        let extra = &self.extra;
        let blur = &mut self.backdrop_blur;
        self.backdrops.retain_mut(|bd| {
            let is_main_extra =
                (bd.format != layer_fmt || explicit_layer_target) && extra.iter().any(|(f, _)| *f == bd.format);
            let needed =
                (main_used && (bd.format == main_format || is_main_extra)) || (layer_used && bd.format == layer_fmt);
            if needed {
                return true;
            }
            let keep = bd.retention.step(pass::BackdropRetentionEvent::Unused) == pass::BackdropRetentionEffect::Keep;
            if !keep && let Some(b) = blur.as_mut() {
                b.unbind_backdrop(bd.format);
            }
            keep
        });
        super::difference::sync_after_prepare(self, device, diff_main || diff_layer);
    }

    /// What a window at rest gives back (`window::rest`): every spare target, cache textures no
    /// layer drew last frame, active uncached layer targets plus `ScrollFadeBlur`, `DropShadow`,
    /// `BlurAtlas`, and shared blur-pool textures (keeping active monolithic/tiled `El::cache`
    /// targets resident and skipping targets with unsubmitted command buffers), emptied image atlas
    /// textures, the retained partial-damage frame texture (keeping blit/clear pipelines cached),
    /// empty layer slabs, and backdrop copies/blur pyramids. With `all`, also drops image-backed
    /// caches, every image atlas texture, and glyph/instance scratch; on `wasm32`, `all` evicts
    /// every active `El::cache` target. Evicted cache nodes leave `resident`.
    fn give_back(
        &mut self,
        all: bool,
        resident: &mut rune_core::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.give_back_inner(all, cfg!(target_arch = "wasm32") && all, resident, images)
    }

    /// Test hook exercising the `wasm32` full-eviction `give_back(true)` path on native targets.
    #[cfg(any(test, feature = "test-hooks"))]
    fn give_back_evicting_active(
        &mut self,
        resident: &mut rune_core::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.give_back_inner(true, true, resident, images)
    }

    /// Releases `wgpu-hal`'s internal DX12 HLSL/blob `shader_cache` on Windows so compiled
    /// HLSL source strings and `ID3DBlob`/`IDxcBlob` COM buffers do not stay pinned at rest.
    /// Already-compiled `ID3D12PipelineState` objects remain valid.
    #[cfg(target_os = "windows")]
    fn clear_dx12_shader_cache(_device: &rune_gpu::Device) -> usize {
        // Direct `Dx12RenderPipeline` and `Dx12ShaderModule` retain zero HLSL/blob caches.
        0
    }

    /// Drops retained `wgpu::ShaderModule` handles on this renderer, its lazy layer effect
    /// pipelines, and its device pipeline cache (keeping compiled `RenderPipeline`s and layouts
    /// warm). On Windows DX12, clears `wgpu-hal`'s shader cache.
    fn drop_shader_modules(&mut self) {
        if let Some(cache) = self.shader_cache_for_trim() {
            cache.drop_shader_modules();
        }
        self.apply_shader_purge(ShaderEffect::Purge);
    }

    /// Releases persistent Vulkan `wgpu::PipelineCache` and Apple Metal's `builtin_native.metallib`
    /// at idle rest (`give_back`) or park (`clear_for_park`), never during active `trim_unused`.
    #[cfg(not(target_arch = "wasm32"))]
    fn release_pipeline_cache(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
        if let Some(cache) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) {
            cache.release_disk_cache();
        }
        #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
        if let Some(device) = self.live_device_for_trim() {
            rune_gpu::metal::drop_builtin_shader_library(&device);
        }
        self.trim_metal_spares_at_rest();
    }

    /// Periodic soft trim during sustained active drawing (`RestEffect::TrimUnused`): drops
    /// expired `El::cache` textures, evicts spares older than [`SPARE_TRIM_GRACE_FRAMES`] and caps
    /// warm spares to [`WARM_SPARE_TARGETS`] / [`WARM_SPARE_BYTES`] (or drains spares when
    /// retained damage expires or window unfocus exceeds `2 s`), expires stale retained damage
    /// by age, frame count, or unfocus, prunes emptied image atlas textures and unused backdrops,
    /// trims staging chunks, and demotes quiet upload shadows. After `5 s` without compilation
    /// (once pinned pipelines have settled), discards shader modules and DX12 blobs while keeping
    /// compiled pipelines warm.
    fn trim_unused(&mut self, resident: &mut rune_core::HashMap<u64, u64>, images: &ImageAtlas) {
        if let Some(h) = super::hooks::get() {
            (h.trim_unused_layers_pre)(self, resident);
        }
        let now = rune_core::time::now();
        let bpp = self.layer_format().block_copy_size(None).map_or(4, u64::from);
        self.trim_damage_active_at(now);
        let trimmed_unfocused = self.trim_unfocused_resources(now);
        self.prune_images(images);
        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_gpu_budget_active() && !self.uploads.block_images.standalone_textures.is_empty() {
            crate::upload::worker::touch_active_for_device(self.device_key.as_u64(), &images.active_gpu_slot_ptrs(), now);
        }
        if let Some(h) = super::hooks::get() {
            (h.trim_unused_layers_post)(self, bpp, trimmed_unfocused);
        }
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.forget_descriptors();
        }
        if !self.backdrop_used {
            self.backdrops.clear();
            if let Some(blur) = &mut self.backdrop_blur {
                blur.give_back();
            }
        } else {
            self.drop_inactive_backdrops();
        }
        if self.backdrop_blur.as_deref().is_some_and(crate::layers_core::BackdropBlurBackend::is_idle) {
            drop(self.backdrop_blur.take());
        }
        self.trim_scaled_pad_scratch();
        self.shrink_idle_text_textures();
        self.uploads.trim_oversized();
        #[cfg(not(target_arch = "wasm32"))]
        let startup_settled = self.pinned.is_some()
            && !self.pinned_building.is_building()
            && self.effect_warm.is_settled_for_trim();
        #[cfg(target_arch = "wasm32")]
        let startup_settled = true;
        if startup_settled && let Some(cache) = self.shader_cache_for_trim() {
            cache.trim_shader_modules(now, |effect| self.apply_shader_purge(effect));
        }
        let demoted = self.uploads.trim_unused_shadow(now);
        #[cfg(not(target_arch = "wasm32"))]
        if demoted {
            self.clear_damage_loop_units();
        }
        #[cfg(target_arch = "wasm32")]
        let _ = demoted;
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_lcd_workers();
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_compact_glyph_workers();
        self.trim_unused_volatile_at_rest();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Frees the staging chunks kept for reuse (`window::rest`, out of sight only: the next
    /// frame's uploads would make new ones).
    fn trim_uploads(&self) {
        self.uploads.trim();
        self.sync_staging_cpu_gauge();
    }

    /// Whether any recyclable oversized upload chunks are in flight on the GPU.
    fn has_oversized_uploads_in_flight(&self) -> bool {
        self.uploads.has_oversized_in_flight()
    }

    /// Test-only: number of spare layer targets currently parked for reuse.
    #[cfg(any(test, feature = "test-hooks"))]
    fn spare_layers(&self) -> usize {
        self.layers.fx.layers_ref().map_or(0, |fx| fx.spare.len())
    }

    fn sync_resident_caches(&self, out: &mut rune_core::HashMap<u64, u64>) {
        if !out.is_empty() {
            out.clear();
        }
        let Some(fx) = self.layers.fx.layers_ref() else { return };
        for t in fx.targets.iter().flatten().chain(fx.retained.iter()) {
            if let Some((node, sig)) = t.cache
                && !t.image_invalidated && super::filter::target_cache_ready(t)
            {
                out.insert(node, sig);
            }
        }
        for al in &fx.tiled.active {
            if al.has_confirmed_tiles() && !al.has_stale_image() {
                out.insert(al.node, al.sig);
            }
        }
        for rt in &fx.tiled.retained {
            let incomplete = fx.tiled.active.iter().any(|al| al.node == rt.key.node && !al.complete);
            if rt.is_confirmed() && !rt.target.image_invalidated && !incomplete {
                out.entry(rt.key.node).or_insert(rt.key.sig);
            }
        }
    }

    fn layer_stats(&self) -> LayerStats { collect_layer_stats(self, false) }
}

/// Extra offscreen passes excluding uncached `Disposition::Render` targets whose encoded contents
/// are already confirmed on the GPU (used pre-`prepare_ui` by `UnchangedPresentBlit`).
#[doc(hidden)]
pub fn unconfirmed_extra_passes(renderer: &crate::Renderer) -> usize {
    collect_layer_stats(renderer, true).extra_passes
}

fn collect_layer_stats(renderer: &crate::Renderer, skip_confirmed: bool) -> LayerStats {
    let Some(fx) = renderer.layers.fx.layers_ref() else { return LayerStats::default() };
    let mut stats = LayerStats { allocations: fx.allocations, ..Default::default() };
    let allow_confirmed = skip_confirmed && !renderer.has_backdrop_blur();
    for (index, t) in fx.targets.iter().enumerate() {
        let Some(t) = t else { continue };
        stats.targets += 1;
        stats.bytes += <Renderer as crate::layers::LayersFxExt>::target_bytes(t);
        if let Some(Disposition::Render { rect, cache }) = fx.planner.dispositions.get(index).copied()
            && !super::encode::shader_in_place::shader_draws_in_place(renderer, index)
            && ((!t.skip_render
                && !(allow_confirmed && cache.is_none() && super::scan::reuse::render_target_confirmed_unchanged(renderer, fx, t, rect)))
                || (skip_confirmed && cache.is_none() && super::scan::reuse::target_spatial_stale(renderer, t)))
        {
            stats.extra_passes += 1
                + usize::from(t.shader.as_ref().is_some_and(element_shader::Scratch::active))
                + t.blur.as_ref().map_or(0, layer_blur::Scratch::passes);
        }
    }
    for t in &fx.retained {
        stats.targets += 1;
        stats.bytes += <Renderer as crate::layers::LayersFxExt>::target_bytes(t);
    }
    for al in &fx.tiled.active {
        for tile in &al.tiles {
            stats.targets += 1;
            stats.bytes += <Renderer as crate::layers::LayersFxExt>::target_bytes(&tile.target);
            stats.extra_passes += usize::from(tile.needs_render);
        }
    }
    for rt in &fx.tiled.retained {
        stats.targets += 1;
        stats.bytes += <Renderer as crate::layers::LayersFxExt>::target_bytes(&rt.target);
    }
    stats.bytes += fx.blur_pool.bytes();
    fx.blur_atlas.add_layer_stats(&mut stats);
    fx.scroll_fade_blur.add_layer_stats(&mut stats);
    fx.drop_shadow.add_layer_stats(&mut stats);
    if stats.extra_passes == 0 && spare::has_released_plan_target(fx) {
        stats.extra_passes = 1;
    }
    stats
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersRestFxExt {
    fn set_cache_budget(&mut self, p0: u64);
    fn cache_budget(&self) -> u64;
    fn drop_layer_pipelines_impl(&mut self, p0: bool);
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))]
    fn clear_layer_cache_tags(&mut self);
    fn drop_layer_blur_impl(&mut self);
    fn invalidate_layer_format(&mut self, p0: rune_gpu::TextureFormat);
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    fn report_pools(&self);
    fn backdrop_frame(&self, p0: (u32, u32), p1: bool) -> ([u32; 2], [u32; 2]);
    fn prepare_backdrops(&mut self, p0: &rune_gpu::Device, p1: (u32, u32), p2: bool);
    fn give_back(&mut self, p0: bool, p1: &mut rune_core::HashMap<u64, u64>, p2: &ImageAtlas) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn give_back_evicting_active(&mut self, p0: &mut rune_core::HashMap<u64, u64>, p1: &ImageAtlas) -> bool;
    #[cfg(target_os = "windows")]
    fn clear_dx12_shader_cache(p0: &rune_gpu::Device) -> usize;
    fn drop_shader_modules(&mut self);
    #[cfg(not(target_arch = "wasm32"))]
    fn release_pipeline_cache(&mut self);
    fn trim_unused(&mut self, p0: &mut rune_core::HashMap<u64, u64>, p1: &ImageAtlas);
    fn trim_uploads(&self);
    fn has_oversized_uploads_in_flight(&self) -> bool;
    #[cfg(any(test, feature = "test-hooks"))]
    fn spare_layers(&self) -> usize;
    fn sync_resident_caches(&self, p0: &mut rune_core::HashMap<u64, u64>);
    fn layer_stats(&self) -> LayerStats;
}

impl LayersRestSuperFxExt for crate::Renderer {

    fn drop_cached_hit_scratches(&mut self) {
        let Some(fx) = self.layers.fx.layers_mut() else { return };
        for (index, slot) in fx.targets.iter_mut().enumerate() {
            if matches!(fx.planner.dispositions.get(index), Some(Disposition::Cached { .. }))
                && let Some(t) = slot.as_mut()
            {
                t.blur = None;
                t.shader = None;
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(super) trait LayersRestSuperFxExt {
    fn drop_cached_hit_scratches(&mut self);
}

impl LayersRestPrivFxExt for crate::Renderer {

    fn drop_inactive_backdrops(&mut self) {
        let blur = &mut self.backdrop_blur;
        self.backdrops.retain(|bd| {
            let keep = bd.retention == pass::BackdropRetention::Active;
            if !keep && let Some(b) = blur.as_mut() {
                b.unbind_backdrop(bd.format);
            }
            keep
        });
        if !self.has_backdrop_blur()
            && let Some(blur) = &mut self.backdrop_blur
        {
            blur.drop_pyramid();
        }
    }



    fn give_back_inner(
        &mut self,
        all: bool,
        evict_active_caches: bool,
        resident: &mut rune_core::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        if let Some(h) = super::hooks::get() {
            (h.give_back_layers_pre)(self, all, evict_active_caches, resident);
        }
        let released_damage = if all { self.release_damage_retained() } else { self.trim_damage_idle() };
        self.release_gpu_timer();
        if all {
            if images.is_gpu_budget_active() {
                let _ = self.reset_drawn_frame_buffers_for_give_back();
                self.prune_images(images);
            } else {
                self.clear_images();
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let empty = Default::default();
                    let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &empty, rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            self.cancel_lcd_build();
            self.uploads.give_back_rect();
            self.uploads.give_back_instances();
        } else {
            self.prune_images(images);
            #[cfg(not(target_arch = "wasm32"))]
            if !images.is_gpu_budget_active() {
                let keep = images.active_gpu_slot_ptrs();
                let _ = crate::upload::worker::evict_stale_for_device(self.device_key.as_u64(), &keep, rune_core::time::now(), crate::upload::worker::REST_EVICT_STALE_AGE);
            }
            self.uploads.shrink_idle();
            #[cfg(not(target_arch = "wasm32"))]
            self.clear_damage_loop_units();
        }
        if let Some(h) = super::hooks::get() {
            (h.give_back_layers_post)(self, all);
        }
        if let Some(fx) = self.layers.fx.layers_mut() {
            fx.forget_descriptors();
        }
        // Drop backdrop copies and blur pyramid on both visible idle rest (`all == false`) and
        // hidden rest (`all == true`) so idle windows hold 0 backdrop/pyramid texture bytes. Keep
        // the lightweight `BackdropBlur` shell when a blur was active on screen (two-step contract).
        let had_active_blur = self.has_backdrop_blur();
        self.backdrops.clear();
        self.layers.scaled_pad = None;
        if let Some(blur) = &mut self.backdrop_blur {
            blur.give_back();
        }
        if all || (!had_active_blur && self.backdrop_blur.as_deref().is_some_and(crate::layers_core::BackdropBlurBackend::is_idle)) {
            drop(self.backdrop_blur.take());
        }
        crate::upload::drain_pending_head_drops();
        self.shrink_idle_text_textures();
        if !all {
            self.uploads.trim_oversized();
        }
        self.trim_unused_surfaces();
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_lcd_workers();
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_compact_glyph_workers();
        self.drop_shader_modules();
        #[cfg(not(target_arch = "wasm32"))]
        self.release_pipeline_cache();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
        released_damage
    }

    fn shader_cache_for_trim(&self) -> Option<crate::pipelines::cache::CacheHandle> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.pipeline_cache.as_ref()?.upgrade()
        }
        #[cfg(target_arch = "wasm32")]
        {
            crate::pipelines::cache::for_device(&self.live_device_for_trim()?)
        }
    }

    fn apply_shader_purge(&mut self, effect: ShaderEffect) {
        if effect == ShaderEffect::Keep {
            return;
        }
        self.shader = None;
        if let Some(blur) = &mut self.backdrop_blur {
            blur.drop_shader_module();
        }
        self.layers.drop_effect_shader_modules();
        #[cfg(target_os = "windows")]
        if effect == ShaderEffect::Purge
            && let Some(device) = self.live_device_for_trim()
        {
            Self::clear_dx12_shader_cache(&device);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersRestPrivFxExt {
    fn drop_inactive_backdrops(&mut self);
    fn give_back_inner(&mut self, p0: bool, p1: bool, p2: &mut rune_core::HashMap<u64, u64>, p3: &ImageAtlas) -> bool;
    fn shader_cache_for_trim(&self) -> Option<crate::pipelines::cache::CacheHandle>;
    fn apply_shader_purge(&mut self, p0: ShaderEffect);
}
