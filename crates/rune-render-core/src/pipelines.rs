//! Building the renderer and its uber pipelines: the pipeline for each target format and blend,
//! the sampled textures the CPU fills, and the bind group the uber shader reads.

pub mod cache;
#[doc(hidden)]
pub mod descriptors;
#[doc(hidden)]
pub use descriptors::{should_use_warp_pinned_layer_composite, warp_pinned_layer_composite};
pub mod fullscreen;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub mod vulkan_cache;

use super::{
    ATLAS_PAGE0_START_ROWS, Blend, Globals, Instance, Renderer, SPATIAL_TABLE_BYTES, SpatialNode,
    dxbc, metallib,
    shader_check::{self, ShaderError, UberCheck},
    variant,
    warm::WarmRenderer,
};

/// On non-Apple targets (`DX12`, `Vulkan`, `WebGPU`, `GL`), image atlas textures live in
/// GPU-private memory, so enabling `COPY_SRC` lets shelf growth copy existing rows GPU-to-GPU
/// without locking every `Pixels` handle for a full CPU re-upload. On Apple Silicon native Metal,
/// omitting `COPY_SRC` keeps `image_texture` in `MTLStorageMode::Shared` for zero-blit
/// `replaceRegion`.
pub const GPU_IMAGE_COPY_ON_GROW: bool = !cfg!(target_vendor = "apple");

/// Panics with a shader build `error`: the cold, outlined tail of the infallible wrappers
/// ([`Renderer::set_format`]) over their `try_*` forms.
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
fn shader_panic(error: ShaderError) -> ! {
    panic!("{error}")
}

/// Default blend mode for a target format: sRGB-encoded blending for 8-bit non-sRGB targets
/// (`Rgba8Unorm` / `OFFSCREEN_FORMAT` and `Bgra8Unorm`), and linear light for `*Srgb` targets
/// (`OFFSCREEN_FORMAT_LINEAR`, `Bgra8UnormSrgb`) and floating-point HDR targets (`Rgba16Float`).
#[inline]
pub fn default_srgb_blend(format: rune_gpu::TextureFormat) -> bool {
    matches!(format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Rgba8Unorm)
}

/// Whether a newly created renderer starts on the lighter `Classic` uber shader instead of
/// compiling Windfoil (`outline.wgsl`) up front.
#[inline]
pub(crate) fn starts_classic(device: &rune_gpu::Device) -> bool {
    #[cfg(any(target_os = "macos", target_os = "android"))]
    { let _ = device; true }
    #[cfg(target_os = "linux")]
    { let info = device.adapter_info(); vulkan_cache::is_slow_embedded_vulkan_adapter(info.backend, &info.name) }
    #[cfg(not(any(target_os = "macos", target_os = "android", target_os = "linux")))]
    { let _ = device; false }
}

