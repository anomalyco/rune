//! Bounded painter scopes. The ordinary path retains its instance buffer, batches and pass;
//! only scopes requiring isolation acquire a target. Scope records are also compositor fences.
use super::*;

pub mod affine;
pub mod bindings;
pub mod blur_atlas;
pub mod cutout;
pub mod descriptor;
pub mod drop_shadow;
pub mod encode;
pub mod hooks;
pub mod mask;
pub mod motion_blur;
pub mod scroll_fade_blur;
pub mod plan;
pub use crate::layers_core::policy;
pub(crate) mod fx_ext;
pub(crate) mod prepare;
pub mod rest;
pub mod scan;
pub mod slab;
pub mod tiles;
pub use hooks::{
    register_layer_effects, register_layer_isolation, register_layer_shader_effects,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::{layer_effects_registered, layer_shader_effects_registered};
pub use crate::layers_core::policy::*;
use scan::PlanGuard;
use bindings::PageBindings;
use descriptor::DescriptorCommit;
pub use tiles::{can_tile_cache_bounds, tiled_cache_resident};
pub use plan::is_scissor_clip;
#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
pub use plan::isolated_surfaces;
pub use plan::{Describe, Disposition, Held, Kept, Layer, Move, Planned, Planner, Pools, hide_unclosed};

pub struct Layers {
    pub plan: Vec<Layer>,
    /// What each layer does this frame, and the moves the target pools take to get there.
    pub planner: Planner,
    pub targets: Vec<Option<Target>>,
    pub retained: Vec<Target>,
    pub tiled: tiles::TiledLayers,
    /// Targets no layer drew into this frame (a menu closed, a layer's place in the plan moved),
    /// kept for the next layer of their size: opening a menu or a popover again makes no texture.
    pub spare: Vec<Target>,
    pub stack: Vec<usize>,
    pub pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>, pub blend_pipelines: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    pub affine: Option<affine::AffinePipelines>, pub mask: Option<mask::MaskPipelines>,
    pub cutout: Option<cutout::InlineCutoutPipelines>,
    pub inline_cutouts: Vec<cutout::InlineCutoutDraw>,
    pub motion_blur: Option<motion_blur::MotionBlurPipelines>,
    pub scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState,
    pub drop_shadow: drop_shadow::DropShadowState,
    pub additive: Option<(rune_gpu::RenderPipeline, rune_gpu::RenderPipeline)>,
    pub blur: Option<layer_blur::Pipeline>,
    /// Shared blur intermediate textures reused sequentially across all blurred layers in a frame.
    pub blur_pool: layer_blur::ScratchPool,
    /// Shared per-frame blur atlas batching concurrent presence-transition blurs (`Transition::blur`).
    pub blur_atlas: blur_atlas::BlurAtlasState,
    pub element_shaders: Option<element_shader::Cache>,
    pub sync_element_shaders: bool,
    pub pending_shaders: Vec<element_shader::ElementShaderDraw>, pub pending_masks: Vec<mask::LayerMaskDraw>,
    pub pending_motion_blurs: Vec<motion_blur::LayerMotionBlurDraw>,
    pub pending_scroll_fade_blurs: Vec<scroll_fade_blur::LayerScrollFadeBlurDraw>,
    pub pending_drop_shadows: Vec<drop_shadow::LayerDropShadowDraw>,
    pub pending_backdrop_filters: Vec<backdrop_blur::BackdropFilterDraw>,
    pub effect_backdrops: effect_backdrop::EffectBackdropState,
    pub viewport: (u32, u32),
    pub slabs: slab::LayerSlabs,
    pub page_bindings: PageBindings,
    pub allocations: u64,
    /// The atlas and outline texture generation: every target's base bind group names the
    /// generation it was made against, and a parked target is bound again only when a layer takes
    /// it in a later one.
    pub bindings: u64,
    /// Monotonic counters bumped when glyph/outline or image atlas texels mutate, invalidating
    /// implicit frame-to-frame reuse of unchanged isolated layer targets.
    pub atlas_content_gen: u64,
    /// Monotonic counter bumped only on structural glyph/outline atlas changes (page growth,
    /// shrink, reset, rebind, or eviction) that invalidate existing UVs or bind groups; append-only
    /// glyph/outline uploads advance `atlas_content_gen` without bumping this counter.
    pub atlas_structural_gen: u64,
    pub image_content_gen: u64,
    /// Monotonic counter bumped only on structural image atlas changes (page drop, unbind,
    /// resize/recreate, compaction, relocation, ring rotation, or prune) that invalidate existing
    /// UVs or bind groups; append-only shelf rect writes and in-place slot pixel updates advance
    /// `image_content_gen` without bumping this counter.
    pub image_structural_gen: u64,
    /// Per-encoder layer encode tracker confirming only targets encoded into the
    /// exact `CommandEncoder` passed to `Renderer::before_submit`.
    pub encode_tracker: encode::EncodeTracker,
    pub cache_budget: u64,
    pub budget_sync: BudgetSync,
    pub spare_policy: SparePolicy,
    pub frame_stamp: u64,
    /// Set by `prepare_layers` when any isolated layer has `Disposition::Render { cache: Some(_), .. }`
    /// and cleared once `encode_layers_timed` populates it.
    pub cache_render_pending: std::sync::atomic::AtomicBool,
    /// Formats explicitly registered via `add_format` / `set_format` (separate from internal layers).
    pub explicit_formats: Vec<rune_gpu::TextureFormat>,
    /// True once a non-8-bit (HDR / 10-bit) secondary format was registered via `add_format`.
    pub secondary_hdr: bool,
    /// Prepared non-in-place layer hazards for spatial GPU partial-damage checks.
    pub hazards: super::hash_bits::LayerHazards,
    /// Sorted, disjoint inclusive `(begin, end)` ranges of top-level (`parent.is_none()`) layer
    /// scopes from the last well-formed `prepare_layers` scan.
    pub top_scopes: Vec<(u32, u32)>,
    /// Snapshot of renderer/stream inputs `plan` was built against (`None` if empty or unclosed).
    pub plan_guard: Option<PlanGuard>,
    pub descriptor_commit: DescriptorCommit,
    /// Per-renderer `rune.render.layers_cpu` heap-breakdown lease (auto-released on `Drop`).
    pub(crate) layers_cpu_gauge: procwatch::Lease,
    /// Per-renderer `rune.render.staging_cpu` heap-breakdown lease (`Mutex` allows `&self` resync).
    pub(crate) staging_cpu_gauge: std::sync::Mutex<procwatch::Lease>,
    /// Test-only: the most bytes of live targets and their blur scratches a frame has held at once.
    #[cfg(any(test, feature = "test-hooks"))]
    pub peak: u64,
    /// Test-only: how many times a target's base bind group has been made again.
    #[cfg(any(test, feature = "test-hooks"))]
    pub binds: u64,
    /// Test-only: how many per-target image or secondary glyph page bind groups were created.
    #[cfg(any(test, feature = "test-hooks"))]
    pub page_binds: u64,
    /// Test-only: how many times `prepare_layers` ran.
    #[cfg(any(test, feature = "test-hooks"))]
    pub prepares: u64,
    /// Test-only: how many times `prepare_layers` scanned only cached top-level layer scopes.
    #[cfg(any(test, feature = "test-hooks"))]
    pub scoped_scans: u64,
}

impl Layers {
    pub fn with_spare_policy(spare_policy: SparePolicy) -> Self {
        Self {
            spare_policy,
            ..Self::default()
        }
    }

    #[inline]
    pub fn has_targets(&self) -> bool {
        !self.retained.is_empty() || self.targets.iter().any(Option::is_some) || self.tiled.has_targets() || self.scroll_fade_blur.has_targets() || self.drop_shadow.has_targets() || self.blur_atlas.has_targets()
    }

    #[inline]
    pub fn has_any_targets(&self) -> bool {
        self.has_targets() || !self.spare.is_empty()
    }

    /// Drops retained `wgpu::ShaderModule` handles held by lazy layer effect pipeline caches
    /// while keeping compiled `RenderPipeline`s and uniform slabs warm.
    #[inline]
    pub fn drop_effect_shader_modules(&mut self) {
        if let Some(h) = hooks::get() {
            (h.drop_effect_shader_modules)(self);
        }
    }

    pub(crate) fn drop_effect_shader_modules_impl(&mut self) {
        if let Some(a) = &mut self.affine { a.drop_shader_module(); }
        if let Some(m) = &mut self.mask { m.drop_shader_module(); }
        if let Some(c) = &mut self.cutout { c.drop_shader_module(); }
        if let Some(mb) = &mut self.motion_blur { mb.drop_shader_module(); }
        if let Some(sfb) = &mut self.scroll_fade_blur.pipelines { sfb.drop_shader_modules(); }
        if let Some(ds) = &mut self.drop_shadow.pipelines { ds.drop_shader_modules(); }
        if let Some(ba) = &mut self.blur_atlas.pipelines { ba.drop_shader_modules(); }
    }

    #[inline]
    pub fn plan_is_empty(&self) -> bool { self.plan.is_empty() }

    /// Returns `true` when every planned layer lies strictly outside
    /// `retained_start..retained_end` (wholly in the stationary prefix `0..retained_start` or
    /// suffix `retained_end..`), with no `ScrollFadeBlur`, `BackdropBlur`, or custom shader.
    pub fn plan_disjoint_from_pose_range(&self, retained_start: usize, retained_end: usize) -> bool {
        if retained_start > retained_end
            || !self.pending_backdrop_filters.is_empty()
            || !self.effect_backdrops.pending.is_empty()
            || !self.pending_scroll_fade_blurs.is_empty()
            || !self.pending_shaders.is_empty()
        {
            return false;
        }
        self.plan.iter().enumerate().all(|(index, l)| {
            let begin = l.begin as usize;
            let end = l.end as usize;
            begin <= end
                && (end < retained_start || begin >= retained_end)
                && l.scroll_fade_blur.is_none()
                && l.shader.is_none()
                && !matches!(
                    self.planner.dispositions.get(index),
                    Some(Disposition::ScrollFadeBlur { .. })
                )
        })
    }

    /// Returns `true` when every planned stationary layer's GPU composite target, pipeline, bind
    /// group, and (when `require_encoded` is set) recorded/submitted texture content is ready to
    /// composite with zero offscreen passes on a `PoseOnly` frame.
    pub(crate) fn has_ready_pose_targets(
        &self,
        format: rune_gpu::TextureFormat,
        instance_count: u32,
        require_encoded: bool,
    ) -> bool {
        if self.plan.is_empty() {
            return true;
        }
        if self.planner.dispositions.len() < self.plan.len() {
            return false;
        }
        let has_base_pipeline = self.pipelines.iter().any(|(f, _)| *f == format);
        let content_ready = |sync: &encode::TargetEncodeSync| {
            !require_encoded || sync.is_confirmed() || sync.has_unsubmitted()
        };
        for (index, l) in self.plan.iter().enumerate() {
            if l.end >= instance_count {
                return false;
            }
            let blend_mode = if !l.blend_mode.is_normal() {
                l.blend_mode
            } else {
                BlendMode::Normal
            };
            match self.planner.dispositions[index] {
                Disposition::Skip | Disposition::Inline => {}
                Disposition::InlineCutout(slot) => {
                    if self.cutout.as_ref().and_then(|c| c.get(format)).is_none()
                        || (slot as usize) >= self.inline_cutouts.len()
                    {
                        return false;
                    }
                }
                Disposition::Render { .. } | Disposition::Cached { .. } => {
                    let Some(t) = self.targets.get(index).and_then(Option::as_ref) else {
                        return false;
                    };
                    if self.slabs.quad_slice(t.slab_slot.index()).is_none()
                        || !content_ready(&t.encode_sync)
                    {
                        return false;
                    }
                    if l.drop_shadow.is_some() {
                        if self
                            .drop_shadow
                            .pipelines
                            .as_ref()
                            .and_then(|p| p.get_composite(format, blend_mode))
                            .is_none()
                            || self.drop_shadow.get(index).is_none()
                        {
                            return false;
                        }
                    } else if l.motion_blur.is_some() {
                        if self
                            .motion_blur
                            .as_ref()
                            .and_then(|m| m.get(format, blend_mode))
                            .is_none()
                        {
                            return false;
                        }
                    } else if l.mask.is_some() {
                        if self
                            .mask
                            .as_ref()
                            .and_then(|m| m.get(format, blend_mode))
                            .is_none()
                        {
                            return false;
                        }
                    } else if matches!(
                        l.turn,
                        Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))
                    ) {
                        if self
                            .affine
                            .as_ref()
                            .and_then(|a| a.get(format, blend_mode))
                            .is_none()
                        {
                            return false;
                        }
                    } else if !l.blend_mode.is_normal() {
                        if !self
                            .blend_pipelines
                            .iter()
                            .any(|(f, m, _)| *f == format && *m == blend_mode)
                        {
                            return false;
                        }
                    } else if !has_base_pipeline {
                        return false;
                    }
                }
                Disposition::Tiled { .. } => {
                    if !has_base_pipeline {
                        return false;
                    }
                    let Some(al) = self.tiled.get(index) else {
                        return false;
                    };
                    if al.tiles.is_empty()
                        || al.tiles.iter().any(|tile| {
                            self.slabs.quad_slice(tile.target.slab_slot.index()).is_none()
                                || !content_ready(&tile.target.encode_sync)
                        })
                    {
                        return false;
                    }
                }
                Disposition::BlurAtlas { .. } => {
                    if self
                        .blur_atlas
                        .pipelines
                        .as_ref()
                        .and_then(|p| p.get_composite(format))
                        .is_none()
                    {
                        return false;
                    }
                    let Some((page_idx, slot)) = self.blur_atlas.lookup(index) else {
                        return false;
                    };
                    let Some(page) = self.blur_atlas.active_pages().get(page_idx) else {
                        return false;
                    };
                    let Some(tile) = page.tiles.get(slot) else {
                        return false;
                    };
                    if !content_ready(&page.encode_sync)
                        || page.composite_bind_for(tile.source, None).is_none()
                    {
                        return false;
                    }
                }
                Disposition::ScrollFadeBlur { .. } => return false,
            }
        }
        true
    }

    /// Returns `true` when no certified scroll-chrome quad slot in `plan` falls inside a baked
    /// isolated layer scope (whose offscreen texture is not re-encoded on `PoseOnly` frames).
    pub(crate) fn chrome_quads_outside_isolated_layers(&self, plan: &rune_present::PosePlan) -> bool {
        if self.plan.is_empty() || plan.chrome_count == 0 {
            return true;
        }
        plan.chrome_quads().iter().all(|q| {
            !self.plan.iter().enumerate().any(|(index, l)| {
                q.slot >= l.begin
                    && q.slot <= l.end
                    && !matches!(
                        self.planner.dispositions.get(index),
                        Some(Disposition::Inline | Disposition::Skip) | None
                    )
            })
        })
    }

    pub fn binding_generation(&self) -> u64 {
        self.bindings
    }

    pub fn note_explicit_format(&mut self, f: rune_gpu::TextureFormat) { if !self.explicit_formats.contains(&f) { self.explicit_formats.push(f); } }
    #[inline]
    pub fn is_explicit_format(&self, f: rune_gpu::TextureFormat) -> bool { self.explicit_formats.contains(&f) }

    /// Advances `frame_stamp` on loop-only frames that skip `prepare_layers`, so unshown
    /// `El::cache` targets in `retained` and parked targets in `spare` still age out during
    /// sustained animation while live targets keep a fresh stamp and receive their full grace if
    /// hidden later.
    #[inline]
    pub fn tick_retained_age(&mut self) {
        if !self.retained.is_empty() || !self.tiled.retained.is_empty() || !self.spare.is_empty() {
            self.frame_stamp += 1;
            for t in self.targets.iter_mut().flatten().chain(self.tiled.active_targets_mut()) {
                t.last_used = self.frame_stamp;
            }
        }
    }

    /// Whether every group of the frame lands where its instances say: drawn straight into its
    /// parent's pass, or into a target composited back at its own place, neither turned, blurred,
    /// nor shaded by a custom element shader, so a changed instance changes only the pixels its
    /// bounds cover (`Renderer::redraws_in_place`).
    pub fn in_place(&self) -> bool {
        self.plan.iter().enumerate().all(|(i, l)| match self.planner.dispositions.get(i) {
            Some(Disposition::Inline | Disposition::InlineCutout(_) | Disposition::Skip | Disposition::Tiled { .. }) | None => true,
            Some(Disposition::ScrollFadeBlur { .. } | Disposition::BlurAtlas { .. }) => false,
            Some(Disposition::Render { .. } | Disposition::Cached { .. }) => {
                l.turn.is_none() && !l.free && l.blur == 0.0 && l.shader.is_none() && l.mask.is_none() && l.motion_blur.is_none() && l.drop_shadow.is_none()
            }
        })
    }

    /// Whether a newly allocated `El::cache` target (`Disposition::Render { cache: Some(_), .. }`)
    /// is still awaiting its initial `encode_layers_timed` pass this frame.
    pub fn has_pending_cache_renders(&self) -> bool {
        self.cache_render_pending.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Cached top-level `(begin, end)` layer scopes when `plan` matches `instance_len` and is live.
    #[inline]
    pub fn top_scopes_for(&self, instance_len: usize) -> Option<&[(u32, u32)]> {
        (!self.plan.is_empty() && self.plan_guard.is_some_and(|g| g.instance_len == instance_len))
            .then_some(self.top_scopes.as_slice())
    }

    /// Whether any live `Disposition::Render` layer or batched `BlurAtlas` page this frame carries
    /// a non-zero Gaussian blur.
    #[inline]
    pub fn has_active_render_blur(&self) -> bool {
        self.blur_atlas.has_active_scratch_blur()
            || self.plan.iter().enumerate().any(|(i, l)| {
                l.blur > 0.0
                    && matches!(self.planner.dispositions.get(i), Some(Disposition::Render { .. }))
                    && self.targets.get(i).is_some_and(Option::is_some)
            })
    }

    /// Clears cached `ScratchPool` bind groups on every live, retained, and spare target and on
    /// every blur-atlas page so released pool textures are never pinned in VRAM.
    pub fn clear_blur_pool_bindings(&mut self) {
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare) {
            if let Some(blur) = t.blur.as_mut() {
                blur.clear_pool_bindings();
            }
        }
        self.blur_atlas.clear_pool_bindings();
    }

    /// Clears any cached `ScratchPool` bind groups whose generation no longer matches
    /// `self.blur_pool` across live, retained, and spare targets and blur-atlas pages.
    pub fn clear_stale_blur_pool_bindings(&mut self) {
        let pool = &self.blur_pool;
        for t in self.targets.iter_mut().flatten().chain(&mut self.retained).chain(&mut self.spare) {
            if let Some(blur) = t.blur.as_mut() {
                blur.clear_stale_pool_bindings(pool);
            }
        }
        self.blur_atlas.clear_stale_pool_bindings(pool);
    }

    /// Drops shared blur scratch textures and clears every target's cached blur pool bind groups
    /// across live slots, `retained`, `spare`, and `blur_atlas`.
    pub fn release_blur_pool(&mut self) {
        self.blur_pool.release();
        self.clear_blur_pool_bindings();
    }

    /// Test-only: whether any live, retained, or spare target (or blur-atlas page) currently holds
    /// a `ScratchPool` bind group.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_blur_pool_bindings(&self) -> bool {
        self.blur_atlas.has_pool_bindings()
            || self.targets
                .iter()
                .flatten()
                .chain(&self.retained)
                .chain(&self.spare)
                .any(|t| t.blur.as_ref().is_some_and(layer_blur::Scratch::has_pool_bindings))
    }

    /// Test-only: notes the peak of the bytes this frame holds live, targets and blur scratches
    /// alike, so a test can pin it against the peak dev held.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn watch_peak(&mut self) {
        let bytes: u64 = self.targets.iter().flatten().chain(&self.retained).chain(&self.spare).chain(self.tiled.all_targets())
            .map(Renderer::target_bytes).sum::<u64>()
            .saturating_add(self.blur_pool.bytes())
            .saturating_add(self.blur_atlas.bytes());
        self.peak = self.peak.max(bytes);
    }

    /// Test-only: the most live target bytes the last frame held at once.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn peak_bytes(&self) -> u64 { self.peak }

    /// Test-only: the planned edges `[x0, y0, x1, y1]` of layer `index`.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn plan_edges(&self, index: usize) -> [f32; 4] { self.plan[index].edges }

}

