//! Unconditionally compiled core layer state, shared descriptor/policy/tracker/slab helpers, and
//! backend hook seams decoupling core `Renderer` / `WarmRenderer` logic from the optional FX
//! compositor (`layers`, `backdrop_blur`, `effect_warm`).

#![forbid(unsafe_code)]
#![cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]

#[cfg(not(any(feature = "layer-effects", test)))]
pub mod compat;
pub mod descriptor;
pub mod encode_tracker;
pub mod fx_hooks;
#[cfg(any(feature = "layer-effects", test))]
mod fwd;
pub mod page_bindings;
pub mod policy;
pub mod prewarm;
mod purge;
pub mod slab_bind;

pub use fx_hooks::{
    BackdropBlurBackend, EffectWarmBackend, EffectWarmSlot, FxBootstrap, FxMakeHooks, FxSend,
    LayersFxBackend, TargetBinds, fx_bootstrap, fx_make_hooks, register_fx_bootstrap,
    register_fx_make_hooks,
};
pub use prewarm::PrewarmEffects;

use descriptor::DescriptorCommit;
use encode_tracker::EncodeTracker;
use page_bindings::PageBindings;
use policy::{BudgetSync, DEFAULT_CACHE_BUDGET, SparePolicy};

/// Drawn frames an unused spare layer target stays warm before frame-cadence expiry or a periodic
/// active soft trim (`Renderer::trim_unused`) evicts it (`120` frames ≈ `0.73 s` at `165 Hz`,
/// `2.0 s` at `60 Hz`; frame-cadence sweep on `(stamp & 15) == 0` reclaims within `120–135` frames).
pub const SPARE_TRIM_GRACE_FRAMES: u64 = 120;

/// Rust-heap breakdown gauge tracking CPU-side layer plan/target/bind-group/hazard vectors
/// (strictly separate from `GpuLogical` texture/slab residency).
pub static LAYERS_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.layers_cpu");

/// Rust-heap breakdown gauge tracking CPU-side [`rune_staging::Staging`] ring bookkeeping
/// containers (strictly separate from `GpuLogical` staging buffer residency).
pub static STAGING_CPU_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.render.staging_cpu");

/// Resource/pass counters for diagnostics. The ordinary path creates no layer resources.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStats {
    pub targets: usize,
    pub bytes: u64,
    pub extra_passes: usize,
    pub allocations: u64,
}

/// Minimal planned-layer record carried by [`LayersCore`] when the FX compositor is absent.
#[derive(Clone, Copy)]
pub struct CoreLayer {
    pub begin: u32,
    pub end: u32,
    pub cache: Option<(u64, u64)>,
    pub blur: f32,
    pub blur_atlas: bool,
    pub turn: Option<crate::LayerTransform>,
    pub shader: Option<usize>,
    pub mask: Option<usize>,
    pub motion_blur: Option<usize>,
    pub scroll_fade_blur: Option<usize>,
    pub drop_shadow: Option<usize>,
}

/// Core FX-free layer state stored on `Renderer` and `WarmRenderer` when the FX compositor is
/// compiled out, delegating optional FX queries to [`Self::fx`].
pub struct LayersCore {
    pub plan: Vec<CoreLayer>,
    pub target_binds: Vec<Option<TargetBinds>>,
    pub viewport: (u32, u32),
    pub page_bindings: PageBindings,
    pub bindings: u64,
    pub atlas_content_gen: u64,
    pub atlas_structural_gen: u64,
    pub image_content_gen: u64,
    pub image_structural_gen: u64,
    pub encode_tracker: EncodeTracker,
    pub cache_budget: u64,
    pub budget_sync: BudgetSync,
    pub spare_policy: SparePolicy,
    pub explicit_formats: Vec<rune_gpu::TextureFormat>,
    pub secondary_hdr: bool,
    pub hazards: crate::hash_bits::LayerHazards,
    pub top_scopes: Vec<(u32, u32)>,
    pub additive: Option<(rune_gpu::RenderPipeline, rune_gpu::RenderPipeline)>,
    pub element_shaders: Option<crate::element_shader::Cache>,
    pub sync_element_shaders: bool,
    pub pending_shaders: Vec<crate::element_shader::ElementShaderDraw>,
    pub pending_masks: Vec<rune_paint::LayerMaskDraw>,
    pub pending_motion_blurs: Vec<rune_paint::LayerMotionBlurDraw>,
    pub pending_scroll_fade_blurs: Vec<rune_paint::LayerScrollFadeBlurDraw>,
    pub pending_drop_shadows: Vec<rune_paint::LayerDropShadowDraw>,
    pub pending_backdrop_filters: Vec<rune_paint::BackdropFilterDraw>,
    pub effect_backdrops: rune_paint::EffectBackdropState,
    pub blur_cohort: Vec<rune_paint::BlurCohortSlot>,
    pub descriptor_commit: DescriptorCommit,
    #[cfg_attr(any(feature = "layer-effects", test), allow(dead_code))]
    pub(crate) staging_cpu_gauge: std::sync::Mutex<procwatch::Lease>,
    pub fx: Option<Box<dyn LayersFxBackend>>,
}

