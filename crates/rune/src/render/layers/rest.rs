//! Layer pool memory reporting, rest/trim reclamation, backdrop sizing, and cache stats.

use super::plan::Disposition;
use super::*;

/// Warm spare layer target pool kept during periodic active soft trims (`Renderer::trim_unused`),
/// keeping menus and hovers instant without hoarding 16 MiB of old resize/popup targets forever.
#[cfg(not(target_arch = "wasm32"))]
const WARM_SPARE_BYTES: u64 = 4 * 1024 * 1024;
/// Drawn frames an unshown `El::cache` target stays warm before a periodic active soft trim drops it.
#[cfg(not(target_arch = "wasm32"))]
const RETAINED_TRIM_GRACE_FRAMES: u64 = 4;

impl Layers {
    /// Kept textures get the budget left after this frame's visible caches.
    pub(super) fn trim_retained(&mut self, active_bytes: u64) {
        let available = self.cache_budget.saturating_sub(active_bytes);
        let mut bytes: u64 = self.retained.iter().map(Renderer::target_bytes).sum();
        while bytes > available {
            let oldest = self.retained.iter().enumerate().min_by_key(|(_, t)| t.last_used).unwrap().0;
            let evicted = self.retained.swap_remove(oldest);
            bytes -= Renderer::target_bytes(&evicted);
        }
    }

    /// Keeps `t` for a later layer of its size, within `SPARE_BYTES`; targets larger than the cap
    /// drop directly without evicting smaller warm spares, then the least recently used go.
    pub(super) fn park(&mut self, mut t: Target) {
        if Renderer::target_bytes(&t) > SPARE_BYTES {
            return;
        }
        t.cache = None;
        t.clear_page_bindings();
        self.spare.push(t);
        self.trim_spare(SPARE_BYTES);
    }

    /// Drops spare targets that individually exceed `limit` first, then the least recently used
    /// until the pool holds at most `limit` bytes.
    pub(super) fn trim_spare(&mut self, limit: u64) {
        self.spare.retain(|t| Renderer::target_bytes(t) <= limit);
        let mut bytes: u64 = self.spare.iter().map(Renderer::target_bytes).sum();
        while bytes > limit {
            let oldest = self.spare.iter().enumerate().min_by_key(|(_, t)| t.last_used).unwrap().0;
            bytes -= Renderer::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub(in crate::render) fn clear_all(&mut self) {
        self.plan.clear();
        self.targets.clear();
        self.retained.clear();
        self.spare.clear();
        self.cache_render_pending.store(false, std::sync::atomic::Ordering::Relaxed);
    }

    /// Makes every blurred or shaded layer write its uniforms again on its next prepare.
    pub(in crate::render) fn forget_blur_uniforms(&mut self) {
        let targets = self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare);
        for t in targets {
            if let Some(blur) = t.blur.as_mut() { blur.forget_uniforms(); }
            if let Some(shader) = t.shader.as_mut() { shader.forget_uniforms(); }
        }
    }
}

impl Renderer {
    /// Maximum bytes of offscreen textures retained for [`El::cache`](crate::El::cache) subtrees
    /// before least-recently-used entries are evicted. Defaults to 32 MiB.
    pub fn set_cache_budget(&mut self, bytes: u64) {
        self.layers.cache_budget = bytes;
        self.layers.trim_retained(0);
    }

    /// Current [`El::cache`](crate::El::cache) texture memory budget in bytes.
    pub fn cache_budget(&self) -> u64 {
        self.layers.cache_budget
    }

    /// Drops the composite pipelines (`breaker`), and with `targets` every target, which no
    /// frame will draw into again.
    pub(in crate::render) fn drop_layer_pipelines(&mut self, targets: bool) {
        self.layers.pipelines.clear();
        if targets {
            self.layers.targets.clear();
            self.layers.retained.clear();
            self.layers.spare.clear();
        }
    }

    /// Clears `cache` identity tags on all live and retained layer targets while keeping their GPU
    /// textures allocated and warm (`window::warm_frame`), so a CPU-elided cached scope drawn offscreen
    /// during warm-up cannot poison the GPU cache with an empty texture.
    #[cfg(any(target_os = "linux", target_os = "windows", test))]
    pub(crate) fn clear_layer_cache_tags(&mut self) {
        for t in self.layers.targets.iter_mut().flatten().chain(&mut self.layers.retained) {
            t.cache = None;
        }
    }

