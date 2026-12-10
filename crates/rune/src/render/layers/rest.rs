//! Layer pool memory reporting, rest/trim reclamation, backdrop sizing, and cache stats.

use super::plan::Disposition;
use super::*;

/// Warm spare layer target pool kept during periodic active soft trims (`Renderer::trim_unused`),
/// keeping menus and hovers instant without hoarding 8 MiB (SDR) / 16 MiB (HDR) of old resize/popup targets forever.
#[cfg(not(target_arch = "wasm32"))]
const WARM_SPARE_BYTES: u64 = 4 * 1024 * 1024;
/// Drawn frames an unshown `El::cache` target stays warm before a periodic active soft trim drops it.
#[cfg(not(target_arch = "wasm32"))]
const RETAINED_TRIM_GRACE_FRAMES: u64 = 4;

impl Layers {
    /// Kept textures get the budget left after this frame's visible caches (and at most `MAX_RETAINED_TARGETS`).
    pub(super) fn trim_retained(&mut self, active_bytes: u64) {
        self.trim_retained_with_count(active_bytes, 0);
    }

    /// Transforms local-space `[x0, y0, x1, y1]` edges through `start` and every active isolated
    /// ancestor's `+3σ` blur growth and rotation into window device-pixel bounds. Returns `None`
    /// if any coordinate, blur sigma, angle, or pivot is non-finite.
    pub(in crate::render) fn transform_edges_to_screen(
        &self,
        start: usize,
        mut edges: [f32; 4],
        include_self_blur: bool,
    ) -> Option<[f32; 4]> {
        if !edges.iter().all(|v| v.is_finite()) {
            return None;
        }
        if edges[2] <= edges[0] || edges[3] <= edges[1] {
            return Some(edges);
        }
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(k) = cur {
            steps += 1;
            if steps > self.plan.len() {
                return None;
            }
            let layer = &self.plan[k];
            let isolated = matches!(
                self.planner.dispositions.get(k),
                Some(Disposition::Render { .. } | Disposition::Cached { .. })
            );
            if isolated {
                if (k != start || include_self_blur) && layer.blur > 0.0 {
                    if !layer.blur.is_finite() {
                        return None;
                    }
                    let grow = (3.0 * layer.blur).ceil();
                    edges = [edges[0] - grow, edges[1] - grow, edges[2] + grow, edges[3] + grow];
                }
                if layer.motion_blur.is_some() {
                    let [rx, ry] = layer.motion_blur_reach;
                    if !rx.is_finite() || !ry.is_finite() {
                        return None;
                    }
                    edges = [edges[0] - rx, edges[1] - ry, edges[2] + rx, edges[3] + ry];
                }
                if let Some(lt) = layer.turn {
                    if !lt.is_finite() {
                        return None;
                    }
                    edges = lt.forward_bounds(edges);
                }
                if !edges.iter().all(|v| v.is_finite()) {
                    return None;
                }
            }
            cur = layer.parent;
        }
        Some(edges)
    }