impl Default for LayersCore {
    fn default() -> Self {
        Self {
            plan: Vec::new(),
            target_binds: Vec::new(),
            viewport: (0, 0),
            page_bindings: PageBindings::default(),
            bindings: 0,
            atlas_content_gen: 1,
            atlas_structural_gen: 1,
            image_content_gen: 1,
            image_structural_gen: 1,
            encode_tracker: EncodeTracker::default(),
            cache_budget: DEFAULT_CACHE_BUDGET,
            budget_sync: BudgetSync::Default(DEFAULT_CACHE_BUDGET),
            spare_policy: SparePolicy::STANDARD,
            explicit_formats: Vec::new(),
            secondary_hdr: false,
            hazards: crate::hash_bits::LayerHazards::default(),
            top_scopes: Vec::new(),
            additive: None,
            element_shaders: None,
            sync_element_shaders: false,
            pending_shaders: Vec::new(),
            pending_masks: Vec::new(),
            pending_motion_blurs: Vec::new(),
            pending_scroll_fade_blurs: Vec::new(),
            pending_drop_shadows: Vec::new(),
            pending_backdrop_filters: Vec::new(),
            effect_backdrops: rune_paint::EffectBackdropState::default(),
            blur_cohort: Vec::new(),
            descriptor_commit: DescriptorCommit::default(),
            staging_cpu_gauge: std::sync::Mutex::new(procwatch::Lease::empty(&STAGING_CPU_GAUGE)),
            fx: None,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<LayersCore>();
};

#[cfg_attr(any(feature = "layer-effects", test), allow(dead_code))]
impl LayersCore {
    pub fn with_spare_policy(spare_policy: SparePolicy) -> Self {
        Self {
            spare_policy,
            ..Self::default()
        }
    }

    #[inline]
    pub fn fx_ref<T: LayersFxBackend>(&self) -> Option<&T> {
        self.fx.as_deref()?.as_any().downcast_ref::<T>()
    }

    #[inline]
    pub fn fx_mut<T: LayersFxBackend>(&mut self) -> Option<&mut T> {
        self.fx.as_deref_mut()?.as_any_mut().downcast_mut::<T>()
    }

    #[inline]
    pub fn fx_or_insert_with<T: LayersFxBackend>(&mut self, init: impl FnOnce() -> T) -> &mut T {
        if !self.fx.as_deref().is_some_and(|b| b.as_any().is::<T>()) {
            self.fx = Some(Box::new(init()));
        }
        self.fx
            .as_deref_mut()
            .and_then(|b| b.as_any_mut().downcast_mut::<T>())
            .expect("just inserted LayersFxBackend of type T")
    }

    #[inline]
    pub fn has_targets(&self) -> bool {
        self.fx.as_deref().is_some_and(LayersFxBackend::has_targets)
    }

    #[inline]
    pub fn has_any_targets(&self) -> bool {
        self.fx
            .as_deref()
            .is_some_and(LayersFxBackend::has_any_targets)
    }

    #[inline]
    pub(crate) fn has_spares(&self) -> bool {
        self.fx.as_deref().is_some_and(LayersFxBackend::has_spares)
    }

    #[cfg(feature = "media")]
    #[inline]
    pub(crate) fn has_materialized_targets(&self) -> bool {
        self.target_binds.iter().any(Option::is_some)
    }

    #[inline]
    pub(crate) fn target_image_bind(&self, index: usize, page: usize) -> &rune_gpu::BindGroup {
        let t = self.target_binds[index].as_ref().unwrap();
        t.images.get(page).and_then(Option::as_ref).unwrap_or(&t.base)
    }

    #[inline]
    pub(crate) fn target_glyph_bind(
        &self,
        index: usize,
        page: usize,
    ) -> (Option<&rune_gpu::BindGroup>, &rune_gpu::BindGroup) {
        let t = self.target_binds[index].as_ref().unwrap();
        (t.glyphs.get(page).and_then(Option::as_ref), &t.base)
    }

    #[inline]
    pub(crate) fn blur_cohort(&self) -> &[rune_paint::BlurCohortSlot] {
        &self.blur_cohort
    }

    #[inline]
    pub(crate) fn set_blur_cohort(&mut self, cohort: &[rune_paint::BlurCohortSlot]) {
        self.blur_cohort.clear();
        self.blur_cohort.extend_from_slice(cohort);
    }

    #[inline]
    pub(crate) fn clear_blend_and_affine(&mut self) {}

    #[cfg(feature = "media")]
    #[inline]
    pub(crate) fn invalidate_for_changed_surfaces(&mut self, changed: &[u32]) {
        for (idx, l) in self.plan.iter().enumerate() {
            if changed.iter().any(|&b| b > l.begin && b <= l.end)
                && let Some(t) = self.target_binds.get_mut(idx).and_then(Option::as_mut)
            {
                t.invalidate_render_reuse();
            }
        }
    }

    #[inline]
    pub fn drop_effect_shader_modules(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.drop_effect_shader_modules();
        }
    }

    #[inline]
    pub fn plan_is_empty(&self) -> bool {
        self.plan.is_empty()
    }

    #[inline]
    pub fn in_place(&self) -> bool {
        self.fx.as_deref().is_none_or(LayersFxBackend::in_place)
    }

    #[inline]
    pub fn has_pending_cache_renders(&self) -> bool {
        self.fx
            .as_deref()
            .is_some_and(LayersFxBackend::has_pending_cache_renders)
    }

    #[inline]
    pub fn top_scopes_for(&self, _: usize) -> Option<&[(u32, u32)]> {
        None
    }

    #[inline]
    pub fn binding_generation(&self) -> u64 {
        self.bindings
    }

    #[inline]
    pub fn tick_retained_age(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.tick_retained_age();
        }
    }