    /// Drops the layer blur's pipelines and every target's blur scratch (`breaker`).
    pub(in crate::render) fn drop_layer_blur(&mut self) {
        self.layers.blur = None;
        for t in self.layers.targets.iter_mut().flatten().chain(&mut self.layers.retained).chain(&mut self.layers.spare) { t.blur = None; }
    }

    /// With `alloc-sites` (a measuring build), the heap dump's `rune-gpu` section lists what this
    /// renderer's pools hold after its latest frame or rest, as `<pool> <count> <bytes>`.
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub(in crate::render) fn report_pools(&self) {
        static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        static ONCE: std::sync::Once = std::sync::Once::new();
        fn texture_bytes(t: &wgpu::Texture) -> u64 {
            let block = u64::from(t.format().block_copy_size(None).unwrap_or(4));
            (0..t.mip_level_count()).map(|m| u64::from((t.width() >> m).max(1)) * u64::from((t.height() >> m).max(1)) * block).sum()
        }
        let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
            let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
            format!("{name} {n} {bytes}\n")
        };
        let l = &self.layers;
        let out = [
            pool("layer-live", &mut l.targets.iter().flatten().filter(|t| t.cache.is_none()).map(Self::target_bytes)),
            pool("layer-cache-live", &mut l.targets.iter().flatten().filter(|t| t.cache.is_some()).map(Self::target_bytes)),
            pool("layer-retained", &mut l.retained.iter().map(Self::target_bytes)),
            pool("layer-spare", &mut l.spare.iter().map(Self::target_bytes)),
            pool("backdrops", &mut self.backdrops.iter().map(|b| texture_bytes(&b.texture))),
            pool("glyph-atlas", &mut std::iter::once(&self.atlas).chain(self.atlas_pages.iter().map(|p| &p.0)).map(texture_bytes)),
            pool("image-pages", &mut self.images.iter().flatten().map(|p| texture_bytes(&p.0))),
        ].concat();
        *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = out;
        ONCE.call_once(|| procwatch::alloc::sites::contribute("rune-gpu", || POOLS.lock().unwrap_or_else(|e| e.into_inner()).clone()));
    }

