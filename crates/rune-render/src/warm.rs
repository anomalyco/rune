//! The `Send` state of a [`Renderer`] (`WarmRenderer`) and its attachment/detachment conversions.

use crate::{
    BatchBind, DeviceKey, Instance, Renderer, RunKind, breaker, damaged, dxbc, element_shader,
    fill, layers_core, pass::Backdrop, shader_check, upload, variant,
};

/// The `Send` state of a [`Renderer`]: every field except `surfaces` / `surface_importer` (the
/// lazy native surface renderer, which holds `!Send` platform handles such as macOS's
/// `CVMetalTextureCache`). Prewarm and warm-up threads construct and transfer a `WarmRenderer`
/// directly so `Send` is proved by the compiler without `unsafe`, then attach it via
/// [`Renderer::from_warm`].
#[doc(hidden)]
pub struct WarmRenderer {
    #[doc(hidden)]
    pub effect_warm: layers_core::EffectWarmSlot,
    #[doc(hidden)]
    pub pinned_building: variant::PinnedState,
    #[doc(hidden)]
    pub element_shader_worker: element_shader::CompileWorker,
    #[doc(hidden)]
    pub lcd: variant::Lcd,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub lcd_draining: crate::draw::compact_glyph::WorkerDrain,
    #[doc(hidden)]
    pub compact_glyphs: crate::draw::compact_glyph::CompactGlyphState,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub compact_glyph_draining: crate::draw::compact_glyph::WorkerDrain,
    #[doc(hidden)]
    pub first_frame_submitted: std::sync::atomic::AtomicBool,
    #[cfg(feature = "media")]
    #[doc(hidden)]
    pub surfaces_building: Option<Box<dyn crate::surface_hooks::SurfaceBuildingBackend>>,
    #[doc(hidden)]
    pub pipeline: rune_gpu::RenderPipeline,
    #[doc(hidden)]
    pub format: rune_gpu::TextureFormat,
    #[doc(hidden)]
    pub shader: Option<dxbc::Shaders>,
    #[doc(hidden)]
    pub layout: rune_gpu::PipelineLayout,
    #[doc(hidden)]
    pub vertex_entry: &'static str,
    #[doc(hidden)]
    pub uber_key: crate::pipelines::cache::UberKey,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    pub pipeline_cache: Option<crate::pipelines::cache::WeakCache>,
    #[doc(hidden)]
    pub extra: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    #[doc(hidden)]
    pub bind_group: rune_gpu::BindGroup,
    #[doc(hidden)]
    pub bind_layout: rune_gpu::BindGroupLayout,
    #[doc(hidden)]
    pub globals: rune_staging::OwnedBuffer,
    #[doc(hidden)]
    pub atlas: rune_staging::OwnedTexture,
    #[doc(hidden)]
    pub uber: variant::Uber,
    #[doc(hidden)]
    pub pinned: Option<Vec<Option<rune_gpu::RenderPipeline>>>,
    #[doc(hidden)]
    pub pinned_extra: Vec<(rune_gpu::TextureFormat, Vec<Option<rune_gpu::RenderPipeline>>)>,
    #[doc(hidden)]
    pub kinds: Vec<RunKind>,
    #[doc(hidden)]
    pub lcd_frame: bool,
    #[doc(hidden)]
    pub frame_wake: Option<std::sync::Arc<rune_core::live::Wake>>,
    #[doc(hidden)]
    pub stand_in: rune_staging::OwnedTexture,
    #[doc(hidden)]
    pub image_sampler: rune_gpu::Sampler,
    #[doc(hidden)]
    pub atlas_pages: Vec<(rune_staging::OwnedTexture, rune_gpu::BindGroup)>,
    #[doc(hidden)]
    pub images: Vec<Option<(upload::ImageSlotTexture, rune_gpu::BindGroup)>>,
    #[doc(hidden)]
    pub image_batches: Vec<(std::ops::Range<u32>, BatchBind)>,
    #[doc(hidden)]
    pub instances: rune_staging::GrowBuffer,
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub compact_glyphs_enabled: bool,
    #[doc(hidden)]
    pub count: u32,
    #[doc(hidden)]
    pub span_run_policy: crate::draw::SpanRunPolicy,
    #[doc(hidden)]
    pub layers: layers_core::LayersCore,
    #[doc(hidden)]
    pub srgb_blend: bool,
    #[doc(hidden)]
    pub effects: Vec<(u32, Instance)>,
    #[doc(hidden)]
    pub backdrops: Vec<Backdrop>,
    #[doc(hidden)]
    pub backdrop_used: bool,
    #[doc(hidden)]
    pub backdrop_blur: Option<Box<dyn layers_core::BackdropBlurBackend>>,
    #[doc(hidden)]
    pub breakers: breaker::Breakers,
    #[doc(hidden)]
    pub uber_check: shader_check::UberCheck,
    #[doc(hidden)]
    pub uber_check_seq: rune_core::machine::Seq,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)]
    pub uber_check_wake: shader_check::WakeSlot,
    #[doc(hidden)]
    pub uploads: upload::Uploads,
    #[doc(hidden)]
    pub fills: std::sync::Mutex<Option<fill::PendingFills>>,
    #[doc(hidden)]
    pub device_key: DeviceKey,
    #[doc(hidden)]
    pub is_software_adapter: bool,
    #[doc(hidden)]
    pub cpu_atlas_fills: bool,
    #[doc(hidden)]
    pub allow_atlas_t2t_copy: bool,
    #[doc(hidden)]
    pub max_texture_dim: u32,
    #[doc(hidden)]
    pub clear_quad: std::sync::OnceLock<rune_staging::OwnedBuffer>,
    #[doc(hidden)]
    pub damage: std::sync::Mutex<damaged::DamageState>,
}