impl Layers {
    #[inline]
    pub(crate) fn has_spares(&self) -> bool {
        !self.spare.is_empty()
    }

    #[cfg(feature = "media")]
    #[inline]
    pub(crate) fn has_materialized_targets(&self) -> bool {
        self.targets.iter().any(Option::is_some)
    }

    #[inline]
    pub(crate) fn target_image_bind(&self, index: usize, page: usize) -> &rune_gpu::BindGroup {
        let t = self.targets[index].as_ref().unwrap();
        t.images.get(page).and_then(Option::as_ref).unwrap_or(&t.base)
    }

    #[inline]
    pub(crate) fn target_glyph_bind(
        &self,
        index: usize,
        page: usize,
    ) -> (Option<&rune_gpu::BindGroup>, &rune_gpu::BindGroup) {
        let t = self.targets[index].as_ref().unwrap();
        (t.glyphs.get(page).and_then(Option::as_ref), &t.base)
    }

    #[inline]
    pub(crate) fn blur_cohort(&self) -> &[rune_paint::BlurCohortSlot] {
        &self.blur_atlas.cohort
    }

    #[inline]
    pub(crate) fn set_blur_cohort(&mut self, cohort: &[rune_paint::BlurCohortSlot]) {
        self.blur_atlas.cohort.clear();
        self.blur_atlas.cohort.extend_from_slice(cohort);
    }