    /// Folds the exact parameters of `start` and every enclosing inline clip or isolated layer into
    /// a collision-resistant signature, returning `None` if any enclosing field is non-finite.
    pub(in crate::render) fn enclosing_layer_sig(&self, start: usize) -> Option<crate::render::damaged::EnclosingLayerSig> {
        use crate::render::damaged::{EnclosingLayerSig, f32_bits, mix_words};
        let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
        let mut h2: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut depth = 0u32;
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(k) = cur {
            steps += 1;
            if steps > self.plan.len() {
                return None;
            }
            let l = &self.plan[k];
            let disp = self.planner.dispositions.get(k).copied()?;
            if matches!(disp, Disposition::Render { .. } | Disposition::Cached { .. } | Disposition::Tiled { .. }) {
                let rect = disp.rect();
                if !rect.iter().all(|v| v.is_finite())
                    || !l.clip.iter().all(|v| v.is_finite())
                    || !l.opacity.is_finite()
                    || !l.blur.is_finite()
                    || !l.hole.iter().all(|v| v.is_finite())
                {
                    return None;
                }
                let turn = match l.turn {
                    Some(lt) if lt.is_finite() => lt.hash_bits(),
                    Some(_) => return None,
                    None => [0; 10],
                };
                let words = [
                    1,
                    u32::from(matches!(disp, Disposition::Cached { .. } | Disposition::Tiled { .. })),
                    f32_bits(rect[0]), f32_bits(rect[1]), f32_bits(rect[2]), f32_bits(rect[3]),
                    f32_bits(l.clip[0]), f32_bits(l.clip[1]), f32_bits(l.clip[2]), f32_bits(l.clip[3]),
                    f32_bits(l.opacity),
                    f32_bits(l.blur),
                    u32::from(l.blend == Blend::PlusLighter) | (u32::from(l.blend_mode.as_u8()) << 1),
                    turn[0], turn[1], turn[2], turn[3], turn[4], turn[5], turn[6], turn[7], turn[8], turn[9],
                    l.fade[0], l.fade[1], l.fade[2], l.fade[3],
                    f32_bits(l.hole[0]), f32_bits(l.hole[1]), f32_bits(l.hole[2]), f32_bits(l.hole[3]),
                    l.mask.and_then(|m| self.pending_masks.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.mask.and_then(|m| self.pending_masks.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                    l.motion_blur.and_then(|m| self.pending_motion_blurs.get(m)).map_or(0, |d| d.state_hash as u32),
                    l.motion_blur.and_then(|m| self.pending_motion_blurs.get(m)).map_or(0, |d| (d.state_hash >> 32) as u32),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            } else if disp == Disposition::Inline && l.clip != NO_CLIP {
                if !l.clip.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let words = [
                    2,
                    f32_bits(l.clip[0]), f32_bits(l.clip[1]), f32_bits(l.clip[2]), f32_bits(l.clip[3]),
                ];
                mix_words(&mut h1, &mut h2, &words);
                depth += 1;
            }
            cur = l.parent;
        }
        Some(EnclosingLayerSig { depth, hash: (h1, h2) })
    }

    /// Resolves `enclosing_layer_sig` for instance index `at` (`Ok`/`Some(None)` at root, `None`
    /// if any enclosing layer carries non-finite parameters).
    pub(in crate::render) fn enclosing_layer_sig_for_instance(
        &self,
        at: u32,
    ) -> Option<Option<crate::render::damaged::EnclosingLayerSig>> {
        match self.plan.iter().rposition(|l| at > l.begin && at < l.end) {
            Some(idx) => self.enclosing_layer_sig(idx).map(Some),
            None => Some(None),
        }
    }

    /// Snapshots active non-in-place layers (`El::shader`, turned, `free`, or blurred) after
    /// `prepare_layers` settles dispositions so GPU partial damage can allow disjoint dirty rects
    /// while falling back on any overlap, move, parameter edit, or child content change.
    pub(super) fn record_hazards(&mut self, instances: &[Instance]) {
        use crate::render::damaged::{LayerContentSig, LayerHazard, f32_bits, f32x4_bits, hash_instances, padded_edges_to_i32};
        self.hazards.clear();
        for (i, l) in self.plan.iter().enumerate() {
            let disp = match self.planner.dispositions.get(i).copied() {
                Some(d @ (Disposition::Render { .. } | Disposition::Cached { .. })) => d,
                Some(Disposition::Inline | Disposition::Skip | Disposition::Tiled { .. }) | None => continue,
            };
            if l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() {
                self.hazards.has_shader = true;
                continue;
            }
            if l.turn.is_none() && !l.free && l.blur == 0.0 {
                continue;
            }
            let rect = disp.rect();
            let local_edges = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
            let Some(local_bounds) = padded_edges_to_i32(local_edges, 1.0, self.viewport) else {
                self.hazards.non_finite = true;
                continue;
            };
            let include_self_blur = l.cache.is_some() && l.blur > 0.0;
            let Some(screen_edges) = self.transform_edges_to_screen(i, local_edges, include_self_blur) else {
                self.hazards.non_finite = true;
                continue;
            };
            let Some(screen_bounds) = padded_edges_to_i32(screen_edges, 1.0, self.viewport) else {
                self.hazards.non_finite = true;
                continue;
            };
            if !l.clip.iter().all(|v| v.is_finite())
                || !l.opacity.is_finite()
                || !l.blur.is_finite()
                || !l.hole.iter().all(|v| v.is_finite())
            {
                self.hazards.non_finite = true;
                continue;
            }
            let enclosing = match l.parent {
                Some(p) => match self.enclosing_layer_sig(p) {
                    Some(sig) => Some(sig),
                    None => {
                        self.hazards.non_finite = true;
                        continue;
                    }
                },
                None => None,
            };
            let content = match disp {
                Disposition::Render { .. } => {
                    let start = l.begin as usize;
                    let end = (l.end as usize).saturating_add(1);
                    let Some(slice) = instances.get(start..end) else {
                        self.hazards.non_finite = true;
                        continue;
                    };
                    LayerContentSig::Rendered {
                        len: slice.len() as u32,
                        hash: hash_instances(slice),
                    }
                }
                Disposition::Cached { cache, .. } => {
                    let Some(t) = self.targets.get(i).and_then(Option::as_ref) else {
                        self.hazards.non_finite = true;
                        continue;
                    };
                    if !t.content_size[0].is_finite() || !t.content_size[1].is_finite() {
                        self.hazards.non_finite = true;
                        continue;
                    }
                    LayerContentSig::Cached {
                        target_identity: t.identity,
                        cache,
                        content_size: [f32_bits(t.content_size[0]), f32_bits(t.content_size[1])],
                    }
                }
                Disposition::Inline | Disposition::Skip | Disposition::Tiled { .. } => continue,
            };
            self.hazards.scopes.push((l.begin, l.end));
            self.hazards.entries.push(LayerHazard {
                local_bounds,
                screen_bounds,
                rect_bits: f32x4_bits(rect),
                clip_bits: f32x4_bits(l.clip),
                enclosing,
                opacity_bits: f32_bits(l.opacity),
                blur_bits: f32_bits(l.blur),
                blend: u8::from(l.blend == Blend::PlusLighter) | (l.blend_mode.as_u8() << 1),
                turn_bits: l.turn.map(LayerTransform::hash_bits),
                free: l.free,
                fade: l.fade,
                hole_bits: f32x4_bits(l.hole),
                content,
            });
        }
    }

    /// Keeps `t` for a later layer of its size, within `limit`; targets larger than `limit`
    /// drop directly without evicting smaller warm spares, then the least recently used go.
    pub(super) fn park(&mut self, mut t: Target, limit: u64) {
        if Renderer::target_bytes(&t) > limit {
            return;
        }
        t.cache = None;
        t.invalidate_render_reuse();
        t.clear_page_bindings();
        self.spare.push(t);
        self.trim_spare(limit);
    }

    /// Drops spare targets that individually exceed `limit` first, then the least recently used
    /// until the pool holds at most `limit` bytes.
    pub(super) fn trim_spare(&mut self, limit: u64) {
        self.spare.retain(|t| Renderer::target_bytes(t) <= limit);
        let mut bytes: u64 = self.spare.iter().map(Renderer::target_bytes).sum();
        while bytes > limit || self.spare.len() > MAX_SPARE_TARGETS {
            let oldest = self.spare.iter().enumerate().min_by_key(|(_, t)| t.last_used).unwrap().0;
            bytes -= Renderer::target_bytes(&self.spare.swap_remove(oldest));
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub(in crate::render) fn clear_all(&mut self) {
        self.plan.clear();
        self.targets.clear();
        self.retained.clear();
        self.tiled.clear();
        self.spare.clear();
        self.hazards.clear();
        self.top_scopes = Vec::new();
        self.plan_guard = None;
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
    /// before least-recently-used entries are evicted. Defaults to 16 MiB on 4 B/px SDR and
    /// 32 MiB on 8 B/px HDR/10-bit surfaces.
    pub fn set_cache_budget(&mut self, bytes: u64) {
        self.layers.budget_sync = BudgetSync::Explicit;
        self.layers.cache_budget = bytes;
        self.layers.trim_retained(0);
    }

    /// Current [`El::cache`](crate::El::cache) texture memory budget in bytes.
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
    pub(in crate::render) fn drop_layer_pipelines(&mut self, targets: bool) {
        self.layers.pipelines.clear();
        self.layers.blend_pipelines.clear();
        self.layers.affine = None;
        self.layers.mask = None;
        self.layers.motion_blur = None;
        if targets {
            self.layers.targets.clear();
            self.layers.retained.clear();
            self.layers.tiled.clear();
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
            t.invalidate_render_reuse();
        }
        let bpp = u64::from(self.layer_format().block_copy_size(None).unwrap());
        self.layers.clear_tiled_cache_tags(spare_bytes_for_bpp(bpp));
    }

    /// Drops the layer blur's pipelines and every target's blur scratch (`breaker`).
    pub(in crate::render) fn drop_layer_blur(&mut self) {
        self.layers.blur = None;
        for t in self.layers.targets.iter_mut().flatten().chain(&mut self.layers.retained).chain(&mut self.layers.spare) { t.blur = None; }
    }

    /// Drops pooled layer targets, blur pyramids, and format-dependent effect pipelines after a
    /// surface-format or `srgb_blend` switch changed `self.layer_format()` from `old_layer_fmt`.
    pub(in crate::render) fn invalidate_layer_format(&mut self, old_layer_fmt: wgpu::TextureFormat) {
        self.layers.plan.clear();
        self.layers.planner.dispositions.clear();
        self.layers.targets.clear();
        self.layers.retained.clear();
        self.layers.tiled.clear();
        self.layers.spare.clear();
        self.layers.hazards.clear();
        self.layers.top_scopes = Vec::new();
        self.layers.plan_guard = None;
        self.layers.pipelines.clear();
        self.layers.blend_pipelines.clear();
        self.layers.additive = None;
        self.layers.blur = None;
        self.layers.element_shaders = None;
        self.element_shader_worker.cancel_pending();
        self.layers.mask = None;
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
    }

    /// Populates `LayerSurfaces` and `BlurSurfaces` residency across monolithic targets, tiled
    /// `El::cache` layers, retained pools, and spares without double-counting blur scratches.
    pub(in crate::render) fn collect_layer_and_blur_residency(
        &self,
        layers_out: &mut super::residency::OwnerResidency,
        blur_out: &mut super::residency::OwnerResidency,
    ) {
        let base_bytes = |t: &Target| super::residency::texture_logical_bytes(&t.texture)
            .saturating_add(t.projection.size()).saturating_add(t.quad.size());
        for (index, slot) in self.layers.targets.iter().enumerate() {
            let Some(t) = slot else { continue };
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 3);
            let cached = matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Cached { .. }));
            if let Some(s) = &t.shader {
                if cached { layers_out.add_evictable(s.bytes(), 0, 1); } else { layers_out.add_pinned(s.bytes(), s.bytes(), 1); }
            }
            if let Some(bl) = &t.blur {
                if cached { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); } else { blur_out.add_pinned(bl.bytes(), bl.bytes(), bl.allocations()); }
            }
        }
        for t in self.layers.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|tile| &tile.target)) {
            let b = base_bytes(t);
            layers_out.add_pinned(b, b, 3);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        }
        let mut add_evictable = |t: &Target, used_base: bool| {
            let b = base_bytes(t);
            layers_out.add_evictable(b, if used_base { b } else { 0 }, 3);
            if let Some(s) = &t.shader { layers_out.add_evictable(s.bytes(), 0, 1); }
            if let Some(bl) = &t.blur { blur_out.add_evictable(bl.bytes(), 0, bl.allocations()); }
        };
        for t in self.layers.retained.iter().chain(self.layers.tiled.retained.iter().map(|rt| &rt.target)) {
            add_evictable(t, true);
        }
        for t in &self.layers.spare { add_evictable(t, false); }
    }

