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
pub mod filter;
pub mod hooks;
pub mod mask;
pub mod motion_blur;
pub mod scroll_fade_blur;
pub mod plan;
pub use crate::layers_core::policy;
pub(crate) mod fx_ext;
pub(crate) mod fx_table;
// Kept in `layers` so submodules using `use super::*;` (such as `prepare.rs`) see `LayersEncodeFxExt`.
#[allow(unused_imports)]
use fx_ext::LayersEncodeFxExt as _;
pub(crate) mod prepare;
pub mod rest;
pub mod scan;
pub mod slab;
mod target;
pub mod tiles;
pub use target::{CompositeGlobalsState, Target};
pub(crate) use target::{LayersFxExt, LayersPrivFxExt};
pub use hooks::{
    register_layer_effects, register_layer_isolation, register_layer_shader_effects,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::{layer_effects_registered, layer_shader_effects_registered};
pub use crate::layers_core::policy::*;
use scan::PlanGuard;
use bindings::PageBindings;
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
    pub pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    pub blend_pipelines: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    pub affine: Option<affine::AffinePipelines>,
    pub filtered_affine: Option<filter::FilteredAffinePipelines>,
    pub mip_sampler: Option<rune_gpu::Sampler>,
    pub mipmap_gen: Option<std::sync::Mutex<rune_gpu::MipmapGenerator>>,
    pub mask: Option<mask::MaskPipelines>,
    pub cutout: Option<cutout::InlineCutoutPipelines>,
    pub inline_cutouts: Vec<cutout::InlineCutoutDraw>,
    pub motion_blur: Option<motion_blur::MotionBlurPipelines>,
    pub scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState,
    pub drop_shadow: drop_shadow::DropShadowState,
    pub blur: Option<layer_blur::Pipeline>,
    /// Shared blur intermediate textures reused sequentially across all blurred layers in a frame.
    pub blur_pool: layer_blur::ScratchPool,
    /// Shared per-frame blur atlas batching concurrent presence-transition blurs (`Transition::blur`).
    pub blur_atlas: blur_atlas::BlurAtlasState,
    pub slabs: slab::LayerSlabs,
    pub allocations: u64,
    pub frame_stamp: u64,
    /// Set by `prepare_layers` when any isolated layer has `Disposition::Render { cache: Some(_), .. }`
    /// and cleared once `encode_layers_timed` populates it.
    pub cache_render_pending: std::sync::atomic::AtomicBool,
    /// Snapshot of renderer/stream inputs `plan` was built against (`None` if empty or unclosed).
    pub plan_guard: Option<PlanGuard>,
    /// Per-renderer `rune.render.layers_cpu` heap-breakdown lease (auto-released on `Drop`).
    pub(crate) layers_cpu_gauge: procwatch::Lease,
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

/// Typed downcast helpers on the raw [`crate::layers_core::LayersCore::fx`] slot so FX code can
/// borrow `&mut Layers` disjointly from sibling core fields on `LayersCore`.
#[doc(hidden)]
#[allow(dead_code)]
pub trait LayersFxSlotExt {
    fn layers_ref(&self) -> Option<&Layers>;
    fn layers_mut(&mut self) -> Option<&mut Layers>;
    fn layers_or_init(&mut self) -> &mut Layers;
}

impl LayersFxSlotExt for Option<Box<dyn crate::layers_core::LayersFxBackend>> {
    #[inline]
    fn layers_ref(&self) -> Option<&Layers> {
        self.as_deref()?.as_any().downcast_ref::<Layers>()
    }

    #[inline]
    fn layers_mut(&mut self) -> Option<&mut Layers> {
        self.as_deref_mut()?.as_any_mut().downcast_mut::<Layers>()
    }

    #[inline]
    fn layers_or_init(&mut self) -> &mut Layers {
        if !self.as_deref().is_some_and(|b| b.as_any().is::<Layers>()) {
            *self = Some(Box::new(Layers::default()));
        }
        self.as_deref_mut()
            .and_then(|b| b.as_any_mut().downcast_mut::<Layers>())
            .expect("just inserted Layers")
    }
}

/// Typed downcast helpers on [`crate::layers_core::LayersCore`] for FX callers and test accessors.
#[doc(hidden)]
#[allow(dead_code)]
pub trait LayersFxStateExt {
    fn fx_state(&self) -> Option<&Layers>;
    fn fx_state_mut(&mut self) -> Option<&mut Layers>;
    fn fx_state_or_init(&mut self) -> &mut Layers;
}

impl LayersFxStateExt for crate::layers_core::LayersCore {
    #[inline]
    fn fx_state(&self) -> Option<&Layers> {
        self.fx.layers_ref()
    }

    #[inline]
    fn fx_state_mut(&mut self) -> Option<&mut Layers> {
        self.fx.layers_mut()
    }

    #[inline]
    fn fx_state_or_init(&mut self) -> &mut Layers {
        self.fx.layers_or_init()
    }
}

/// Mirrors the core-visible subset of `plan` into `LayersCore::plan` without allocating when empty.
#[inline]
pub(crate) fn sync_core_plan(plan: &[Layer], core_plan: &mut Vec<crate::layers_core::CoreLayer>) {
    core_plan.clear();
    if plan.is_empty() {
        return;
    }
    core_plan.extend(plan.iter().map(|l| crate::layers_core::CoreLayer {
        begin: l.begin,
        end: l.end,
        cache: l.cache,
        blur: l.blur,
        blur_atlas: l.blur_atlas,
        turn: l.turn,
        shader: l.shader,
        mask: l.mask,
        motion_blur: l.motion_blur,
        scroll_fade_blur: l.scroll_fade_blur,
        drop_shadow: l.drop_shadow,
    }));
}

impl Layers {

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
        if let Some(f) = &mut self.filtered_affine { f.drop_shader_module(); }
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
        if retained_start > retained_end {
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
                    } else if l.uses_filtered_composite() || matches!(
                        l.turn,
                        Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_))
                    ) {
                        if filter::lookup_pipeline(self, format, blend_mode, l.uses_filtered_composite()).is_none() {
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

    /// Whether `plan` is non-empty and its `plan_guard` matches `instance_len`.
    #[inline]
    pub(crate) fn plan_guard_matches(&self, instance_len: usize) -> bool {
        !self.plan.is_empty() && self.plan_guard.is_some_and(|g| g.instance_len == instance_len)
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
            .map(<Renderer as LayersFxExt>::target_bytes).sum::<u64>()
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
    pub(crate) fn clear_blend_and_affine(&mut self) {
        self.blend_pipelines.clear();
        self.affine = None;
        self.filtered_affine = None;
    }

    #[cfg(feature = "media")]
    pub(crate) fn invalidate_for_changed_surfaces(&mut self, changed: &[u32]) {
        if changed.is_empty() || self.plan.is_empty() { return; }
        let sorted = changed.len() > 8 && changed.is_sorted();
        let (mut invalidate_ba, mut invalidate_sfb, mut invalidate_ds) = (false, false, false);
        for (idx, l) in self.plan.iter().enumerate() {
            let hit = if sorted {
                let p = changed.partition_point(|&b| b <= l.begin);
                p < changed.len() && changed[p] <= l.end
            } else {
                changed.iter().any(|&b| b > l.begin && b <= l.end)
            };
            if !hit { continue; }
            if let Some(t) = self.targets.get_mut(idx).and_then(Option::as_mut) { t.invalidate_render_reuse(); }
            invalidate_ba |= l.blur_atlas || l.blur > 0.0;
            invalidate_sfb |= l.scroll_fade_blur.is_some();
            invalidate_ds |= l.drop_shadow.is_some();
        }
        if invalidate_ba { self.blur_atlas.invalidate_render_reuse(); }
        if invalidate_sfb { self.scroll_fade_blur.invalidate_render_reuse(); }
        if invalidate_ds { self.drop_shadow.invalidate_render_reuse(); }
    }
}

impl crate::layers_core::LayersFxBackend for Layers {
    fn as_any(&self) -> &dyn std::any::Any { self }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any { self }
    fn has_targets(&self) -> bool { Layers::has_targets(self) }
    fn has_any_targets(&self) -> bool { Layers::has_any_targets(self) }
    fn has_spares(&self) -> bool { Layers::has_spares(self) }
    #[cfg(feature = "media")]
    fn has_materialized_targets(&self) -> bool { Layers::has_materialized_targets(self) }
    fn target_image_bind(&self, index: usize, page: usize) -> &rune_gpu::BindGroup {
        Layers::target_image_bind(self, index, page)
    }
    fn target_glyph_bind(
        &self,
        index: usize,
        page: usize,
    ) -> (Option<&rune_gpu::BindGroup>, &rune_gpu::BindGroup) {
        Layers::target_glyph_bind(self, index, page)
    }
    fn clear_blend_and_affine(&mut self) { Layers::clear_blend_and_affine(self); }
    #[cfg(feature = "media")]
    fn invalidate_for_changed_surfaces(&mut self, changed: &[u32]) {
        Layers::invalidate_for_changed_surfaces(self, changed);
    }
    fn in_place(&self) -> bool { Layers::in_place(self) }
    fn plan_is_empty(&self) -> bool { Layers::plan_is_empty(self) }
    fn plan_guard_matches(&self, instance_len: usize) -> bool {
        Layers::plan_guard_matches(self, instance_len)
    }
    fn has_pending_cache_renders(&self) -> bool { Layers::has_pending_cache_renders(self) }
    fn has_ready_pose_targets(
        &self,
        format: rune_gpu::TextureFormat,
        instance_count: u32,
        require_encoded: bool,
    ) -> bool {
        Layers::has_ready_pose_targets(self, format, instance_count, require_encoded)
    }
    fn chrome_quads_outside_isolated_layers(&self, plan: &rune_present::PosePlan) -> bool {
        Layers::chrome_quads_outside_isolated_layers(self, plan)
    }
    fn plan_disjoint_from_pose_range(&self, retained_start: usize, retained_end: usize) -> bool {
        Layers::plan_disjoint_from_pose_range(self, retained_start, retained_end)
    }
    fn transform_edges_to_screen(
        &self,
        start: usize,
        edges: [f32; 4],
        include_self_blur: bool,
    ) -> Option<[f32; 4]> {
        Layers::transform_edges_to_screen(self, start, edges, include_self_blur)
    }
    fn enclosing_layer_sig_for_instance(
        &self,
        pending: crate::layers_core::PendingEffectSlices<'_>,
        at: u32,
    ) -> Option<Option<crate::hash_bits::EnclosingLayerSig>> {
        Layers::enclosing_layer_sig_for_instance(self, pending, at)
    }
    fn trim_spare(&mut self, limit: u64, max_targets: usize) {
        Layers::trim_spare(self, limit, max_targets);
    }
    fn drop_effect_shader_modules(&mut self) { Layers::drop_effect_shader_modules(self); }
    fn tick_retained_age(&mut self) { Layers::tick_retained_age(self); }
    fn invalidate_caches_for_image_page(&mut self, page: usize) {
        Layers::invalidate_caches_for_image_page(self, page);
    }
    fn prune_stale_image_bindings(&mut self, pb: &mut PageBindings) {
        Layers::prune_stale_image_bindings(self, pb);
    }
    fn prune_stale_glyph_bindings(&mut self, pb: &mut PageBindings) {
        Layers::prune_stale_glyph_bindings(self, pb);
    }
    fn bump_image_page_content_targets(&mut self, page: usize) {
        if let Some(h) = hooks::get() {
            (h.bump_image_page_content_targets)(self, page);
        }
    }
    fn on_atlas_content_bump(&mut self) {
        self.blur_atlas.invalidate_render_reuse();
    }
    fn on_image_content_bump(&mut self) {
        Layers::on_image_content_bump(self);
    }
    fn clear_images_targets(&mut self) {
        if let Some(h) = hooks::get() {
            (h.clear_images_targets)(self);
        }
    }
    fn on_upload_loss(&mut self) {
        Layers::on_upload_loss(self);
    }
    fn layer_step_at(&self, begin: u32) -> Option<rune_paint::backdrop_math::LayerStep> {
        Layers::layer_step_at(self, begin)
    }
    fn sync_cpu_gauge(&mut self, core_bytes: usize) {
        Layers::sync_cpu_gauge(self, core_bytes);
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
            filtered_affine: None,
            mip_sampler: None,
            mipmap_gen: None,
            mask: None,
            cutout: None,
            inline_cutouts: Vec::new(),
            motion_blur: None,
            scroll_fade_blur: scroll_fade_blur::ScrollFadeBlurState::default(),
            drop_shadow: drop_shadow::DropShadowState::default(),
            blur: None,
            blur_pool: layer_blur::ScratchPool::default(),
            blur_atlas: blur_atlas::BlurAtlasState::default(),
            slabs: slab::LayerSlabs::default(),
            allocations: 0,
            frame_stamp: 0,
            cache_render_pending: std::sync::atomic::AtomicBool::new(false),
            plan_guard: None,
            layers_cpu_gauge: procwatch::Lease::empty(&rest::LAYERS_CPU_GAUGE),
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

pub use crate::layers_core::LayerStats;

pub fn union(a: &mut [f32; 4], b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] { return; }
    a[0] = a[0].min(b[0]); a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]); a[3] = a[3].max(b[3]);
}