    #[inline]
    pub(crate) fn clear_blend_and_affine(&mut self) {
        self.blend_pipelines.clear();
        self.affine = None;
    }

    #[cfg(feature = "media")]
    pub(crate) fn invalidate_for_changed_surfaces(&mut self, changed: &[u32]) {
        let mut invalidate_ba = false;
        let mut invalidate_sfb = false;
        let mut invalidate_ds = false;
        for (idx, l) in self.plan.iter().enumerate() {
            if changed.iter().any(|&b| b > l.begin && b <= l.end) {
                if let Some(t) = self.targets.get_mut(idx).and_then(Option::as_mut) {
                    t.invalidate_render_reuse();
                }
                invalidate_ba |= l.blur_atlas || l.blur > 0.0;
                invalidate_sfb |= l.scroll_fade_blur.is_some();
                invalidate_ds |= l.drop_shadow.is_some();
            }
        }
        if invalidate_ba {
            self.blur_atlas.invalidate_render_reuse();
        }
        if invalidate_sfb {
            self.scroll_fade_blur.invalidate_render_reuse();
        }
        if invalidate_ds {
            self.drop_shadow.invalidate_render_reuse();
        }
    }
}

impl crate::layers_core::LayersFxBackend for Layers {
    fn as_any(&self) -> &dyn std::any::Any { self }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
    fn has_targets(&self) -> bool { Layers::has_targets(self) }
    fn has_any_targets(&self) -> bool { Layers::has_any_targets(self) }
    fn has_spares(&self) -> bool { !self.spare.is_empty() }
    fn in_place(&self) -> bool { Layers::in_place(self) }
    fn has_pending_cache_renders(&self) -> bool { Layers::has_pending_cache_renders(self) }
    fn trim_spare(&mut self, limit: u64) { Layers::trim_spare(self, limit); }
    fn drop_effect_shader_modules(&mut self) { Layers::drop_effect_shader_modules(self); }
    fn tick_retained_age(&mut self) { Layers::tick_retained_age(self); }
    fn invalidate_caches_for_image_page(&mut self, page: usize) { Layers::invalidate_caches_for_image_page(self, page); }
    fn prune_stale_image_bindings(&mut self) { Layers::prune_stale_image_bindings(self); }
    fn prune_stale_glyph_bindings(&mut self) { Layers::prune_stale_glyph_bindings(self); }
    fn bump_image_page_content_targets(&mut self, page: usize) {
        if let Some(h) = hooks::get() {
            (h.bump_image_page_content_targets)(self, page);
        }
    }
    fn clear_images_targets(&mut self) {
        if let Some(h) = hooks::get() {
            (h.clear_images_targets)(self);
        }
    }
    fn layer_step_at(&self, begin: u32) -> Option<rune_paint::backdrop_math::LayerStep> {
        Layers::layer_step_at(self, begin)
    }
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    fn clear_all(&mut self) { Layers::clear_all(self); }
}