    #[inline]
    pub fn trim_spare(&mut self, limit: u64) {
        if let Some(fx) = &mut self.fx {
            fx.trim_spare(limit);
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[inline]
    pub fn clear_all(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.clear_all();
        }
    }

    #[inline]
    pub fn invalidate_caches_for_image_page(&mut self, page: usize) {
        if let Some(fx) = &mut self.fx {
            fx.invalidate_caches_for_image_page(page);
        }
    }

    #[inline]
    pub fn prune_stale_image_bindings(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.prune_stale_image_bindings();
        }
    }

    #[inline]
    pub fn prune_stale_glyph_bindings(&mut self) {
        if let Some(fx) = &mut self.fx {
            fx.prune_stale_glyph_bindings();
        }
    }

    #[inline]
    pub(crate) fn has_ready_pose_targets(
        &self,
        _: rune_gpu::TextureFormat,
        _: u32,
        _: bool,
    ) -> bool {
        true
    }

    #[inline]
    pub(crate) fn chrome_quads_outside_isolated_layers(&self, _: &rune_present::PosePlan) -> bool {
        true
    }

    #[inline]
    pub fn is_explicit_format(&self, f: rune_gpu::TextureFormat) -> bool {
        self.explicit_formats.contains(&f)
    }

    pub fn note_explicit_format(&mut self, f: rune_gpu::TextureFormat) {
        if !self.explicit_formats.contains(&f) {
            self.explicit_formats.push(f);
        }
    }

    pub fn plan_disjoint_from_pose_range(&self, start: usize, end: usize) -> bool {
        start <= end
            && self.pending_backdrop_filters.is_empty()
            && self.effect_backdrops.pending.is_empty()
            && self.pending_scroll_fade_blurs.is_empty()
            && self.pending_shaders.is_empty()
    }