#[cfg(not(target_arch = "wasm32"))]
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<WarmRenderer>();
};

#[cfg(any(test, feature = "test-hooks"))]
impl WarmRenderer {
    #[doc(hidden)]
    #[inline]
    pub fn layers_fx(&self) -> &crate::layers::Layers {
        use crate::layers::LayersFxStateExt as _;
        self.layers
            .fx_state()
            .expect("test-hooks initializes Layers FX slot")
    }

    #[doc(hidden)]
    #[inline]
    pub fn layers_fx_mut(&mut self) -> &mut crate::layers::Layers {
        use crate::layers::LayersFxStateExt as _;
        self.layers.fx_state_or_init()
    }

    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_fx(&self) -> Option<&crate::backdrop_blur::BackdropBlur> {
        use crate::backdrop_blur::BackdropBlurFxExt as _;
        self.backdrop_blur.blur_ref()
    }

    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_fx_mut(&mut self) -> Option<&mut crate::backdrop_blur::BackdropBlur> {
        use crate::backdrop_blur::BackdropBlurFxExt as _;
        self.backdrop_blur.blur_mut()
    }

    #[doc(hidden)]
    #[inline]
    pub fn effect_warm_fx(&self) -> &crate::effect_warm::EffectWarm {
        use crate::effect_warm::EffectWarmSlotFxExt as _;
        self.effect_warm
            .state_ref()
            .expect("test-hooks initializes EffectWarm FX slot")
    }

    #[doc(hidden)]
    #[inline]
    pub fn effect_warm_fx_mut(&mut self) -> &mut crate::effect_warm::EffectWarm {
        use crate::effect_warm::EffectWarmSlotFxExt as _;
        self.effect_warm.state_or_init()
    }
}

impl Renderer {
    /// Attaches a `WarmRenderer` as a `Renderer` with no native surface renderer.
    #[doc(hidden)]
    pub fn from_warm(warm: WarmRenderer) -> Renderer {
        let WarmRenderer {
            effect_warm,
            first_frame_submitted,
            #[cfg(feature = "media")]
            surfaces_building,
            pipeline,
            format,
            shader,
            layout,
            vertex_entry,
            uber_key,
            #[cfg(not(target_arch = "wasm32"))]
            pipeline_cache,
            extra,
            bind_group,
            bind_layout,
            globals,
            atlas,
            uber,
            lcd,
            #[cfg(not(target_arch = "wasm32"))]
            lcd_draining,
            pinned,
            pinned_extra,
            pinned_building,
            element_shader_worker,
            kinds,
            lcd_frame,
            frame_wake,
            stand_in,
            image_sampler,
            atlas_pages,
            images,
            image_batches,
            instances,
            compact_glyphs,
            #[cfg(not(target_arch = "wasm32"))]
            compact_glyph_draining,
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled,
            count,
            span_run_policy,
            layers,
            srgb_blend,
            effects,
            backdrops,
            backdrop_used,
            backdrop_blur,
            breakers,
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads,
            fills,
            device_key,
            is_software_adapter,
            cpu_atlas_fills,
            allow_atlas_t2t_copy,
            max_texture_dim,
            clear_quad,
            damage,
        } = warm;
        Renderer {
            effect_warm,
            first_frame_submitted,
            #[cfg(feature = "media")]
            surfaces: None,
            #[cfg(feature = "media")]
            surface_importer: None,
            fade_stops: [0.0; 2],
            #[cfg(feature = "media")]
            surfaces_building,
            #[cfg(feature = "media")]
            surface_content_gen: 0,
            pipeline,
            format,
            shader,
            layout,
            vertex_entry,
            uber_key,
            #[cfg(not(target_arch = "wasm32"))]
            pipeline_cache,
            extra,
            bind_group,
            bind_layout,
            globals,
            atlas,
            uber,
            lcd,
            #[cfg(not(target_arch = "wasm32"))]
            lcd_draining,
            pinned,
            pinned_extra,
            pinned_building,
            element_shader_worker,
            kinds,
            lcd_frame,
            frame_wake,
            stand_in,
            image_sampler,
            atlas_pages,
            images,
            image_batches,
            instances,
            compact_glyphs,
            #[cfg(not(target_arch = "wasm32"))]
            compact_glyph_draining,
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled,
            count,
            span_run_policy,
            ground: None,
            layers,
            srgb_blend,
            effects,
            backdrops,
            backdrop_used,
            backdrop_blur,
            breakers,
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads,
            fills,
            device_key,
            is_software_adapter,
            cpu_atlas_fills,
            allow_atlas_t2t_copy,
            prefer_backdrop_blit: cfg!(target_vendor = "apple"),
            supports_first_instance: !cfg!(target_arch = "wasm32"),
            host_hooks: None,
            max_texture_dim,
            clear_quad,
            damage,
            pose: None,
            layer_encode_passes: std::sync::atomic::AtomicU64::new(0),
            gpu_timer: None,
            frame_draw_counters: crate::gpu_timer::FrameDrawCounters::new(),
        }
    }