impl Default for Layers {
    fn default() -> Self {
        Self {
            plan: Vec::new(),
            planner: Planner::default(),
            targets: Vec::new(),
            retained: Vec::new(),
            tiled: tiles::TiledLayers::default(),
            spare: Vec::new(),
            stack: Vec::new(),
            pipelines: Vec::new(),
            blend_pipelines: Vec::new(),
            affine: None,
            mask: None,
            cutout: None,
            inline_cutouts: Vec::new(),
            motion_blur: None,
            scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState::default(),
            drop_shadow: drop_shadow::DropShadowState::default(),
            additive: None,
            blur: None,
            blur_pool: layer_blur::ScratchPool::default(),
            blur_atlas: blur_atlas::BlurAtlasState::default(),
            element_shaders: None,
            sync_element_shaders: false,
            pending_shaders: Vec::new(),
            pending_masks: Vec::new(),
            pending_motion_blurs: Vec::new(),
            pending_scroll_fade_blurs: Vec::new(),
            pending_drop_shadows: Vec::new(),
            pending_backdrop_filters: Vec::new(),
            effect_backdrops: effect_backdrop::EffectBackdropState::default(),
            viewport: (0, 0),
            slabs: slab::LayerSlabs::default(),
            page_bindings: PageBindings::default(),
            allocations: 0,
            bindings: 0,
            atlas_content_gen: 1,
            atlas_structural_gen: 1,
            image_content_gen: 1,
            image_structural_gen: 1,
            encode_tracker: encode::EncodeTracker::default(),
            cache_budget: DEFAULT_CACHE_BUDGET,
            budget_sync: BudgetSync::Default(DEFAULT_CACHE_BUDGET),
            spare_policy: SparePolicy::STANDARD,
            frame_stamp: 0,
            cache_render_pending: std::sync::atomic::AtomicBool::new(false),
            explicit_formats: Vec::new(),
            secondary_hdr: false,
            hazards: super::hash_bits::LayerHazards::default(),
            top_scopes: Vec::new(),
            plan_guard: None,
            descriptor_commit: DescriptorCommit::default(),
            layers_cpu_gauge: procwatch::Lease::empty(&rest::LAYERS_CPU_GAUGE),
            staging_cpu_gauge: std::sync::Mutex::new(procwatch::Lease::empty(&rest::STAGING_CPU_GAUGE)),
            #[cfg(any(test, feature = "test-hooks"))]
            peak: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            binds: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            page_binds: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            prepares: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            scoped_scans: 0,
        }
    }
}