    #[inline]
    pub fn bump_atlas_content_gen(&mut self) {
        self.atlas_content_gen = self.atlas_content_gen.wrapping_add(1).max(1);
    }

    #[inline]
    pub fn bump_atlas_structural_gen(&mut self) {
        self.atlas_structural_gen = self.atlas_structural_gen.wrapping_add(1).max(1);
        self.bump_atlas_content_gen();
    }

    pub fn bump_all_image_content_versions(&mut self) {
        self.page_bindings.bump_image_mutation();
        for index in 0..self.page_bindings.image_content_versions.len() {
            let v = self.page_bindings.alloc_version();
            self.page_bindings.image_content_versions[index] = v;
        }
    }

    #[inline]
    pub fn bump_image_content_gen(&mut self) {
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
        self.bump_all_image_content_versions();
    }

    #[inline]
    pub fn bump_image_structural_gen_only(&mut self) {
        self.image_structural_gen = self.image_structural_gen.wrapping_add(1).max(1);
    }

    #[inline]
    pub fn bump_image_structural_gen(&mut self) {
        self.bump_image_structural_gen_only();
        self.bump_image_content_gen();
    }

    pub fn resize_image_versions(&mut self, len: usize) {
        self.page_bindings.image_versions.resize(len, 0);
        self.page_bindings.image_content_versions.resize(len, 0);
        self.page_bindings
            .uploaded_image_slots
            .resize_with(len, Vec::new);
    }

    pub fn clear_image_version(&mut self, index: usize) {
        self.page_bindings.image_versions[index] = 0;
        self.page_bindings.bump_image_mutation();
        if let Some(slots) = self.page_bindings.uploaded_image_slots.get_mut(index) {
            slots.clear();
        }
        self.bump_image_structural_gen_only();
    }

    pub fn sync_uploaded_image_slots(
        &mut self,
        page: usize,
        images: &rune_image::pixels::ImageAtlas,
    ) {
        self.page_bindings.sync_uploaded_image_slots(page, images);
    }

    pub fn bump_image_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
        self.bump_image_structural_gen_only();
    }

    pub fn bump_image_version_preserving_uvs(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.image_versions[index] = v;
        self.page_bindings.bump_image_mutation();
    }

    pub fn bump_image_page_content(&mut self, page: usize) {
        let v = self.page_bindings.alloc_version();
        if let Some(slot) = self.page_bindings.image_content_versions.get_mut(page) {
            *slot = v;
        }
        self.page_bindings.bump_image_mutation();
        self.image_content_gen = self.image_content_gen.wrapping_add(1).max(1);
        if let Some(fx) = &mut self.fx {
            fx.bump_image_page_content_targets(page);
        }
    }

    pub fn truncate_glyph_versions(&mut self, len: usize) {
        self.page_bindings.glyph_versions.truncate(len);
    }

    pub fn push_glyph_version(&mut self) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.glyph_versions.push(v);
    }

    pub fn bump_glyph_version(&mut self, index: usize) {
        let v = self.page_bindings.alloc_version();
        self.page_bindings.glyph_versions[index] = v;
    }

    pub fn bump_all_glyph_versions(&mut self, len: usize) {
        self.page_bindings.glyph_versions.resize(len, 0);
        for index in 0..len {
            let v = self.page_bindings.alloc_version();
            self.page_bindings.glyph_versions[index] = v;
        }
    }

    pub fn clear_images(&mut self) {
        self.page_bindings.image_versions.clear();
        self.page_bindings.image_content_versions.clear();
        self.page_bindings.uploaded_image_slots.clear();
        self.page_bindings.bump_image_mutation();
        if let Some(fx) = &mut self.fx {
            fx.clear_images_targets();
        }
    }

    pub fn on_upload_loss(&mut self) {
        self.bump_atlas_structural_gen();
        self.bump_image_structural_gen();
    }

    #[inline]
    pub fn transform_edges_to_screen(
        &self,
        _: usize,
        edges: [f32; 4],
        _: bool,
    ) -> Option<[f32; 4]> {
        edges.iter().all(|v| v.is_finite()).then_some(edges)
    }

    #[inline]
    pub fn enclosing_layer_sig_for_instance(
        &self,
        _: u32,
    ) -> Option<Option<crate::hash_bits::EnclosingLayerSig>> {
        Some(None)
    }
}