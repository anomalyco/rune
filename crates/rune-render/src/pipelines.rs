//! Building the renderer and its uber pipelines: the pipeline for each target format and blend,
//! the sampled textures the CPU fills, and the bind group the uber shader reads.

pub mod cache;
pub mod fullscreen;
#[cfg(any(target_os = "android", target_os = "linux", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
pub mod vulkan_cache;

use super::{
    ATLAS_START_ROWS, Blend, Globals, Instance, Renderer, dxbc, metallib,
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
#[track_caller]
fn shader_panic(error: ShaderError) -> ! {
    panic!("{error}")
}

/// Default blend mode for a target format: sRGB-encoded blending for 8-bit non-sRGB targets
/// (`Rgba8Unorm` / `OFFSCREEN_FORMAT` and `Bgra8Unorm`), and linear light for `*Srgb` targets
/// (`OFFSCREEN_FORMAT_LINEAR`, `Bgra8UnormSrgb`) and floating-point HDR targets (`Rgba16Float`).
#[inline]
pub fn default_srgb_blend(format: wgpu::TextureFormat) -> bool {
    matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)
}

impl Renderer {
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn new_warm(device: &wgpu::Device, format: wgpu::TextureFormat) -> WarmRenderer {
        match Self::try_new_warm(device, format) {
            Ok(warm) => warm,
            Err(error) => shader_panic(error),
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn try_new_warm(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<WarmRenderer, ShaderError> {
        Self::try_create_warm(device, format, cfg!(target_os = "macos"))
    }

    pub fn try_create(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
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
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        classic: bool,
    ) -> Result<WarmRenderer, ShaderError> {
        let limits = device.limits();
        let globals_target_offset =
            u64::from(limits.min_uniform_buffer_offset_alignment).max(std::mem::size_of::<Globals>() as u64);
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: globals_target_offset + 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let stand_in = Self::texture(device, "image atlas", wgpu::TextureFormat::Rgba8UnormSrgb, 1, 1);
        let image_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("image linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // Subpixel text waits for the subpixel pipeline (`lcd_ready`), not just the feature.
        if !device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) { rune_text::note_dual_source(false); }
        let vertex_entry = "vs";
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check = UberCheck::default();
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check_seq = rune_core::machine::Seq::default();
        #[cfg(target_arch = "wasm32")]
        let uber_check_wake = shader_check::WakeSlot::default();
        #[cfg(target_arch = "wasm32")]
        let web_scopes = crate::host::push_web_scopes(device);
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
                        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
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
        #[cfg(target_arch = "wasm32")]
        if let Some(scopes) = web_scopes {
            let answer = shader_check::pop_scope_answer(scopes, &uber_check_wake);
            let _ = uber_check.step(&mut uber_check_seq, shader_check::UberCheckEvent::Started(answer));
        }
        let (bgl, layout, shader, pipeline) = built?;
        #[cfg(not(target_arch = "wasm32"))]
        let pipeline_cache = cache::for_device(device).map(|c| std::sync::Arc::downgrade(&c));
        cache::flush_pipeline_cache_async(device);
        #[cfg(not(target_arch = "wasm32"))]
        crate::host::maybe_trim_heap_post_compile();
        let atlas = Self::atlas_texture(device, matches!(uber, variant::Uber::Windfoil { .. }), ATLAS_START_ROWS);
        let bind_group = Self::bind_group(device, &bgl, &globals, uber.outlines(), &atlas, &stand_in, &image_sampler, None);
        let instances = rune_staging::GrowBuffer::new(
            device,
            "instances",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            256,
            0,
        );
        Ok(WarmRenderer {
            effect_warm: Default::default(),
            first_frame_submitted: std::sync::atomic::AtomicBool::new(false),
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
            atlas,
            uber,
            lcd: variant::Lcd::Unbuilt,
            pinned: None,
            pinned_extra: Vec::new(),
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
            #[cfg(any(test, feature = "test-hooks"))]
            compact_glyphs_enabled: true,
            count: 0,
            layers: Default::default(),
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
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> wgpu::RenderPipeline {
        Self::pipeline_with(device, layout, shader, format, vertex_entry, "uber", super::blend_state(blend))
    }

    /// Compiles `uber`'s shader module on demand and feeds it to `make_pipeline`, preferring
    /// precompiled bytecode when `uber` specifies `precompiled: true`.
    pub fn compile_uber_for_key<T>(
        device: &wgpu::Device,
        uber: cache::UberKey,
        mut make_pipeline: impl FnMut(&dxbc::Shaders) -> T,
    ) -> (dxbc::Shaders, T) {
        let wgsl = match uber {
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
                variant::windfoil_wgsl()
            }
            cache::UberKey::Classic { precompiled } => {
                #[cfg(target_os = "macos")]
                if precompiled && let Some(pair) = metallib::try_classic_uber(device, &mut make_pipeline) {
                    return pair;
                }
                #[cfg(not(target_os = "macos"))]
                let _ = precompiled;
                metallib::uber_wgsl()
            }
        };
        let shader = dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("uber"),
            source: wgpu::ShaderSource::Wgsl(wgsl.into()),
        }));
        let built = make_pipeline(&shader);
        (shader, built)
    }

    /// Builds an uber `RenderPipeline` using `*shader` when resident, or otherwise pulls a
    /// live module from `DevicePipelineCache` / compiles one lazily into `*shader`. Returns
    /// `(pipeline, rebuilt)`, leaving `DevicePipelineCache::set_uber_shader` to the caller so
    /// error-scoped builds only publish after validation succeeds.
    pub fn build_uber_pipeline_lazy(
        device: &wgpu::Device,
        uber: cache::UberKey,
        layout: &wgpu::PipelineLayout,
        shader: &mut Option<dxbc::Shaders>,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> (wgpu::RenderPipeline, bool) {
        let make = |s: &dxbc::Shaders| Self::pipeline(device, layout, s, format, vertex_entry, blend);
        if let Some(s) = shader.as_ref() {
            return (make(s), false);
        }
        let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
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
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        vertex_entry: &'static str,
        blend: Blend,
    ) -> wgpu::RenderPipeline {
        let key = cache::UberPipelineKey { uber: self.uber_key, format, vertex_entry, blend };
        let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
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

    pub fn pipeline_with(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: wgpu::BlendState,
    ) -> wgpu::RenderPipeline {
        let pipeline_cache = cache::borrow_pipeline_cache(device);
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: &shader.vertex,
                entry_point: Some(vertex_entry),
                compilation_options: Default::default(),
                buffers: &[Some(metallib::uber_vertex_layout())],
            },
            primitive: metallib::uber_primitive(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader.fragment,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(blend),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: pipeline_cache.as_deref(),
        });
        cache::note_pipeline_compiled(device);
        pipeline
    }

    pub fn image_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
        let usage = if GPU_IMAGE_COPY_ON_GROW {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC
        } else {
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST
        };
        Self::texture_with_usage(device, "image atlas", wgpu::TextureFormat::Rgba8UnormSrgb, width, height, usage)
    }

    /// A sampled texture the CPU fills with `write_rows`.
    pub fn texture(device: &wgpu::Device, label: &str, format: wgpu::TextureFormat, width: u32, height: u32) -> wgpu::Texture {
        Self::texture_with_usage(
            device,
            label,
            format,
            width,
            height,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        )
    }

    fn texture_with_usage(
        device: &wgpu::Device,
        label: &str,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        usage: wgpu::TextureUsages,
    ) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        outlines: Option<&wgpu::Texture>,
        atlas: &wgpu::Texture,
        images: &wgpu::Texture,
        image_sampler: &wgpu::Sampler,
        target: Option<&wgpu::Buffer>,
    ) -> wgpu::BindGroup {
        let atlas_view = atlas.create_view(&Default::default());
        let image_view = images.create_view(&Default::default());
        let outline_view = outlines.map(|t| t.create_view(&Default::default()));
        // `globals` is sized to `globals_target_offset + 16` in `try_create_warm`, so its
        // trailing 16-byte stand-in slot sits at `globals.size() - 16` without calling `device.limits()`.
        debug_assert!(globals.size() >= std::mem::size_of::<Globals>() as u64 + 16);
        let fallback_offset = globals.size() - 16;
        let entries = [
            wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
            wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&image_view) },
            wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: target.unwrap_or(globals),
                offset: if target.is_some() { 0 } else { fallback_offset },
                size: std::num::NonZeroU64::new(16),
            }) },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::Sampler(image_sampler) },
            // The Windfoil shader's outline store (render/variant.rs); Classic has no binding 5.
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
            },
        ];
        let count = if outline_view.is_some() { 6 } else { 5 };
        device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
    }

    /// The pipeline that draws into a `format` target: the layer's additive one inside a
    /// `Blend::PlusLighter` layer, else the frame's or the `add_format` one.
    pub fn draw_pipeline(&self, format: wgpu::TextureFormat, target: Option<usize>) -> &wgpu::RenderPipeline {
        if self.layer_blend(target) == Blend::PlusLighter {
            &self.layers.additive.as_ref().expect("prepared dissolve").0
        } else if let (variant::Lcd::Built(lcd), true, None) = (&self.lcd, self.lcd_frame && format == self.format, target) {
            // Subpixel text blends by channel over the window; inside layers it draws grayscale.
            lcd
        } else if format == self.format {
            &self.pipeline
        } else {
            &self.extra.iter().find(|(f, _)| *f == format).expect("Renderer::add_format first").1
        }
    }

    fn register_dependent_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, seed_backdrop: bool) {
        if self.layers.has_targets() { self.add_layer_format(device, format); }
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
        if let Some(s) = &mut self.surfaces { s.add_format(device, format); }
    }

    fn ensure_extra_pipeline(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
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
    }

    /// Like `add_format`, without eagerly allocating a backdrop texture or marking the format
    /// as an explicit main-pass target: used by `prepare_layers` immediately before
    /// `prepare_backdrops` decides whether any active backdrop effect renders inside a layer.
    pub fn add_layer_target_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.ensure_extra_pipeline(device, format, false);
        self.register_dependent_format(device, format, false);
    }

    /// Builds the pipeline for another target format (e.g. a secondary offscreen target), once.
    /// Registering a non-8-bit (HDR / 10-bit) format promotes [`Self::layer_format`] to
    /// `Rgba16Float` and invalidates any existing SDR layer targets (call `prepare` before drawing).
    pub fn add_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let old_layer_fmt = self.layer_format();
        self.layers.note_explicit_format(format);
        if !super::layers::is_sdr_8bit(format) {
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
    pub fn set_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if let Err(error) = self.try_set_format(device, format) {
            shader_panic(error);
        }
    }

    /// Like [`Self::set_format`], returning an error and leaving the renderer unchanged if the
    /// GPU rejects the pipeline for `format`.
    pub fn try_set_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<(), ShaderError> {
        if self.format == format { return Ok(()); }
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
        let old_layer_fmt = self.layer_format();
        self.layers.note_explicit_format(self.format);
        self.layers.note_explicit_format(format);
        let old_format = self.format;
        let old = std::mem::replace(&mut self.pipeline, next);
        self.extra.push((old_format, old));
        self.promote_compact_glyph_format(device, old_format, format);
        // The pinned pipelines go with the frame pipeline: kept for the old format, made on their thread for a new one.
        if let Some(pinned) = self.pinned.take() { self.pinned_extra.push((self.format, pinned)); }
        self.format = format;
        self.ground = None;
        self.invalidate_damage();
        self.lcd = variant::Lcd::Unbuilt;
        match self.pinned_extra.iter().position(|(f, _)| *f == format) {
            Some(i) => {
                self.pinned_building.cancel_active();
                self.pinned = Some(self.pinned_extra.swap_remove(i).1);
            }
            None => self.start_pinned(device),
        }
        self.srgb_blend = default_srgb_blend(format);
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(self.srgb_blend);
        }
        if self.layer_format() != old_layer_fmt {
            self.invalidate_layer_format(old_layer_fmt);
        }
        self.register_dependent_format(device, format, true);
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