/// Which `Globals` uniform buffer `Target::composite` currently binds at `@group(0) @binding(0)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositeGlobalsState {
    /// Bound to `Renderer::globals`.
    Main,
    /// Bound to `Target::composite_globals` (per-layer `ScrollFade::stops`).
    Custom,
    /// Backing buffer was replaced or dropped; `prepare_layers_inner` must rebind `composite`.
    Stale,
}

pub struct Target {
    pub identity: u64,
    pub composite_parent: Option<(u64, u32)>,
    pub composite_slab_gen: u64,
    pub composite_globals: Option<(rune_staging::OwnedBuffer, [u32; 8])>,
    pub composite_globals_state: CompositeGlobalsState,
    pub texture: rune_staging::OwnedTexture,
    pub view: rune_gpu::TextureView,
    pub slab_slot: slab::SlabSlot,
    pub slab_gen: u64,
    pub composite: rune_gpu::BindGroup,
    pub base: rune_gpu::BindGroup,
    /// On-demand bind groups for the image pages this target's own instances draw, indexed by page;
    /// pages not drawn by this target stay `None`.
    pub images: Vec<Option<rune_gpu::BindGroup>>,
    /// On-demand bind groups for secondary glyph atlas pages (`page - 1`) this target's own
    /// instances draw, indexed by secondary page; unused pages stay `None`.
    pub glyphs: Vec<Option<rune_gpu::BindGroup>>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `images`.
    pub bound_images: Vec<(usize, u64)>,
    /// Sparse `(page_index, version)` pairs for every currently `Some` slot in `glyphs`.
    pub bound_glyphs: Vec<(usize, u64)>,
    /// Deduplicated image page indices drawn directly into this target in the current frame.
    pub needed_images: Vec<usize>,
    /// Deduplicated secondary glyph page indices drawn directly into this target in the current frame.
    pub needed_glyphs: Vec<usize>,
    /// Deduplicated image page indices baked into this target's cached raster (`cache.is_some()`).
    pub cached_images: Vec<usize>,
    pub blur: Option<layer_blur::Scratch>,
    pub shader: Option<element_shader::Scratch>,
    /// The node and signature of the cached content, if this target is kept.
    pub cache: Option<(u64, u64)>,
    pub last_used: u64,
    pub content_size: [f32; 2],
    /// The `Layers::bindings` generation the base bind group was made against.
    pub binding: u64,
    /// Content fingerprint of this target's last uncached render, whether `encode_layers_timed`
    /// has encoded it, its submission/loss/error epochs and image-page bitmask, and whether the
    /// current frame may reuse it without re-rendering.
    pub rendered_sig: Option<scan::LayerRenderSig>,
    pub rendered_image_mask: u64,
    pub encoded_lost_gen: u64,
    pub encoded_error_gen: u64,
    pub encode_sync: std::sync::Arc<encode::TargetEncodeSync>,
    pub skip_render: bool,
    /// Test-only: the outline texture's height the base bind group was made against.
    #[cfg(any(test, feature = "test-hooks"))]
    pub outline_rows: u32,
}