    /// Drops surface-specific textures and scratch buffers before parking this renderer for a
    /// future surface (`warm::park` or a released window whose shared `Gpu` stays alive on a
    /// sibling), keeping compiled pipelines and the glyph atlas.
    #[doc(hidden)]
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub fn clear_for_park(&mut self) {
        self.clear_images();
        self.cancel_lcd_build();
        self.layers.clear_all();
        self.backdrops.clear();
        let dropped_blur = self.backdrop_blur.take();
        drop(dropped_blur);
        self.drop_shader_modules();
        self.release_pipeline_cache();
        self.uploads.prefix_stats = upload::UploadPrefixStats::new();
        self.uploads.stats_epoch = upload::prefix::next_upload_stats_epoch();
        self.uploads.give_back_instances();
        self.uploads.give_back_rect();
        self.uploads.trim();
        self.image_batches.clear();
        self.count = 0;
        self.ground = None;
        self.effects.clear();
        self.disarm_pose();
        self.release_gpu_timer();
        self.frame_draw_counters.reset();
        self.release_damage_retained();
        self.sync_layers_and_staging_gauges();
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        self.report_pools();
    }

    /// Extracts the `Send` core when no native surface renderer has been created; drops `self` on
    /// the calling thread and returns `None` otherwise.
    #[doc(hidden)]
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub fn into_warm(self) -> Option<WarmRenderer> {
        #[cfg(feature = "media")]
        if self.surfaces.is_some() || self.surface_importer.is_some() {
            return None;
        }
        let Renderer {
            effect_warm,
            first_frame_submitted,
            #[cfg(feature = "media")]
            surfaces: _,
            #[cfg(feature = "media")]
            surface_importer: _,
            fade_stops: _,
            #[cfg(feature = "media")]
            surfaces_building,
            #[cfg(feature = "media")]
            surface_content_gen: _,
            pipeline,
            format,
            shader,
            layout,
            vertex_entry,
            uber_key,
            #[cfg(not(target_arch = "wasm32"))]
            pipeline_cache,
            extra,
            bind_group,
            bind_layout,
            globals,
            atlas,
            uber,
            lcd,
            #[cfg(not(target_arch = "wasm32"))]
            lcd_draining,
            pinned,
            pinned_extra,
            pinned_building,
            element_shader_worker,
            kinds,
            lcd_frame,
            frame_wake,
            stand_in,
            image_sampler,
            atlas_pages,
            images,
            image_batches,
            instances,
            compact_glyphs,
            #[cfg(not(target_arch = "wasm32"))]
            compact_glyph_draining,
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled,
            count,
            span_run_policy,
            ground: _,
            layers,
            srgb_blend,
            effects,
            backdrops,
            backdrop_used,
            backdrop_blur,
            breakers,
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads,
            fills,
            device_key,
            is_software_adapter,
            cpu_atlas_fills,
            allow_atlas_t2t_copy,
            prefer_backdrop_blit: _,
            supports_first_instance: _,
            host_hooks: _,
            max_texture_dim,
            clear_quad,
            damage,
            pose: _,
            layer_encode_passes: _,
            gpu_timer: _,
            frame_draw_counters: _,
        } = self;
        Some(WarmRenderer {
            effect_warm,
            first_frame_submitted,
            #[cfg(feature = "media")]
            surfaces_building,
            pipeline,
            format,
            shader,
            layout,
            vertex_entry,
            uber_key,
            #[cfg(not(target_arch = "wasm32"))]
            pipeline_cache,
            extra,
            bind_group,
            bind_layout,
            globals,
            atlas,
            uber,
            lcd,
            #[cfg(not(target_arch = "wasm32"))]
            lcd_draining,
            pinned,
            pinned_extra,
            pinned_building,
            element_shader_worker,
            kinds,
            lcd_frame,
            frame_wake,
            stand_in,
            image_sampler,
            atlas_pages,
            images,
            image_batches,
            instances,
            compact_glyphs,
            #[cfg(not(target_arch = "wasm32"))]
            compact_glyph_draining,
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled,
            count,
            span_run_policy,
            layers,
            srgb_blend,
            effects,
            backdrops,
            backdrop_used,
            backdrop_blur,
            breakers,
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads,
            fills,
            device_key,
            is_software_adapter,
            cpu_atlas_fills,
            allow_atlas_t2t_copy,
            max_texture_dim,
            clear_quad,
            damage,
        })
    }
}