    /// Where this frame's pooled backdrop copies sit in the window and their size, in device
    /// pixels. An effect that reads what is below it reads a copy of the whole target, at the
    /// target's own size. Blurs alone read only their regions: the copies hold those, in whole
    /// steps so a region that grows or moves by a few pixels makes no texture, and a texture
    /// stays while it holds them and isn't four times their area. (A frosted pill in a
    /// 2560x1440 window keeps kilobytes where two copies of the window were 43 MB.)
    pub(in crate::render) fn backdrop_frame(&self, (vw, vh): (u32, u32)) -> ([u32; 2], [u32; 2]) {
        let mut reads: Option<[u32; 4]> = None;
        for (at, i) in &self.effects {
            let is_blur = i.kind() == Some(Kind::BackdropBlur);
            if !is_blur && i.params[0] == 0.0 {
                continue;
            }
            if self.effect_target(*at).is_none() {
                continue;
            }
            let rect = if is_blur {
                let Some(plan) = backdrop_blur::plan_region(i, (vw, vh)) else { continue };
                let r = plan.region;
                [r[0].floor().max(0.0) as u32, r[1].floor().max(0.0) as u32, (r[2].ceil().max(0.0) as u32).min(vw), (r[3].ceil().max(0.0) as u32).min(vh)]
            } else {
                return ([0, 0], [vw.max(1), vh.max(1)]);
            };
            reads = Some(match reads {
                Some(b) => [b[0].min(rect[0]), b[1].min(rect[1]), b[2].max(rect[2]), b[3].max(rect[3])],
                None => rect,
            });
        }
        let b = reads.unwrap_or([0, 0, 1, 1]);
        let need = [b[2].saturating_sub(b[0]), b[3].saturating_sub(b[1])].map(|v| v.max(1).next_multiple_of(pass::BACKDROP_STEP));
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
            Some(have) if have[0] >= need[0] && have[1] >= need[1] && area(have) <= area(need).saturating_mul(4) => have,
            _ => need,
        };
        ([b[0], b[1]], size)
    }

    /// Ensures pooled backdrop copies exist only for target formats that have an active, visible
    /// backdrop-reading effect this frame (`effect_target` skips effects inside hidden or cached
    /// layers, and off-viewport `BackdropBlur` records are ignored). `layers::FORMAT`
    /// (`Rgba16Float`, 8 B/px) is pooled only when an effect renders inside an isolated layer, when
    /// `self.format == layers::FORMAT`, or when a caller explicitly registered `layers::FORMAT` via
    /// `add_format` / `set_format` — not merely because an isolated layer ran earlier and left
    /// `layers::FORMAT` in `self.extra`. Unused copies age out via [`pass::BackdropRetention`],
    /// unbinding their `BackdropBlur` source bind groups so `wgpu` releases the GPU textures.
    pub(in crate::render) fn prepare_backdrops(&mut self, device: &wgpu::Device, viewport: (u32, u32)) {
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
                Some((None, _)) => main_used = true,
                None => {}
            }
        }
        self.backdrop_used = main_used || layer_used;
        let main_format = self.format;
        let explicit_layer_target = self.layers.explicit_layer_format_target;
        if self.backdrop_used {
            // Every active pooled copy holds the same part of the window, so a backdrop reads the
            // same texels whichever format its pass draws in.
            let (origin, size) = self.backdrop_frame(viewport);
            if main_used {
                self.ensure_backdrop(device, main_format, origin, size);
                for index in 0..self.extra.len() {
                    let fmt = self.extra[index].0;
                    if fmt != layers::FORMAT || explicit_layer_target {
                        self.ensure_backdrop(device, fmt, origin, size);
                    }
                }
            }
            if layer_used {
                self.ensure_backdrop(device, layers::FORMAT, origin, size);
            }
        }
        let extra = &self.extra;
        let blur = &mut self.backdrop_blur;
        self.backdrops.retain_mut(|bd| {
            let is_main_extra = (bd.format != layers::FORMAT || explicit_layer_target)
                && extra.iter().any(|(f, _)| *f == bd.format);
            let needed = (main_used && (bd.format == main_format || is_main_extra))
                || (layer_used && bd.format == layers::FORMAT);
            if needed {
                return true;
            }
            let keep = bd.retention.step(pass::BackdropRetentionEvent::Unused)
                == pass::BackdropRetentionEffect::Keep;
            if !keep && let Some(b) = blur.as_mut() {
                b.unbind_backdrop(bd.format);
            }
            keep
        });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn drop_inactive_backdrops(&mut self) {
        let blur = &mut self.backdrop_blur;
        self.backdrops.retain(|bd| {
            let keep = bd.retention == pass::BackdropRetention::Active;
            if !keep && let Some(b) = blur.as_mut() {
                b.unbind_backdrop(bd.format);
            }
            keep
        });
        if !self.has_backdrop_blur() && let Some(blur) = &mut self.backdrop_blur {
            blur.drop_pyramid();
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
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

    /// What a window at rest gives back (`window::rest`): every spare target (the first menu,
    /// hover or session after it makes its own again, within a frame's run-to-run spread on an
    /// Iris Xe), cache textures no layer drew last frame, GPU textures of image atlas pages that
    /// `ImageAtlas::rest` already freed, and the backdrop copies and blur pyramid when the last
    /// frame read none. With `all`, also the scratch targets of this screen's layers, every image
    /// atlas texture (recreated from `ImageAtlas` on the next `upload_images`), the retained
    /// partial-damage frame texture, the glyph atlas rectangle scratch, and its backdrop copies,
    /// which its next frame makes again (a
    /// few ms on an integrated GPU). It keeps the
    /// textures of caches on screen, which the last frame's instances name instead of their
    /// contents, and takes the ones it drops out of `resident`, so their next frame paints them.
    /// What no submission still uses is freed here; the rest when the device next polls.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn give_back(&mut self, all: bool, resident: &mut std::collections::HashMap<u64, u64>, images: &ImageAtlas) {
        for t in self.layers.retained.drain(..) {
            if let Some((node, _)) = t.cache { resident.remove(&node); }
        }
        self.layers.trim_spare(0);
        if all {
            for slot in &mut self.layers.targets {
                if slot.as_ref().is_some_and(|t| t.cache.is_none()) { *slot = None; }
            }
            self.clear_images();
            self.release_damage_retained();
            self.uploads.give_back_rect();
        } else {
            self.prune_images(images);
        }
        self.drop_cached_hit_scratches();
        // The backdrop copies and the blur pyramid: out of sight, or when the last frame read
        // none (a session's jump button had blurred what was under it, and Home doesn't). When
        // only a subset of formats stayed active (for example a layer-scoped blur closed while a
        // root blur remained), drop the inactive format copies and any unused blur pyramid.
        if all || !self.backdrop_used {
            self.backdrops.clear();
            if let Some(blur) = &mut self.backdrop_blur { blur.give_back(); }
        } else {
            self.drop_inactive_backdrops();
        }
        if !all {
            self.uploads.trim_oversized();
        }
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Periodic soft trim during sustained active drawing (`RestEffect::TrimUnused`): drops
    /// unshown `El::cache` textures untouched for at least [`RETAINED_TRIM_GRACE_FRAMES`] frames
    /// (removing evicted nodes from `resident`), releases dead blur/shader scratches on retained,
    /// cached-hit, and parked targets, trims spare layer targets down to [`WARM_SPARE_BYTES`]
    /// (4 MiB instead of draining to 0 mid-animation), prunes GPU textures for image atlas pages
    /// emptied by `ImageAtlas::trim_unused`, clears inactive backdrop copies and any unused blur
    /// pyramid, and trims oversized staging chunks.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_unused(&mut self, resident: &mut std::collections::HashMap<u64, u64>, images: &ImageAtlas) {
        let stamp = self.layers.frame_stamp;
        self.layers.retained.retain(|t| {
            let keep = stamp.saturating_sub(t.last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if !keep && let Some((node, _)) = t.cache { resident.remove(&node); }
            keep
        });
        for t in self.layers.retained.iter_mut().chain(&mut self.layers.spare) {
            t.blur = None;
            t.shader = None;
        }
        self.drop_cached_hit_scratches();
        self.layers.trim_spare(WARM_SPARE_BYTES);
        self.prune_images(images);
        if !self.backdrop_used {
            self.backdrops.clear();
            if let Some(blur) = &mut self.backdrop_blur { blur.give_back(); }
        } else {
            self.drop_inactive_backdrops();
        }
        self.uploads.trim_oversized();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Frees the staging chunks kept for reuse (`window::rest`, out of sight only: the next
    /// frame's uploads would make new ones).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_uploads(&self) {
        self.uploads.trim();
    }

    /// Whether any recyclable oversized (> 4 MiB) upload chunks are in flight on the GPU.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn has_oversized_uploads_in_flight(&self) -> bool {
        self.uploads.has_oversized_in_flight()
    }

    /// Test-only: number of spare layer targets currently parked for reuse.
    #[cfg(test)]
    pub(crate) fn spare_layers(&self) -> usize {
        self.layers.spare.len()
    }

    pub(in crate::render) fn sync_resident_caches(&self, out: &mut std::collections::HashMap<u64, u64>) {
        if !out.is_empty() {
            out.clear();
        }
        for t in self.layers.targets.iter().flatten().chain(self.layers.retained.iter()) {
            if let Some((node, sig)) = t.cache {
                out.insert(node, sig);
            }
        }
    }

    pub fn layer_stats(&self) -> LayerStats {
        let mut stats = LayerStats { allocations: self.layers.allocations, ..Default::default() };
        for (index, t) in self.layers.targets.iter().enumerate() {
            let Some(t) = t else { continue };
            stats.targets += 1;
            stats.bytes += Self::target_bytes(t);
            if matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Render { .. })) {
                stats.extra_passes += 1
                    + usize::from(t.shader.as_ref().is_some_and(element_shader::Scratch::active))
                    + t.blur.as_ref().map_or(0, layer_blur::Scratch::passes);
            }
        }
        for t in &self.layers.retained {
            stats.targets += 1;
            stats.bytes += Self::target_bytes(t);
        }
        stats
    }
}