impl Describe for Target {
    /// What the plan reads about it: its size, what it keeps and what it costs, with no handle.
    fn held(&self) -> Held {
        Held {
            size: [self.texture.width(), self.texture.height()],
            bytes: Renderer::target_bytes(self),
            cache: self.cache,
            last_used: self.last_used,
            content: self.content_size,
        }
    }
}

pub use crate::layers_core::LayerStats;

pub fn union(a: &mut [f32; 4], b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] { return; }
    a[0] = a[0].min(b[0]); a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]); a[3] = a[3].max(b[3]);
}

impl LayersFxExt for crate::Renderer {
    fn target_bytes(t: &Target) -> u64 {
        let mut bytes = u64::from(t.texture.width()) * u64::from(t.texture.height())
            * u64::from(t.texture.format().block_copy_size(None).unwrap());
        if let Some(shader) = &t.shader {
            bytes += shader.bytes();
        }
        if t.composite_globals.is_some() {
            bytes += std::mem::size_of::<Globals>() as u64;
        }
        bytes
    }

    /// Whether layer `index` needs a target of its own to draw as asked, while planning.
    fn isolates(&self, index: usize) -> bool {
        let l = &self.layers.plan[index];
        if l.inline_cutout != cutout::InlineCutout::None {
            return false;
        }
        let additive_parent = l.parent.is_some_and(|p| self.layers.plan[p].blend == Blend::PlusLighter);
        let scopes_blend = self.layers.plan[index + 1..]
            .iter()
            .take_while(|c| c.begin < l.end)
            .any(|c| c.parent == Some(index) && c.planned != Planned::Hidden && !c.blend_mode.is_normal());
        l.isolated || scopes_blend || !l.blend_mode.is_normal() || spec_isolates(l.cache.is_some(), l.shader.is_some() || l.mask.is_some() || l.motion_blur.is_some() || l.scroll_fade_blur.is_some() || l.drop_shadow.is_some() || l.fade_stops.is_some(), l.opacity, l.blend, additive_parent, l.blur, l.fade, l.clip, l.turn.is_some(), l.hole)
    }

