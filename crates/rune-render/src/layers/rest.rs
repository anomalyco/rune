//! Layer pool memory reporting, rest/trim reclamation, backdrop sizing, and cache stats.

mod hazards;
mod purge;
mod residency;
mod spare;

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
    pub fn trim_retained(&mut self, active_bytes: u64) {
        self.trim_retained_with_count(active_bytes, 0);
    }

    /// Keeps `t` for a later layer of its size, within `limit`; targets larger than `limit`
    /// drop directly without evicting smaller warm spares, then the least recently used go.
    pub fn park(&mut self, mut t: Target, limit: u64) {
        if Renderer::target_bytes(&t) > limit {
            return;
        }
        self.slabs.reset_slot(t.slab_slot.index());
        t.recycle();
        self.spare.push(t);
        self.trim_spare(limit);
    }

    /// Drops spare targets that individually exceed `limit` first, then the least recently used
    /// until the pool holds at most `limit` bytes.
    pub fn trim_spare(&mut self, limit: u64) {
        self.spare.retain(|t| Renderer::target_bytes(t) <= limit);
        let mut bytes: u64 = self.spare.iter().map(Renderer::target_bytes).sum();
        let max_targets = self.spare_policy.max_targets;
        while bytes > limit || self.spare.len() > max_targets {
            let oldest = self
                .spare
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| (t.last_used, std::cmp::Reverse(t.slab_slot.index())))
                .unwrap()
                .0;
            bytes -= Renderer::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub fn clear_all(&mut self) {
        self.plan.clear();
        self.inline_cutouts.clear();
        self.targets.clear();
        self.retained.clear();
        self.tiled.clear();
        self.scroll_fade_blur.release_targets();
        self.drop_shadow.release_targets();
        self.blur_atlas.release_targets();
        self.release_blur_pool();
        self.spare.clear();
        self.slabs.clear();
        self.hazards.clear();
        self.top_scopes = Vec::new();
        self.plan_guard = None;
        self.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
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

impl Renderer {
    /// Maximum bytes of offscreen textures retained for `El::cache` subtrees
    /// before least-recently-used entries are evicted. Defaults to 16 MiB on 4 B/px SDR and
    /// 32 MiB on 8 B/px HDR/10-bit surfaces.
    pub fn set_cache_budget(&mut self, bytes: u64) {
        self.layers.budget_sync = BudgetSync::Explicit;
        self.layers.cache_budget = bytes;
        self.layers.trim_retained(0);
    }

    /// Current `El::cache` texture memory budget in bytes.
    pub fn cache_budget(&self) -> u64 {
        match self.layers.budget_sync {
            BudgetSync::Default(applied) if self.layers.cache_budget == applied => {
                let bpp = self.layer_format().block_copy_size(None).map_or(BUDGET_REF_BPP, u64::from);
                default_cache_budget_for_bpp(bpp)
            }
            _ => self.layers.cache_budget,
        }
    }

    /// Drops the composite pipelines (`breaker`), and with `targets` every target, which no
    /// frame will draw into again.
    pub fn drop_layer_pipelines(&mut self, targets: bool) {
        self.layers.pipelines.clear();
        self.layers.blend_pipelines.clear();
        self.layers.affine = None;
        self.layers.mask = None;
        self.layers.cutout = None;
        self.layers.motion_blur = None;
        self.layers.scroll_fade_blur.pipelines = None;
        self.layers.drop_shadow.pipelines = None;
        self.layers.blur_atlas.pipelines = None;
        if self.breakers.blur_atlas.working() {
            self.breakers.blur_atlas = breaker::Health::Untried;
        }
        if targets {
            self.layers.targets.clear();
            self.layers.retained.clear();
            self.layers.tiled.clear();
            self.layers.scroll_fade_blur.release_targets();
            self.layers.drop_shadow.release_targets();
            self.layers.blur_atlas.release_targets();
            self.layers.release_blur_pool();
            self.layers.spare.clear();
            self.layers.slabs.clear();
        }
        self.sync_layers_and_staging_gauges();
    }

    /// Clears `cache` identity tags on all live and retained layer targets while keeping their GPU
    /// textures allocated and warm (`window::warm_frame`), so a CPU-elided cached scope drawn offscreen
    /// during warm-up cannot poison the GPU cache with an empty texture.
    #[cfg(any(target_os = "linux", target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn clear_layer_cache_tags(&mut self) {
        for t in self.layers.targets.iter_mut().flatten().chain(&mut self.layers.retained) {
            t.cache = None;
            t.invalidate_render_reuse();
        }
        self.layers.forget_descriptors();
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        self.layers
            .clear_tiled_cache_tags(self.layers.spare_policy.max_bytes_for_bpp(bpp));
    }

    /// Drops the layer blur's pipelines and every target's blur scratch (`breaker`).
    pub fn drop_layer_blur(&mut self) {
        self.layers.blur = None;
        self.layers.blur_atlas.clear_all();
        if self.breakers.blur_atlas.working() {
            self.breakers.blur_atlas = breaker::Health::Untried;
        }
        self.layers.release_blur_pool();
        for t in self.layers.targets.iter_mut().flatten().chain(&mut self.layers.retained).chain(&mut self.layers.spare)
        {
            t.blur = None;
        }
    }

    /// Drops pooled layer targets, blur pyramids, and format-dependent effect pipelines after a
    /// surface-format or `srgb_blend` switch changed `self.layer_format()` from `old_layer_fmt`.
    pub fn invalidate_layer_format(&mut self, old_layer_fmt: wgpu::TextureFormat) {
        self.disarm_pose();
        self.layers.plan.clear();
        self.layers.inline_cutouts.clear();
        self.layers.planner.dispositions.clear();
        self.layers.targets.clear();
        self.layers.retained.clear();
        self.layers.tiled.clear();
        self.layers.scroll_fade_blur.clear_all();
        self.layers.drop_shadow.clear_all();
        self.layers.blur_atlas.clear_all();
        self.layers.spare.clear();
        self.layers.slabs.clear();
        self.layers.hazards.clear();
        self.layers.top_scopes = Vec::new();
        self.layers.plan_guard = None;
        self.layers.pipelines.clear();
        self.layers.blend_pipelines.clear();
        self.layers.additive = None;
        self.layers.blur = None;
        self.layers.release_blur_pool();
        self.layers.element_shaders = None;
        self.element_shader_worker.cancel_pending();
        self.layers.mask = None;
        self.layers.cutout = None;
        self.layers.motion_blur = None;
        self.layers.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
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
    pub fn report_pools(&self) {
        static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        static ONCE: std::sync::Once = std::sync::Once::new();
        let texture_bytes = super::residency::texture_logical_bytes;
        let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
            let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
            format!("{name} {n} {bytes}\n")
        };
        let l = &self.layers;
        let out = [
            pool("layer-live", &mut l.targets.iter().flatten().filter(|t| t.cache.is_none()).map(Self::target_bytes)),
            pool(
                "layer-cache-live",
                &mut l
                    .targets
                    .iter()
                    .flatten()
                    .filter(|t| t.cache.is_some())
                    .chain(l.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|t| &t.target)))
                    .map(Self::target_bytes),
            ),
            pool(
                "layer-retained",
                &mut l.retained.iter().chain(l.tiled.retained.iter().map(|rt| &rt.target)).map(Self::target_bytes),
            ),
            pool("layer-spare", &mut l.spare.iter().map(Self::target_bytes)),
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
    pub fn backdrop_frame(&self, (vw, vh): (u32, u32), cull_root_blurs: bool) -> ([u32; 2], [u32; 2]) {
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
    pub fn prepare_backdrops(&mut self, device: &wgpu::Device, viewport: (u32, u32), cull_root_blurs: bool) {
        let mut main_used = false;
        let mut layer_used = false;
        for &(at, ref i) in &self.effects {
            let is_blur = i.kind() == Some(Kind::BackdropBlur);
            if !is_blur && i.params[0] == 0.0 {
                continue;
            }
            if is_blur && backdrop_blur::plan_region(i, viewport).is_none() {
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
    }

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

    fn drop_cached_hit_scratches(&mut self) {
        for (index, slot) in self.layers.targets.iter_mut().enumerate() {
            if matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Cached { .. }))
                && let Some(t) = slot.as_mut()
            {
                t.blur = None;
                t.shader = None;
            }
        }
    }

    /// What a window at rest gives back (`window::rest`): every spare target, cache textures no
    /// layer drew last frame, GPU textures of emptied image atlas pages, the retained partial-damage
    /// frame texture across all platforms (non-blocking — keeping blit/clear pipelines cached),
    /// shared layer buffer slabs when zero targets remain, and idle backdrop copies, blur pyramids,
    /// and `BackdropBlur` persistent handles. With `all`, also drops active uncached layer targets,
    /// every image atlas texture, and glyph/instance scratch; on `wasm32`, `all` additionally evicts
    /// every active monolithic and tiled `El::cache` target so background tabs drop GPU render
    /// targets under iOS Safari/WebKit Jetsam ceilings. Evicted cache nodes are removed from
    /// `resident`.
    pub fn give_back(
        &mut self,
        all: bool,
        resident: &mut std::collections::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.give_back_inner(all, cfg!(target_arch = "wasm32") && all, resident, images)
    }

    /// Test hook exercising the `wasm32` full-eviction `give_back(true)` path on native targets.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn give_back_evicting_active(
        &mut self,
        resident: &mut std::collections::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.give_back_inner(true, true, resident, images)
    }

    fn give_back_inner(
        &mut self,
        all: bool,
        evict_active_caches: bool,
        resident: &mut std::collections::HashMap<u64, u64>,
        images: &ImageAtlas,
    ) -> bool {
        self.mark_idle_layer_pools_volatile();
        for t in self.layers.retained.drain(..) {
            if let Some((node, _)) = t.cache {
                resident.remove(&node);
            }
        }
        for rt in self.layers.tiled.retained.drain(..) {
            resident.remove(&rt.key.node);
        }
        self.layers.trim_spare(0);
        #[cfg(not(target_arch = "wasm32"))]
        let released_damage = if all { self.release_damage_retained() } else { self.trim_damage_idle() };
        #[cfg(target_arch = "wasm32")]
        let released_damage = if all {
            let had_damage = self.retained_damage_residency().is_some();
            self.release_damage_copy();
            had_damage
        } else {
            false
        };
        self.release_gpu_timer();
        if all {
            if evict_active_caches {
                for slot in self.layers.targets.drain(..) {
                    if let Some((node, _)) = slot.and_then(|t| t.cache) {
                        resident.remove(&node);
                    }
                }
                for al in self.layers.tiled.active.drain(..) {
                    resident.remove(&al.node);
                }
                self.layers.tiled.by_layer.clear();
                self.layers.plan.clear();
                self.layers.inline_cutouts.clear();
                self.layers.planner.dispositions.clear();
                self.layers.hazards.clear();
                self.layers.top_scopes = Vec::new();
                self.layers.plan_guard = None;
                self.layers.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
            } else {
                for slot in &mut self.layers.targets {
                    if slot.as_ref().is_some_and(|t| t.cache.is_none()) {
                        *slot = None;
                    } else if let Some(t) = slot.as_mut() {
                        if !t.cached_images.is_empty() {
                            if let Some((node, _)) = t.cache.take() {
                                resident.remove(&node);
                            }
                            *slot = None;
                        } else {
                            t.blur = None;
                        }
                    }
                }
                let _ = self.layers.tiled.evict_image_backed_active(Some(resident));
            }
            self.layers.scroll_fade_blur.release_targets();
            self.layers.drop_shadow.release_targets();
            self.layers.blur_atlas.release_targets();
            self.layers.release_blur_pool();
            if images.is_gpu_budget_active() {
                let _ = self.reset_drawn_frame_buffers_for_give_back();
                self.prune_images(images);
            } else {
                self.clear_images();
                #[cfg(not(target_arch = "wasm32"))]
                {
                    let empty = std::collections::HashSet::new();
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
            self.layers.blur_atlas.scratch.clear_and_shrink();
            #[cfg(not(target_arch = "wasm32"))]
            self.clear_damage_loop_units();
        }
        self.trim_layer_slabs();
        self.drop_cached_hit_scratches();
        if !self.layers.has_active_render_blur() {
            self.layers.release_blur_pool();
        }
        self.layers.forget_descriptors();
        // Drop backdrop copies and blur pyramid on both visible idle rest (`all == false`) and
        // hidden rest (`all == true`) so idle windows hold 0 backdrop/pyramid texture bytes. Keep
        // the lightweight `BackdropBlur` shell when a blur was active on screen (two-step contract).
        let had_active_blur = self.has_backdrop_blur();
        self.backdrops.clear();
        if let Some(blur) = &mut self.backdrop_blur {
            blur.give_back();
        }
        if all || (!had_active_blur && self.backdrop_blur.as_ref().is_some_and(backdrop_blur::BackdropBlur::is_idle)) {
            drop(self.backdrop_blur.take());
        }
        crate::upload::drain_pending_head_drops();
        self.shrink_idle_text_textures();
        if !all {
            self.uploads.trim_oversized();
        }
        self.disarm_pose();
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

    /// Releases `wgpu-hal`'s internal DX12 HLSL/blob `shader_cache` on Windows so compiled
    /// HLSL source strings and `ID3DBlob`/`IDxcBlob` COM buffers do not stay pinned at rest.
    /// Already-compiled `ID3D12PipelineState` objects remain valid.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    pub fn clear_dx12_shader_cache(device: &wgpu::Device) -> usize {
        // SAFETY: borrows the live DX12 HAL device for the duration of this call only;
        // `clear_shader_cache` swaps out its mutex-guarded map and drops COM blobs outside the lock
        // without invalidating `wgpu`'s device state, pipelines, or ownership invariants.
        unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }.map_or(0, |hal| hal.clear_shader_cache())
    }

    /// Drops retained `wgpu::ShaderModule` handles on this renderer, its lazy layer effect
    /// pipelines, and its device pipeline cache (keeping compiled `RenderPipeline`s and layouts
    /// warm). On Windows DX12, clears `wgpu-hal`'s shader cache.
    pub fn drop_shader_modules(&mut self) {
        if let Some(cache) = self.shader_cache_for_trim() {
            cache.drop_shader_modules();
        }
        self.apply_shader_purge(ShaderEffect::Purge);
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

    /// Releases persistent Vulkan `wgpu::PipelineCache` and Apple Metal's `builtin_native.metallib`
    /// at idle rest (`give_back`) or park (`clear_for_park`), never during active `trim_unused`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn release_pipeline_cache(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos"))]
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
    pub fn trim_unused(&mut self, resident: &mut std::collections::HashMap<u64, u64>, images: &ImageAtlas) {
        let stamp = self.layers.frame_stamp;
        self.layers.retained.retain(|t| {
            let keep = stamp.saturating_sub(t.last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if !keep && let Some((node, _)) = t.cache {
                resident.remove(&node);
            }
            keep
        });
        self.layers.tiled.retained.retain(|rt| {
            let keep = stamp.saturating_sub(rt.target.last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if !keep {
                resident.remove(&rt.key.node);
            }
            keep
        });
        for t in self.layers.retained.iter_mut().chain(&mut self.layers.spare) {
            t.blur = None;
            t.shader = None;
        }
        self.drop_cached_hit_scratches();
        if !self.layers.blur_atlas.has_active() {
            self.layers.blur_atlas.release_targets();
        }
        if !self.layers.has_active_render_blur() {
            self.layers.release_blur_pool();
        }
        let now = rune_core::time::now();
        let bpp = self.layer_format().block_copy_size(None).map_or(4, u64::from);
        if !self.trim_unfocused_resources(now) {
            self.layers.trim_spare_aged(
                stamp,
                self.layers.spare_policy.trim_grace_frames,
                WARM_SPARE_TARGETS,
                warm_spare_bytes(bpp),
            );
        }
        self.prune_images(images);
        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_gpu_budget_active() && !self.uploads.block_images.standalone_textures.is_empty() {
            crate::upload::worker::touch_active_for_device(self.device_key.as_u64(), &images.active_gpu_slot_ptrs(), now);
        }
        self.trim_layer_slabs();
        self.layers.forget_descriptors();
        if !self.backdrop_used {
            self.backdrops.clear();
            if let Some(blur) = &mut self.backdrop_blur {
                blur.give_back();
            }
        } else {
            self.drop_inactive_backdrops();
        }
        if self.backdrop_blur.as_ref().is_some_and(backdrop_blur::BackdropBlur::is_idle) {
            drop(self.backdrop_blur.take());
        }
        self.shrink_idle_text_textures();
        self.disarm_pose();
        self.uploads.trim_oversized();
        #[cfg(not(target_arch = "wasm32"))]
        let startup_settled = self.pinned.is_some()
            && !self.pinned_building.is_building()
            && matches!(
                self.effect_warm.state,
                crate::effect_warm::State::Ready(_) | crate::effect_warm::State::Consumed
            );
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
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_lcd_workers();
        #[cfg(not(target_arch = "wasm32"))]
        self.reap_compact_glyph_workers();
        self.trim_metal_spares_at_rest();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Frees the staging chunks kept for reuse (`window::rest`, out of sight only: the next
    /// frame's uploads would make new ones).
    pub fn trim_uploads(&self) {
        self.uploads.trim();
        self.sync_staging_cpu_gauge();
    }

    /// Whether any recyclable oversized upload chunks are in flight on the GPU.
    pub fn has_oversized_uploads_in_flight(&self) -> bool {
        self.uploads.has_oversized_in_flight()
    }

    /// Test-only: number of spare layer targets currently parked for reuse.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn spare_layers(&self) -> usize {
        self.layers.spare.len()
    }

    pub fn sync_resident_caches(&self, out: &mut std::collections::HashMap<u64, u64>) {
        if !out.is_empty() {
            out.clear();
        }
        for t in self.layers.targets.iter().flatten().chain(self.layers.retained.iter()) {
            if let Some((node, sig)) = t.cache {
                out.insert(node, sig);
            }
        }
        for al in &self.layers.tiled.active {
            if al.complete {
                out.insert(al.node, al.sig);
            }
        }
        for rt in &self.layers.tiled.retained {
            let incomplete = self.layers.tiled.active.iter().any(|al| al.node == rt.key.node && !al.complete);
            if !incomplete {
                out.entry(rt.key.node).or_insert(rt.key.sig);
            }
        }
    }

    pub fn layer_stats(&self) -> LayerStats {
        let mut stats = LayerStats { allocations: self.layers.allocations, ..Default::default() };
        for (index, t) in self.layers.targets.iter().enumerate() {
            let Some(t) = t else { continue };
            stats.targets += 1;
            stats.bytes += Self::target_bytes(t);
            if matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Render { .. })) && !t.skip_render
            {
                stats.extra_passes += 1
                    + usize::from(t.shader.as_ref().is_some_and(element_shader::Scratch::active))
                    + t.blur.as_ref().map_or(0, layer_blur::Scratch::passes);
            }
        }
        for t in &self.layers.retained {
            stats.targets += 1;
            stats.bytes += Self::target_bytes(t);
        }
        for al in &self.layers.tiled.active {
            for tile in &al.tiles {
                stats.targets += 1;
                stats.bytes += Self::target_bytes(&tile.target);
                stats.extra_passes += usize::from(tile.needs_render);
            }
        }
        for rt in &self.layers.tiled.retained {
            stats.targets += 1;
            stats.bytes += Self::target_bytes(&rt.target);
        }
        stats.bytes += self.layers.blur_pool.bytes();
        self.layers.blur_atlas.add_layer_stats(&mut stats);
        self.layers.scroll_fade_blur.add_layer_stats(&mut stats);
        self.layers.drop_shadow.add_layer_stats(&mut stats);
        stats
    }
}