    /// With `alloc-sites` (a measuring build), the heap dump's `rune-gpu` section lists what this
    /// renderer's pools hold after its latest frame or rest, as `<pool> <count> <bytes>` followed
    /// by the structured per-owner residency breakdown.
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub(in crate::render) fn report_pools(&self) {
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
            pool("layer-cache-live", &mut l.targets.iter().flatten().filter(|t| t.cache.is_some()).chain(l.tiled.active.iter().flat_map(|al| al.tiles.iter().map(|t| &t.target))).map(Self::target_bytes)),
            pool("layer-retained", &mut l.retained.iter().chain(l.tiled.retained.iter().map(|rt| &rt.target)).map(Self::target_bytes)),
            pool("layer-spare", &mut l.spare.iter().map(Self::target_bytes)),
            pool("backdrops", &mut self.backdrops.iter().map(|b| texture_bytes(&b.texture))),
            pool("glyph-atlas", &mut std::iter::once(&self.atlas).chain(self.atlas_pages.iter().map(|p| &p.0)).map(texture_bytes)),
            pool("image-pages", &mut self.images.iter().flatten().map(|p| texture_bytes(&p.0))),
            self.format_residency_pools(),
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
    /// layers, and off-viewport `BackdropBlur` records are ignored). The isolated layer format
    /// (`Renderer::layer_format`) is pooled separately only when an effect renders inside an
    /// isolated layer, when `self.format == layer_format`, or when a caller explicitly registered
    /// it via `add_format` / `set_format` — not merely because an isolated layer ran earlier and
    /// left it in `self.extra`. Unused copies age out via [`pass::BackdropRetention`], unbinding
    /// their `BackdropBlur` source bind groups so `wgpu` releases the GPU textures.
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
        let layer_fmt = self.layer_format();
        let explicit_layer_target = self.layers.is_explicit_format(layer_fmt);
        if self.backdrop_used {
            // Every active pooled copy holds the same part of the window, so a backdrop reads the
            // same texels whichever format its pass draws in.
            let (origin, size) = self.backdrop_frame(viewport);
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
            let is_main_extra = (bd.format != layer_fmt || explicit_layer_target)
                && extra.iter().any(|(f, _)| *f == bd.format);
            let needed = (main_used && (bd.format == main_format || is_main_extra))
                || (layer_used && bd.format == layer_fmt);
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
    /// frame read none. On macOS (where `Retire::give_back` polls non-blockingly first), visible
    /// idle rest also releases the retained partial-damage frame texture so Metal frees it
    /// immediately (blit/clear pipelines stay cached and periodic active `trim_unused` keeps it
    /// warm); Windows and Linux skip polling on visible idle rest to avoid post-poll stalls, so
    /// they drop it only with `all`. With `all`, also the scratch targets of this screen's layers,
    /// every image atlas texture (recreated from `ImageAtlas` on the next `upload_images`), the
    /// retained partial-damage frame texture, the glyph atlas rectangle scratch, and its backdrop
    /// copies, which its next frame makes again (a few ms on an integrated GPU). It keeps the
    /// textures of caches on screen, which the last frame's instances name instead of their
    /// contents, and takes the ones it drops out of `resident`, so their next frame paints them.
    /// What no submission still uses is freed here; the rest when the device next polls.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn give_back(&mut self, all: bool, resident: &mut std::collections::HashMap<u64, u64>, images: &ImageAtlas) {
        for t in self.layers.retained.drain(..) {
            if let Some((node, _)) = t.cache { resident.remove(&node); }
        }
        for rt in self.layers.tiled.retained.drain(..) {
            resident.remove(&rt.key.node);
        }
        self.layers.trim_spare(0);
        if all || cfg!(target_os = "macos") {
            self.release_damage_retained();
        }
        if all {
            for slot in &mut self.layers.targets {
                if slot.as_ref().is_some_and(|t| t.cache.is_none()) { *slot = None; }
            }
            self.clear_images();
            self.uploads.give_back_rect();
            self.uploads.give_back_instances();
        } else {
            self.prune_images(images);
            self.uploads.shrink_idle();
            self.clear_damage_loop_units();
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
        self.drop_shader_modules();
        self.release_pipeline_cache();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Releases `wgpu-hal`'s internal DX12 HLSL/blob `shader_cache` on Windows so compiled
    /// HLSL source strings and `ID3DBlob`/`IDxcBlob` COM buffers do not stay pinned at rest.
    /// Already-compiled `ID3D12PipelineState` objects remain valid.
    #[cfg(target_os = "windows")]
    #[allow(unsafe_code)]
    pub(crate) fn clear_dx12_shader_cache(device: &wgpu::Device) -> usize {
        // SAFETY: borrows the live DX12 HAL device for the duration of this call only;
        // `clear_shader_cache` swaps out its mutex-guarded map and drops COM blobs outside the lock
        // without invalidating `wgpu`'s device state, pipelines, or ownership invariants.
        unsafe { device.as_hal::<wgpu::hal::api::Dx12>() }
            .map_or(0, |hal| hal.clear_shader_cache())
    }

    /// Drops retained `wgpu::ShaderModule` handles on this renderer and its device pipeline cache
    /// (keeping compiled `RenderPipeline`s and layouts warm; uncached pipelines rebuild lazily).
    /// On Windows DX12, also clears `wgpu-hal`'s internal `shader_cache` via the attached GPU.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn drop_shader_modules(&mut self) {
        self.shader = None;
        if let Some(blur) = &mut self.backdrop_blur { blur.drop_shader_module(); }
        if let Some(cache) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) {
            cache.drop_shader_modules();
        }
        #[cfg(target_os = "windows")]
        if let Some(handle) = self.gpu_handle() {
            handle.with(|device, _| Self::clear_dx12_shader_cache(device));
        }
    }

    /// Releases (or flushes then releases) the persistent Vulkan `wgpu::PipelineCache` handle at
    /// idle rest (`give_back`) or park (`clear_for_park`), never during active `trim_unused`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn release_pipeline_cache(&mut self) {
        #[cfg(any(target_os = "android", target_os = "linux"))]
        if let Some(cache) = self.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) {
            cache.release_disk_cache();
        }
    }

    /// Periodic soft trim during sustained active drawing (`RestEffect::TrimUnused`): drops
    /// expired `El::cache` textures, trims spares to [`WARM_SPARE_BYTES`], prunes emptied image
    /// atlas textures and unused backdrops, trims staging chunks, demotes quiet UI upload shadows
    /// to compact block hashes, and releases retained `ShaderModule`s and DX12 shader caches.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_unused(&mut self, resident: &mut std::collections::HashMap<u64, u64>, images: &ImageAtlas) {
        let stamp = self.layers.frame_stamp;
        self.layers.retained.retain(|t| {
            let keep = stamp.saturating_sub(t.last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if !keep && let Some((node, _)) = t.cache { resident.remove(&node); }
            keep
        });
        self.layers.tiled.retained.retain(|rt| {
            let keep = stamp.saturating_sub(rt.target.last_used) < RETAINED_TRIM_GRACE_FRAMES;
            if !keep { resident.remove(&rt.key.node); }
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
        if self.uploads.trim_unused_shadow(crate::time::now()) { self.clear_damage_loop_units(); }
        self.drop_shader_modules();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Frees the staging chunks kept for reuse (`window::rest`, out of sight only: the next
    /// frame's uploads would make new ones).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn trim_uploads(&self) {
        self.uploads.trim();
    }

    /// Whether any recyclable oversized upload chunks are in flight on the GPU.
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
            if matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Render { .. })) && !t.skip_render {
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
        stats
    }
}