    #[inline]
    fn add_layer_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if let Some(h) = layers::hooks::get() {
            (h.add_layer_format)(self, device, format);
        }
    }

    fn add_layer_format_impl(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.layers.pipelines.iter().any(|(f, _)| *f == format) { return; }
        // With the standard `"vs"` vertex entry, the layer composite pipeline for `format` is
        // identical to the renderer's own main or `extra` uber pipeline; clone instead of
        // compiling a duplicate.
        let pipeline = if self.vertex_entry == "vs" {
            if format == self.format {
                Some(self.pipeline.clone())
            } else {
                self.extra.iter().find(|(f, _)| *f == format).map(|(_, p)| p.clone())
            }
        } else {
            None
        };
        let pipeline = pipeline.unwrap_or_else(|| {
            self.cached_uber_pipeline(device, format, "vs", Blend::SourceOver)
        });
        self.layers.pipelines.push((format, pipeline));
        hooks::ensure_shader_layer_formats(self, device, format);
        self.ensure_blend_modes_for_format(device, format);
    }

    /// Total Gaussian blur render passes encoded by the current frame's prepared layers
    /// (individual `Disposition::Render` layer blurs plus batched `BlurAtlas` H/V passes).
    fn blur_passes(&self) -> usize {
        let mut passes = self.layers.blur_atlas.blur_passes();
        for (index, t) in self.layers.targets.iter().enumerate() {
            let Some(t) = t else { continue };
            if matches!(self.layers.planner.dispositions.get(index), Some(Disposition::Render { .. }))
                && !t.skip_render
                && let Some(blur) = t.blur.as_ref()
            {
                passes += blur.passes();
            }
        }
        passes
    }

    /// Nearest materialized offscreen parent composite key `(parent_identity, slab_slot)`,
    /// matching either an enclosing `Target` or an enclosing `BlurAtlas` tile hosting non-plain
    /// child layers.
    fn layer_parent_key(&self, mut layer: Option<usize>) -> Option<(u64, u32)> {
        while let Some(index) = layer {
            if let Some(t) = self.layers.targets.get(index).and_then(Option::as_ref) {
                return Some((t.identity, t.slab_slot.index()));
            }
            if let Some(slot) = self.layers.blur_atlas.tile_slab_slot_for(index) {
                return Some((blur_atlas::ATLAS_PARENT_ID, slot));
            }
            layer = self.layers.plan[index].parent;
        }
        None
    }

    fn layer_blend(&self, target: Option<usize>) -> Blend {
        target.map_or(Blend::SourceOver, |p| self.layers.plan[p].blend)
    }

    #[cfg(feature = "media")]
    fn position_layer_surfaces(&self, queue: &rune_gpu::Queue) {
        let Some(s) = &self.surfaces else { return };
        for index in 0..s.len() {
            let before = s.before_instance(index);
            let layer = self.layers.plan.iter().rposition(|l| before > l.begin && before <= l.end);
            let bounds = self.layer_target(layer).map_or(
                [0.0, 0.0, self.layers.viewport.0 as f32, self.layers.viewport.1 as f32],
                |p| self.layers.planner.dispositions.get(p).map_or([0.0; 4], |d| d.rect()));
            // prepare_surfaces may precede prepare on the first frame.
            if bounds[2] > 0.0 && bounds[3] > 0.0 { s.target(queue, index, bounds); }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersFxExt {
    fn target_bytes(p0: &Target) -> u64;
    fn isolates(&self, p0: usize) -> bool;
    fn add_layer_format(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat);
    fn add_layer_format_impl(&mut self, p0: &rune_gpu::Device, p1: rune_gpu::TextureFormat);
    fn blur_passes(&self) -> usize;
    fn layer_parent_key(&self, p0: Option<usize>) -> Option<(u64, u32)>;
    fn layer_blend(&self, p0: Option<usize>) -> Blend;
    #[cfg(feature = "media")]
    fn position_layer_surfaces(&self, p0: &rune_gpu::Queue);
}

impl LayersPrivFxExt for crate::Renderer {

    /// A target of `size`, backed by a slot in the shared projection and quad buffer slabs.
    fn make_target(&mut self, device: &rune_gpu::Device, size: [u32; 2]) -> Target {
        let (width, height) = (size[0], size[1]);
        let texture = rune_staging::OwnedTexture::from(device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("isolated group"), size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: rune_gpu::TextureDimension::D2,
            format: self.layer_format(), usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING | rune_gpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        }));
        let view = texture.create_view(&Default::default());
        let slab_slot = self.layers.slabs.alloc_slot(device);
        let slab_gen = self.layers.slabs.generation();
        let proj_binding = self.layers.slabs.projection_binding(slab_slot.index());
        let base = slab::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &self.atlas, &self.image_sampler, proj_binding);
        let composite = Self::bind_group(device, &self.bind_layout, &self.globals, self.uber.outlines(), &self.atlas, &texture, &self.image_sampler, None);
        self.layers.allocations += 1;
        crate::build_obs::emit_layer_target_allocated(size, texture.format(), false);
        Target { texture, view, slab_slot, slab_gen,
            identity: self.layers.allocations, composite_parent: None, composite_slab_gen: slab_gen,
            composite_globals: None, composite_globals_state: CompositeGlobalsState::Main,
            base, composite, images: Vec::new(), glyphs: Vec::new(),
            bound_images: Vec::new(), bound_glyphs: Vec::new(), needed_images: Vec::new(), needed_glyphs: Vec::new(), cached_images: Vec::new(),
            blur: None, shader: None,
            cache: None, last_used: 0, content_size: [0.0; 2], binding: self.layers.bindings,
            rendered_sig: None, rendered_image_mask: 0, encoded_lost_gen: 0, encoded_error_gen: 0,
            encode_sync: std::sync::Arc::new(encode::TargetEncodeSync::default()), skip_render: false,
            #[cfg(any(test, feature = "test-hooks"))]
            outline_rows: self.uber.outlines().map_or(0, rune_gpu::Texture::height) }
    }

    fn layer_target(&self, mut layer: Option<usize>) -> Option<usize> {
        while let Some(index) = layer {
            if self.layers.targets[index].is_some() { return Some(index); }
            layer = self.layers.plan[index].parent;
        }
        None
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
trait LayersPrivFxExt {
    fn make_target(&mut self, p0: &rune_gpu::Device, p1: [u32; 2]) -> Target;
    fn layer_target(&self, p0: Option<usize>) -> Option<usize>;
}