impl Renderer {
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn new_warm(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> WarmRenderer {
        match Self::try_new_warm(device, format) {
            Ok(warm) => warm,
            Err(error) => shader_panic(error),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn try_new_warm(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Result<WarmRenderer, ShaderError> {
        Self::try_create_warm(device, format, starts_classic(device))
    }

    pub fn try_create(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        classic: bool,
    ) -> Result<Renderer, ShaderError> {
        Ok(Self::from_warm(Self::try_create_warm(device, format, classic)?))
    }

    /// True when the renderer was created with the Windfoil uber shader rather than Classic.
    #[cfg(target_arch = "wasm32")]
    #[cfg_attr(not(feature = "webgl"), allow(dead_code))]
    pub fn is_windfoil(&self) -> bool {
        matches!(self.uber, variant::Uber::Windfoil { .. })
    }

    fn try_create_warm(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        classic: bool,
    ) -> Result<WarmRenderer, ShaderError> {
        let limits = device.limits();
        let globals_target_offset =
            u64::from(limits.min_uniform_buffer_offset_alignment).max(std::mem::size_of::<Globals>() as u64);
        let globals = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: None,
            size: globals_target_offset + 16,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        let spatial_raw = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("spatial nodes"),
            size: SPATIAL_TABLE_BYTES as u64,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        if let Ok(mut range) = spatial_raw.slice(..).get_mapped_range_mut() {
            let row = bytemuck::bytes_of(&SpatialNode::IDENTITY);
            for chunk in range.chunks_exact_mut(row.len()) {
                chunk.copy_from_slice(row);
            }
        }
        spatial_raw.unmap();
        let spatial_buf = rune_staging::OwnedBuffer::from(spatial_raw);
        let stand_in = rune_staging::OwnedTexture::from(Self::texture(device, "image atlas", rune_gpu::TextureFormat::Rgba8UnormSrgb, 1, 1));
        let image_sampler = device.create_sampler(&rune_gpu::SamplerDescriptor {
            label: Some("image linear"),
            address_mode_u: rune_gpu::AddressMode::ClampToEdge,
            address_mode_v: rune_gpu::AddressMode::ClampToEdge,
            address_mode_w: rune_gpu::AddressMode::ClampToEdge,
            mag_filter: rune_gpu::FilterMode::Linear,
            min_filter: rune_gpu::FilterMode::Linear,
            ..Default::default()
        });
        // Subpixel text waits for the subpixel pipeline (`lcd_ready`), not just the feature.
        if !device.features().contains(rune_gpu::Features::DUAL_SOURCE_BLENDING) { rune_paint::atlas::note_dual_source(false); }
        let vertex_entry = "vs";
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check = UberCheck::default();
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check_seq = rune_core::machine::Seq::default();
        #[cfg(target_arch = "wasm32")]
        let uber_check_wake = shader_check::WakeSlot::default();
        #[cfg(target_arch = "wasm32")]
        let web_scopes = crate::host::push_web_scopes(device);
        #[cfg(not(any(feature = "uber-shaders", test)))]
        let (uber, uber_key, built) = {
            let _ = classic;
            let uber_key = cache::UberKey::Classic { precompiled: false };
            // FlatCore has no wide uber shader; reject init cleanly if the adapter cannot run the
            // 2-group `glyph_compact_unfaded` pipeline rather than silently dropping text/shadows.
            let built = if !crate::draw::compact_glyph::supports_compact_glyphs(device) {
                Err(ShaderError {
                    kind: shader_check::ShaderErrorKind::Rejected,
                    message: "flat-core renderer requires compact glyph pipeline support (enable `uber-shaders`)".into(),
                })
            } else {
                let device_cache = cache::for_device(device);
                let pipe_key = cache::UberPipelineKey {
                    uber: uber_key,
                    format,
                    vertex_entry,
                    blend: Blend::SourceOver,
                };
                let cached_uber = device_cache.as_ref().and_then(|c| c.get_uber(uber_key));
                let cached_pipe = device_cache.as_ref().and_then(|c| c.get_uber_pipeline(pipe_key));
                let built = match (cached_uber, cached_pipe) {
                    (Some(u), Some(pipeline)) => Ok((u.bind_layout, u.layout, u.shader, pipeline)),
                    (Some(u), None) => {
                        let mut shader = u.shader;
                        shader_check::checked_sync(device, || {
                            Self::build_uber_pipeline_lazy(device, uber_key, &u.layout, &mut shader, format, vertex_entry, Blend::SourceOver)
                        })
                        .map(|(pipeline, rebuilt)| {
                            if let Some(c) = &device_cache {
                                if rebuilt && let Some(s) = &shader {
                                    c.set_uber_shader(uber_key, s.clone());
                                }
                                c.put_uber_pipeline(pipe_key, pipeline.clone());
                            }
                            (u.bind_layout, u.layout, shader, pipeline)
                        })
                    }
                    (None, _) => {
                        let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                            label: None,
                            entries: &metallib::uber_bind_entries(),
                        });
                        let layouts = [Some(&bgl)];
                        let layout = device.create_pipeline_layout(&metallib::uber_pipeline_layout(&layouts));
                        variant::compile_flat(device, super::uber_wgsl::rect_fast(), |shader| {
                            Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver)
                        })
                        .map(|(shader, pipeline)| {
                            if let Some(c) = &device_cache {
                                c.put_uber(uber_key, cache::CachedUber {
                                    bind_layout: bgl.clone(),
                                    layout: layout.clone(),
                                    shader: Some(shader.clone()),
                                    source: variant::Source::Compiled,
                                });
                                c.put_uber_pipeline(pipe_key, pipeline.clone());
                            }
                            (bgl, layout, Some(shader), pipeline)
                        })
                    }
                };
                built.and_then(|(bgl, layout, shader, pipeline)| {
                    if crate::draw::compact_glyph::CompactGlyphGpu::ensure_flat_core_pipeline(device, uber_key, &bgl, format) {
                        Ok((bgl, layout, shader, pipeline))
                    } else {
                        Err(ShaderError {
                            kind: shader_check::ShaderErrorKind::Rejected,
                            message: format!("flat-core renderer failed to build compact glyph pipeline for {format:?} (enable `uber-shaders`)"),
                        })
                    }
                })
            };
            (variant::Uber::FlatCore, uber_key, built)
        };
        #[cfg(any(feature = "uber-shaders", test))]
        let (uber, uber_key, built) = {
            // The shader machine starts Classic; everywhere but macOS (whose default text keeps the
            // Classic shader it always drew), it asks for Windfoil at once.
            let (uber, windfoil) = if classic {
                (variant::Uber::Classic, None)
            } else {
                Self::start_windfoil(device, &variant::BuildContext { format, vertex_entry, globals: &globals, stand_in: &stand_in, image_sampler: &image_sampler })
            };
            let (uber_key, built) = match windfoil {
                Some(built) => (
                    cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() },
                    Ok((built.bind_layout, built.layout, built.shader, built.pipeline)),
                ),
                None => {
                    let uber_key = cache::UberKey::Classic { precompiled: cache::classic_precompiled() };
                    #[cfg(any(test, feature = "test-hooks"))]
                    let refuse_classic = shader_check::refuse_classic();
                    #[cfg(not(any(test, feature = "test-hooks")))]
                    let refuse_classic = false;
                    let device_cache = (!refuse_classic).then(|| cache::for_device(device)).flatten();
                    let pipe_key = cache::UberPipelineKey {
                        uber: uber_key,
                        format,
                        vertex_entry,
                        blend: Blend::SourceOver,
                    };
                    let cached_uber = device_cache.as_ref().and_then(|c| c.get_uber(uber_key));
                    let cached_pipe = device_cache.as_ref().and_then(|c| c.get_uber_pipeline(pipe_key));
                    let built = match (cached_uber, cached_pipe) {
                        (Some(u), Some(pipeline)) => {
                            Ok((u.bind_layout, u.layout, u.shader, pipeline))
                        }
                        (Some(u), None) => {
                            let mut shader = u.shader;
                            let pipeline = shader_check::checked_sync(device, || {
                                Self::build_uber_pipeline_lazy(device, uber_key, &u.layout, &mut shader, format, vertex_entry, Blend::SourceOver)
                            });
                            pipeline.map(|(pipeline, rebuilt)| {
                                if let Some(c) = &device_cache {
                                    if rebuilt && let Some(s) = &shader {
                                        c.set_uber_shader(uber_key, s.clone());
                                    }
                                    c.put_uber_pipeline(pipe_key, pipeline.clone());
                                }
                                (u.bind_layout, u.layout, shader, pipeline)
                            })
                        }
                        (None, _) => {
                            let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                                label: None,
                                entries: &metallib::uber_bind_entries(),
                            });
                            let layouts = [Some(&bgl)];
                            let layout = device.create_pipeline_layout(&metallib::uber_pipeline_layout(&layouts));
                            let make_pipeline = |shader: &dxbc::Shaders| Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver);
                            let res = metallib::uber_shader_and_pipeline(device, make_pipeline);
                            res.map(|(shader, pipeline)| {
                                if let Some(c) = &device_cache {
                                    c.put_uber(uber_key, cache::CachedUber {
                                        bind_layout: bgl.clone(),
                                        layout: layout.clone(),
                                        shader: Some(shader.clone()),
                                        source: variant::Source::Compiled,
                                    });
                                    c.put_uber_pipeline(pipe_key, pipeline.clone());
                                }
                                (bgl, layout, Some(shader), pipeline)
                            })
                        }
                    };
                    (uber_key, built)
                }
            };
            (uber, uber_key, built)
        };
        #[cfg(target_arch = "wasm32")]
        if let Some(scopes) = web_scopes {
            let answer = shader_check::pop_scope_answer(scopes, &uber_check_wake);
            let _ = uber_check.step(&mut uber_check_seq, shader_check::UberCheckEvent::Started(answer));
        }
        let (bgl, layout, shader, pipeline) = built?;
        #[cfg(not(target_arch = "wasm32"))]
        let pipeline_cache = cache::for_device(device).map(|c| std::sync::Arc::downgrade(&c));
        cache::flush_pipeline_cache_async(device);
        // Linux/glibc trims arena fragmentation once after startup Vulkan shader compilation;
        // macOS and precompiled Windfoil (no runtime WGSL compile) skip this pre-Frame-1 hook so
        // startup never triggers a no-op call or relief pass before Frame 1 / Frame 2 complete.
        #[cfg(not(target_arch = "wasm32"))]
        if !cfg!(target_os = "macos")
            && !matches!(uber, variant::Uber::Windfoil { source: variant::Source::Precompiled, .. })
        {
            crate::host::maybe_trim_heap_post_compile();
        }
        let adapter_info = device.adapter_info();
        let is_software_adapter = crate::upload::is_software_device_type(adapter_info.device_type);
        let cpu_atlas_fills = is_software_adapter
            || rune_gpu::present_policy::dx12_uses_cpu_glyph_atlas_fills(&adapter_info);
        let allow_atlas_t2t_copy =
            !rune_gpu::present_policy::dx12_disables_sub4byte_t2t_copy(&adapter_info);
        let atlas_filled = !cpu_atlas_fills
            && variant::windfoil_warm::atlas_needs_render_attachment(matches!(uber, variant::Uber::Windfoil { .. }));
        let atlas = rune_staging::OwnedTexture::from(Self::atlas_texture_for(
            device,
            atlas_filled,
            allow_atlas_t2t_copy,
            ATLAS_PAGE0_START_ROWS,
        ));
        let bind_group = Self::bind_group(device, &bgl, &globals, &spatial_buf, uber.outlines(), &atlas, &stand_in, &image_sampler, None);
        let instances = rune_staging::GrowBuffer::new(
            device,
            "instances",
            rune_gpu::BufferUsages::VERTEX | rune_gpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            256,
            0,
        );
        let spare_policy = super::layers_core::policy::SparePolicy::for_adapter_info(&adapter_info);
        #[cfg(any(test, feature = "test-hooks"))]
        let (effect_warm, mut layers) = {
            let mut ew = super::layers_core::EffectWarmSlot::default();
            let mut l = super::layers_core::LayersCore::with_spare_policy(spare_policy);
            crate::ensure_fx_bootstrap();
            if let Some(hooks) = super::layers_core::fx_make_hooks() {
                (hooks.init_test_fx_slots)(&mut ew, &mut l);
            }
            (ew, l)
        };
        #[cfg(not(any(test, feature = "test-hooks")))]
        let (effect_warm, mut layers) = (
            super::layers_core::EffectWarmSlot::default(),
            super::layers_core::LayersCore::with_spare_policy(spare_policy),
        );
        layers.mobile_tbdr = crate::renderer_kind::is_mobile_tbdr_adapter(&adapter_info);
        Ok(WarmRenderer {
            effect_warm,
            first_frame_submitted: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            #[cfg(feature = "media")]
            surfaces_building: None,
            pipeline,
            format,
            shader,
            layout,
            vertex_entry,
            uber_key,
            #[cfg(not(target_arch = "wasm32"))]
            pipeline_cache,
            extra: Vec::new(),
            bind_group,
            bind_layout: bgl,
            globals,
            spatial_buf,
            atlas,
            uber,
            lcd: variant::Lcd::Unbuilt,
            #[cfg(not(target_arch = "wasm32"))]
            lcd_draining: Default::default(),
            pinned: None,
            pinned_extra: Vec::new(),
            #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
            pinned_building: variant::PinnedState::for_warp(
                rune_gpu::present_policy::is_dx12_warp(&adapter_info),
            ),
            #[cfg(not(all(target_os = "windows", any(feature = "uber-shaders", test))))]
            pinned_building: variant::PinnedState::default(),
            element_shader_worker: Default::default(),
            kinds: Vec::new(),
            lcd_frame: false,
            frame_wake: None,
            stand_in,
            image_sampler,
            atlas_pages: Vec::new(),
            images: Vec::new(),
            image_batches: Vec::new(),
            instances,
            compact_glyphs: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            compact_glyph_draining: Default::default(),
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled: true,
            count: 0,
            span_run_policy: crate::draw::SpanRunPolicy::for_backend(adapter_info.backend),
            layers,
            srgb_blend: default_srgb_blend(format),
            effects: Vec::new(),
            backdrops: Vec::new(),
            backdrop_used: false,
            backdrop_blur: None,
            breakers: Default::default(),
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads: Default::default(),
            fills: Default::default(),
            device_key: crate::DeviceKey::next(),
            is_software_adapter,
            cpu_atlas_fills,
            allow_atlas_t2t_copy,
            max_texture_dim: {
                let max = limits.max_texture_dimension_2d;
                rune_image::pixels::limit_side(max);
                max
            },
            clear_quad: std::sync::OnceLock::new(),
            damage: Default::default(),
        })
    }

    pub fn pipeline(
        device: &rune_gpu::Device,
        layout: &rune_gpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> rune_gpu::RenderPipeline {
        Self::pipeline_with(device, layout, shader, format, vertex_entry, "uber", super::blend_state(blend))
    }

    /// Compiles `uber`'s shader module on demand and feeds it to `make_pipeline`, preferring
    /// precompiled bytecode when `uber` specifies `precompiled: true`.
    pub fn compile_uber_for_key<T>(
        device: &rune_gpu::Device,
        uber: cache::UberKey,
        mut make_pipeline: impl FnMut(&dxbc::Shaders) -> T,
    ) -> (dxbc::Shaders, T) {
        #[cfg(not(any(feature = "uber-shaders", test)))]
        {
            let _ = uber;
            let shader = dxbc::Shaders::from_flat_wgsl(device, Some("rect fast"), super::uber_wgsl::rect_fast());
            let built = make_pipeline(&shader);
            (shader, built)
        }
        #[cfg(any(feature = "uber-shaders", test))]
        {
            let shader = match uber {
                cache::UberKey::Windfoil { precompiled } => {
                    #[cfg(target_os = "windows")]
                    if precompiled && let Some(pair) = dxbc::uber(device, &mut make_pipeline) {
                        return pair;
                    }
                    #[cfg(target_os = "macos")]
                    if precompiled && let Some((m, p)) = super::windfoil_metallib::load(device, &mut make_pipeline) {
                        return (dxbc::Shaders::one(m), p);
                    }
                    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
                    let _ = precompiled;
                    dxbc::Shaders::from_windfoil_wgsl(device, variant::windfoil_wgsl())
                }
                cache::UberKey::Classic { precompiled } => {
                    #[cfg(target_os = "macos")]
                    if precompiled && let Some(pair) = metallib::try_classic_uber(device, &mut make_pipeline) {
                        return pair;
                    }
                    #[cfg(not(target_os = "macos"))]
                    let _ = precompiled;
                    dxbc::Shaders::from_wgsl(device, Some("uber"), metallib::uber_wgsl())
                }
            };
            let built = make_pipeline(&shader);
            (shader, built)
        }
    }

    /// Builds an uber `RenderPipeline` using `*shader` when resident, or otherwise pulls a
    /// live module from `DevicePipelineCache` / compiles one lazily into `*shader`. Returns
    /// `(pipeline, rebuilt)`, leaving `DevicePipelineCache::set_uber_shader` to the caller so
    /// error-scoped builds only publish after validation succeeds.
    pub fn build_uber_pipeline_lazy(
        device: &rune_gpu::Device,
        uber: cache::UberKey,
        layout: &rune_gpu::PipelineLayout,
        shader: &mut Option<dxbc::Shaders>,
        format: rune_gpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> (rune_gpu::RenderPipeline, bool) {
        let make = |s: &dxbc::Shaders| Self::pipeline(device, layout, s, format, vertex_entry, blend);
        if let Some(s) = shader.as_ref() {
            return (make(s), false);
        }
        let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
            .then(|| cache::for_device(device))
            .flatten();
        if let Some(s) = device_cache.as_ref().and_then(|c| c.get_uber(uber)).and_then(|u| u.shader) {
            let p = make(&s);
            *shader = Some(s);
            return (p, false);
        }
        let (rebuilt, pipeline) = Self::compile_uber_for_key(device, uber, make);
        *shader = Some(rebuilt);
        (pipeline, true)
    }

    pub fn cached_uber_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        vertex_entry: &'static str,
        blend: Blend,
    ) -> rune_gpu::RenderPipeline {
        let key = cache::UberPipelineKey { uber: self.uber_key, format, vertex_entry, blend };
        let device_cache = (format != rune_gpu::TextureFormat::Rgba8Snorm)
            .then(|| cache::for_device(device))
            .flatten();
        if let Some(pipeline) = device_cache.as_ref().and_then(|c| c.get_uber_pipeline(key)) {
            return pipeline;
        }
        let (pipeline, rebuilt) = Self::build_uber_pipeline_lazy(
            device, self.uber_key, &self.layout, &mut self.shader, format, vertex_entry, blend,
        );
        if let Some(c) = &device_cache {
            if rebuilt && let Some(s) = &self.shader {
                c.set_uber_shader(self.uber_key, s.clone());
            }
            c.put_uber_pipeline(key, pipeline.clone());
        }
        pipeline
    }

    /// The pipeline that draws into a `format` target: the layer's additive one inside a
    /// `Blend::PlusLighter` layer, else the frame's or the `add_format` one.
    pub fn draw_pipeline(&self, format: rune_gpu::TextureFormat, target: Option<usize>) -> &rune_gpu::RenderPipeline {
        if self.layer_blend(target) == Blend::PlusLighter {
            &self.layers.additive.as_ref().expect("prepared dissolve").0
        } else if let (Some(lcd), true, None) = (self.lcd.uber(), self.lcd_frame && format == self.format, target) {
            // Subpixel text blends by channel over the window; inside layers it draws grayscale.
            lcd
        } else if format == self.format {
            &self.pipeline
        } else {
            &self.extra.iter().find(|(f, _)| *f == format).expect("Renderer::add_format first").1
        }
    }

    fn register_dependent_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, seed_backdrop: bool) {
        if self.layers.has_targets() { self.add_layer_format(device, format); }
        (super::layers_core::fx_hooks::renderer_hooks().ensure_cutout_format)(self, device, format);
        let [vw, vh] = self.target_frame(None).1;
        // A format that joins while backdrops are active gets its copy before the next draw, at
        // the place and size of an active copy from the last frame (never an idle-counting one).
        let active = super::pass::BackdropRetention::Active;
        let already_active = self.backdrops.iter().any(|b| b.format == format && b.retention == active);
        if seed_backdrop
            && self.backdrop_used
            && !already_active
            && let Some((origin, size)) = self
                .backdrops
                .iter()
                .find(|b| b.format == self.format && b.retention == active)
                .or_else(|| self.backdrops.iter().find(|b| b.retention == active))
                .map(|b| (b.origin, [b.texture.width(), b.texture.height()]))
            && vw > 0
            && vh > 0
        {
            self.ensure_backdrop(device, format, origin, size);
            if let Some(blur) = &mut self.backdrop_blur {
                blur.ensure_composite(device, format);
            }
        }
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces {
            #[cfg(any(test, feature = "test-hooks"))]
            if s.add_format(device, format) {
                self.uploads.surface_format_compiles += 1;
            }
            #[cfg(not(any(test, feature = "test-hooks")))]
            s.ensure_format(device, format);
        }
    }

    fn ensure_extra_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        for_main_pass: bool,
    ) {
        if format != self.format && !self.extra.iter().any(|(f, _)| *f == format) {
            let p = self.cached_uber_pipeline(device, format, self.vertex_entry, Blend::SourceOver);
            self.extra.push((format, p));
            if for_main_pass {
                self.ensure_compact_glyph_extra_format(device, format);
            }
            cache::flush_pipeline_cache_async(device);
        } else if for_main_pass && format != self.format {
            self.ensure_compact_glyph_extra_format(device, format);
        }
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        if format != self.format && self.warp_needs_reflatten_on_format_change() {
            self.reflatten_warp_spatial_now(Some(device));
        }
    }

    /// Like `add_format`, without eagerly allocating a backdrop texture or marking the format
    /// as an explicit main-pass target: used by `prepare_layers` immediately before
    /// `prepare_backdrops` decides whether any active backdrop effect renders inside a layer.
    pub fn add_layer_target_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        self.ensure_extra_pipeline(device, format, false);
        self.register_dependent_format(device, format, false);
    }

    /// Builds the pipeline for another target format (e.g. a secondary offscreen target), once.
    /// Registering a non-8-bit (HDR / 10-bit) format promotes [`Self::layer_format`] to
    /// `Rgba16Float` and invalidates any existing SDR layer targets (call `prepare` before drawing).
    pub fn add_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        let old_layer_fmt = self.layer_format();
        self.layers.note_explicit_format(format);
        if !super::layers_core::policy::is_sdr_8bit(format) {
            self.layers.secondary_hdr = true;
        }
        if self.layer_format() != old_layer_fmt {
            self.invalidate_layer_format(old_layer_fmt);
        }
        self.ensure_extra_pipeline(device, format, true);
        self.register_dependent_format(device, format, true);
    }

    /// Switches the frame pass's target format (setting `srgb_blend` from `format`: `true` for
    /// `Rgba8Unorm` / `Bgra8Unorm`, `false` for `*Srgb` and floating-point targets), keeping the
    /// glyph and image atlases and `extra` pipelines. Offscreen layer targets stay warm when
    /// [`Self::layer_format`] is unchanged; otherwise they are dropped and a new `prepare` is
    /// required before the next draw.
    pub fn set_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if let Err(error) = self.try_set_format(device, format) {
            shader_panic(error);
        }
    }

    /// Like [`Self::set_format`], returning an error and leaving the renderer unchanged if the
    /// GPU rejects the pipeline for `format`.
    pub fn try_set_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Result<(), ShaderError> {
        if self.format == format { return Ok(()); }
        let from_extra = self.extra.iter().any(|(f, _)| *f == format);
        let next = match self.extra.iter().position(|(f, _)| *f == format) {
            Some(i) => self.extra.swap_remove(i).1,
            None => {
                let pipe_key = cache::UberPipelineKey {
                    uber: self.uber_key,
                    format,
                    vertex_entry: self.vertex_entry,
                    blend: Blend::SourceOver,
                };
                let device_cache = cache::for_device(device);
                if let Some(cached) = device_cache.as_ref().and_then(|c| c.get_uber_pipeline(pipe_key)) {
                    cached
                } else {
                    let mut shader = self.shader.clone();
                    #[cfg(target_arch = "wasm32")]
                    let web_scopes = crate::host::push_web_scopes(device);
                    let built = shader_check::checked_sync(device, || {
                        Self::build_uber_pipeline_lazy(device, self.uber_key, &self.layout, &mut shader, format, self.vertex_entry, Blend::SourceOver)
                    });
                    #[cfg(target_arch = "wasm32")]
                    if let Some(scopes) = web_scopes {
                        let answer = shader_check::pop_scope_answer(scopes, &self.uber_check_wake);
                        let _ = self.uber_check.step(&mut self.uber_check_seq, shader_check::UberCheckEvent::Started(answer));
                    }
                    let (pipeline, rebuilt) = built?;
                    if let Some(s) = shader {
                        if rebuilt && let Some(c) = &device_cache {
                            c.set_uber_shader(self.uber_key, s.clone());
                        }
                        if self.shader.is_none() {
                            self.shader = Some(s);
                        }
                    }
                    if let Some(c) = &device_cache {
                        c.put_uber_pipeline(pipe_key, pipeline.clone());
                    }
                    cache::flush_pipeline_cache_async(device);
                    pipeline
                }
            }
        };
        let old_format = self.format;
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if !crate::draw::compact_glyph::CompactGlyphGpu::ensure_flat_core_pipeline(
            device,
            self.uber_key,
            &self.bind_layout,
            format,
        ) {
            if from_extra {
                self.extra.push((format, next));
            }
            return Err(ShaderError {
                kind: shader_check::ShaderErrorKind::Rejected,
                message: format!("flat-core renderer failed to build compact glyph pipeline for {format:?} (enable `uber-shaders`)"),
            });
        }
        if !self.promote_compact_glyph_format(device, old_format, format) {
            if from_extra {
                self.extra.push((format, next));
            }
            return Err(ShaderError {
                kind: crate::shader_check::ShaderErrorKind::Rejected,
                message: format!("compact glyph format promotion failed for {format:?} with skipped wide uploads"),
            });
        }
        let old_layer_fmt = self.layer_format();
        self.layers.note_explicit_format(self.format);
        self.layers.note_explicit_format(format);
        let old = std::mem::replace(&mut self.pipeline, next);
        self.extra.push((old_format, old));
        // The pinned pipelines go with the frame pipeline: kept for the old format, made on their thread for a new one.
        if let Some(pinned) = self.pinned.take() { self.pinned_extra.push((self.format, pinned)); }
        self.format = format;
        self.ground = None;
        self.invalidate_damage();
        self.reset_lcd();
        match self.pinned_extra.iter().position(|(f, _)| *f == format) {
            Some(i) => {
                self.pinned_building.cancel_active();
                let restored = self.pinned_extra.swap_remove(i).1;
                #[cfg(any(target_os = "android", target_os = "linux"))]
                self.pinned_building.demand.reset_format(variant::demand::present_mask(&restored));
                self.pinned = Some(restored);
            }
            None if self.first_frame_submitted() => self.start_pinned(device),
            None => {
                self.pinned = None;
                self.pinned_building.cancel_active();
                #[cfg(any(target_os = "android", target_os = "linux"))]
                self.pinned_building.demand.reset_format(0);
            }
        }
        self.srgb_blend = default_srgb_blend(format);
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(self.srgb_blend);
            s.set_target_format(format);
        }
        if self.layer_format() != old_layer_fmt {
            self.invalidate_layer_format(old_layer_fmt);
        }
        self.register_dependent_format(device, format, true);
        #[cfg(all(target_os = "windows", any(feature = "uber-shaders", test)))]
        if self.warp_needs_reflatten_on_format_change() {
            self.reflatten_warp_spatial_now(Some(device));
        }
        Ok(())
    }

    /// Wakes the web host once any async browser WebGPU error-scope check (primary shader or
    /// lazy feature breaker) resolves. Fires immediately if an answer already arrived.
    #[cfg(target_arch = "wasm32")]
    pub fn set_uber_check_wake(&self, wake: rune_core::Waker) {
        let already_answered = self.uber_check.has_answer() || self.breakers.has_answer();
        *self.uber_check_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake.clone());
        if already_answered {
            wake();
        }
    }

    /// Advances the async primary-shader check and returns the rejection reason if the browser
    /// rejected the uber shader or pipeline.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub fn poll_uber_check(&mut self) -> Option<String> {
        if let Some(event) = self.uber_check.answered()
            && let Some(shader_check::UberCheckEffect::Fail(reason)) =
                self.uber_check.step(&mut self.uber_check_seq, event).into_iter().next()
        {
            return Some(reason);
        }
        self.uber_check.failed_reason().map(str::to_owned)
    }
}

static PIPELINE_CACHE_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

#[inline]
pub fn pipeline_cache_enabled() -> bool {
    PIPELINE_CACHE_ENABLED.load(std::sync::atomic::Ordering::Acquire)
}

#[inline]
pub fn choose_pipeline_cache(enabled: bool) -> bool {
    PIPELINE_CACHE_ENABLED.swap(enabled, std::sync::atomic::Ordering::AcqRel) != enabled
}
