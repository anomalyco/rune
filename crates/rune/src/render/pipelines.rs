//! Building the renderer and its uber pipelines: the pipeline for each target format and blend,
//! the sampled textures the CPU fills, and the bind group the uber shader reads.

pub(super) mod cache;
pub(super) mod fullscreen;
#[cfg(any(target_os = "android", target_os = "linux", all(test, not(target_arch = "wasm32"))))]
pub(super) mod vulkan_cache;

use super::{
    ATLAS_START_ROWS, Blend, Globals, Instance, Renderer, dxbc, metallib,
    shader_check::{self, ShaderError, UberCheck},
    variant,
    warmup::WarmRenderer,
};

/// Default blend mode for a target format: sRGB-encoded blending for 8-bit non-sRGB targets
/// (`Rgba8Unorm` / `OFFSCREEN_FORMAT` and `Bgra8Unorm`), and linear light for `*Srgb` targets
/// (`OFFSCREEN_FORMAT_LINEAR`, `Bgra8UnormSrgb`) and floating-point HDR targets (`Rgba16Float`).
#[inline]
pub(super) fn default_srgb_blend(format: wgpu::TextureFormat) -> bool {
    matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm)
}

impl Renderer {
    #[cfg(all(test, not(target_arch = "wasm32")))]
    pub(super) fn new_warm(device: &wgpu::Device, format: wgpu::TextureFormat) -> WarmRenderer {
        Self::try_new_warm(device, format).unwrap_or_else(|error| panic!("{error}"))
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn try_new_warm(device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<WarmRenderer, ShaderError> {
        Self::try_create_warm(device, format, None, cfg!(target_os = "macos"))
    }

    pub(super) fn try_create(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        properties: Option<(&[crate::gpu::springs::Node], &[u32])>,
        classic: bool,
    ) -> Result<Renderer, ShaderError> {
        Ok(Self::from_warm(Self::try_create_warm(device, format, properties, classic)?))
    }

    /// True when the renderer was created with the Windfoil uber shader rather than Classic.
    #[cfg(target_arch = "wasm32")]
    #[cfg_attr(not(feature = "webgl"), allow(dead_code))]
    pub(crate) fn is_windfoil(&self) -> bool {
        matches!(self.uber, variant::Uber::Windfoil { .. })
    }

    fn try_create_warm(
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        properties: Option<(&[crate::gpu::springs::Node], &[u32])>,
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
        let stand_in = Self::image_texture(device, 1, 1);
        // Subpixel text waits for the subpixel pipeline (`lcd_ready`), not just the feature.
        if !device.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING) { crate::text::note_dual_source(false); }
        let vertex_entry = if properties.is_some() { "vs_springs" } else { "vs" };
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check = UberCheck::default();
        #[cfg_attr(not(target_arch = "wasm32"), allow(unused_mut))]
        let mut uber_check_seq = crate::machine::Seq::default();
        #[cfg(target_arch = "wasm32")]
        let uber_check_wake = shader_check::WakeSlot::default();
        #[cfg(target_arch = "wasm32")]
        let web_scopes = crate::platform::web::health::Scopes::push(device);
        // The shader machine starts Classic; everywhere but macOS (whose default text keeps the
        // Classic shader it always drew) and GPU springs, it asks for Windfoil at once.
        let (uber, windfoil) = if classic {
            (variant::Uber::Classic, None)
        } else {
            Self::start_windfoil(device, &variant::BuildContext { format, vertex_entry, globals: &globals, stand_in: &stand_in })
        };
        let (uber_key, built) = match windfoil {
            Some(built) => (
                cache::UberKey::Windfoil { precompiled: cache::windfoil_precompiled() },
                Ok((built.bind_layout, built.layout, None, built.shader, built.pipeline)),
            ),
            None => {
                let uber_key = if properties.is_some() {
                    cache::UberKey::ClassicSprings
                } else {
                    cache::UberKey::Classic { precompiled: cache::classic_precompiled() }
                };
                #[cfg(test)]
                let refuse_classic = shader_check::refuse_classic();
                #[cfg(not(test))]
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
                        Ok((u.bind_layout, u.layout, u.spring_layout, u.shader, pipeline))
                    }
                    (Some(u), None) => {
                        let pipeline = shader_check::checked_sync(device, || {
                            Self::pipeline(device, &u.layout, &u.shader, format, vertex_entry, Blend::SourceOver)
                        });
                        pipeline.map(|pipeline| {
                            if let Some(c) = &device_cache {
                                c.put_uber_pipeline(pipe_key, pipeline.clone());
                            }
                            (u.bind_layout, u.layout, u.spring_layout, u.shader, pipeline)
                        })
                    }
                    (None, _) => {
                        let spring_layout = properties.map(|_| crate::gpu::springs::Bindings::layout(device));
                        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                            label: None,
                            entries: &metallib::uber_bind_entries(),
                        });
                        let layouts = [Some(&bgl), spring_layout.as_ref()];
                        let layout = device.create_pipeline_layout(&metallib::uber_pipeline_layout(
                            &layouts, properties.is_some(),
                        ));
                        let make_pipeline = |shader: &dxbc::Shaders| Self::pipeline(device, &layout, shader, format, vertex_entry, Blend::SourceOver);
                        let res = if properties.is_some() {
                            let source = format!("{}\n{}", super::uber_wgsl::classic(), crate::gpu::springs::SHADER);
                            shader_check::checked_sync(device, || {
                                let shader = dxbc::Shaders::one(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                                    label: Some("uber"),
                                    source: wgpu::ShaderSource::Wgsl(source.into()),
                                }));
                                let pipeline = make_pipeline(&shader);
                                (shader, pipeline)
                            })
                        } else {
                            metallib::uber_shader_and_pipeline(device, make_pipeline)
                        };
                        res.map(|(shader, pipeline)| {
                            if let Some(c) = &device_cache {
                                c.put_uber(uber_key, cache::CachedUber {
                                    bind_layout: bgl.clone(),
                                    layout: layout.clone(),
                                    spring_layout: spring_layout.clone(),
                                    shader: shader.clone(),
                                    source: variant::Source::Compiled,
                                });
                                c.put_uber_pipeline(pipe_key, pipeline.clone());
                            }
                            (bgl, layout, spring_layout, shader, pipeline)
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
        let (bgl, layout, spring_layout, shader, pipeline) = built?;
        cache::flush_pipeline_cache_async(device);
        #[cfg(not(target_arch = "wasm32"))]
        crate::window::rest::maybe_trim_heap_post_compile();
        let atlas = Self::atlas_texture(device, matches!(uber, variant::Uber::Windfoil { .. }), ATLAS_START_ROWS);
        let bind_group = Self::bind_group(device, &bgl, &globals, uber.outlines(), &atlas, &stand_in, None);
        let instances = rune_staging::GrowBuffer::new(
            device,
            "instances",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            std::mem::size_of::<Instance>(),
            256,
            0,
        );
        let spring_instances = properties.map_or(0, |(_, ids)| ids.len());
        let springs = properties.map(|(nodes, ids)| crate::gpu::springs::Bindings::new(device, spring_layout.as_ref().unwrap(), nodes, ids));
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
            extra: Vec::new(),
            bind_group,
            bind_layout: bgl,
            globals,
            atlas,
            uber,
            lcd: variant::Lcd::Unbuilt,
            pinned: None,
            pinned_extra: Vec::new(),
            pinned_building: None,
            kinds: Vec::new(),
            lcd_frame: false,
            frame_wake: None,
            stand_in,
            atlas_pages: Vec::new(),
            images: Vec::new(),
            image_batches: Vec::new(),
            instances,
            count: 0,
            springs,
            spring_instances,
            layers: Default::default(),
            srgb_blend: default_srgb_blend(format),
            effects: Vec::new(),
            backdrops: Vec::new(),
            backdrop_used: false,
            backdrop_filter_backend: backdrop_blur::BackdropFilterBackend::Auto,
            backdrop_blur: None,
            breakers: Default::default(),
            uber_check,
            uber_check_seq,
            #[cfg(target_arch = "wasm32")]
            uber_check_wake,
            uploads: Default::default(),
            fills: Default::default(),
            device_key: crate::compose::DeviceKey::next(),
            max_texture_dim: {
                let max = limits.max_texture_dimension_2d;
                crate::pixels::limit_side(max);
                max
            },
            clear_quad: std::sync::OnceLock::new(),
            damage: Default::default(),
        })
    }

    pub(super) fn pipeline(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        blend: Blend,
    ) -> wgpu::RenderPipeline {
        Self::pipeline_with(device, layout, shader, format, vertex_entry, "uber", super::blend_state(blend))
    }

    pub(super) fn cached_uber_pipeline(
        device: &wgpu::Device,
        uber: cache::UberKey,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &'static str,
        blend: Blend,
    ) -> wgpu::RenderPipeline {
        let key = cache::UberPipelineKey { uber, format, vertex_entry, blend };
        let device_cache = (format != wgpu::TextureFormat::Rgba8Snorm)
            .then(|| cache::for_device(device))
            .flatten();
        if let Some(pipeline) = device_cache.as_ref().and_then(|c| c.get_uber_pipeline(key)) {
            return pipeline;
        }
        let pipeline = Self::pipeline(device, layout, shader, format, vertex_entry, blend);
        if let Some(c) = &device_cache {
            c.put_uber_pipeline(key, pipeline.clone());
        }
        pipeline
    }

    pub(super) fn pipeline_with(
        device: &wgpu::Device,
        layout: &wgpu::PipelineLayout,
        shader: &dxbc::Shaders,
        format: wgpu::TextureFormat,
        vertex_entry: &str,
        label: &str,
        blend: wgpu::BlendState,
    ) -> wgpu::RenderPipeline {
        let pipeline_cache = cache::wgpu_pipeline_cache(device);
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
            cache: pipeline_cache.as_ref(),
        });
        cache::note_pipeline_compiled(device);
        pipeline
    }

    pub(super) fn image_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
        Self::texture(device, "image atlas", wgpu::TextureFormat::Rgba8UnormSrgb, width, height)
    }

    /// A sampled texture the CPU fills with `write_rows`.
    pub(super) fn texture(device: &wgpu::Device, label: &str, format: wgpu::TextureFormat, width: u32, height: u32) -> wgpu::Texture {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some(label),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    pub(super) fn bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        outlines: Option<&wgpu::Texture>,
        atlas: &wgpu::Texture,
        images: &wgpu::Texture,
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
            // The Windfoil shader's outline store (render/variant.rs); Classic has no binding 4.
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(outline_view.as_ref().unwrap_or(&atlas_view)),
            },
        ];
        let count = if outline_view.is_some() { 5 } else { 4 };
        device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries[..count] })
    }

    /// The pipeline that draws into a `format` target: the layer's additive one inside a
    /// `Blend::PlusLighter` layer, else the frame's or the `add_format` one.
    pub(super) fn draw_pipeline(&self, format: wgpu::TextureFormat, target: Option<usize>) -> &wgpu::RenderPipeline {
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

    fn ensure_extra_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        if format != self.format && !self.extra.iter().any(|(f, _)| *f == format) {
            let p = Self::cached_uber_pipeline(device, self.uber_key, &self.layout, &self.shader, format, self.vertex_entry, Blend::SourceOver);
            self.extra.push((format, p));
            cache::flush_pipeline_cache_async(device);
        }
    }

    /// Like `add_format`, without eagerly allocating a backdrop texture or marking the format
    /// as an explicit main-pass target: used by `prepare_layers` immediately before
    /// `prepare_backdrops` decides whether any active backdrop effect renders inside a layer.
    pub(super) fn add_layer_target_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.ensure_extra_pipeline(device, format);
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
        self.ensure_extra_pipeline(device, format);
        self.register_dependent_format(device, format, true);
    }

    /// Switches the frame pass's target format (setting `srgb_blend` from `format`: `true` for
    /// `Rgba8Unorm` / `Bgra8Unorm`, `false` for `*Srgb` and floating-point targets), keeping the
    /// glyph and image atlases and `extra` pipelines. Offscreen layer targets stay warm when
    /// [`Self::layer_format`] is unchanged; otherwise they are dropped and a new `prepare` is
    /// required before the next draw.
    pub fn set_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        self.try_set_format(device, format).unwrap_or_else(|error| panic!("{error}"));
    }

    /// Like [`Self::set_format`], returning an error and leaving the renderer unchanged if the
    /// GPU rejects the pipeline for `format`.
    pub(crate) fn try_set_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> Result<(), ShaderError> {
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
                    #[cfg(target_arch = "wasm32")]
                    let web_scopes = crate::platform::web::health::Scopes::push(device);
                    let built = shader_check::checked_sync(device, || {
                        Self::pipeline(device, &self.layout, &self.shader, format, self.vertex_entry, Blend::SourceOver)
                    });
                    #[cfg(target_arch = "wasm32")]
                    if let Some(scopes) = web_scopes {
                        let answer = shader_check::pop_scope_answer(scopes, &self.uber_check_wake);
                        let _ = self.uber_check.step(&mut self.uber_check_seq, shader_check::UberCheckEvent::Started(answer));
                    }
                    let pipeline = built?;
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
        let old = std::mem::replace(&mut self.pipeline, next);
        self.extra.push((self.format, old));
        // The pinned pipelines go with the frame pipeline: kept for the old format, made on their thread for a new one.
        if let Some(pinned) = self.pinned.take() { self.pinned_extra.push((self.format, pinned)); }
        self.format = format;
        self.invalidate_damage();
        self.lcd = variant::Lcd::Unbuilt;
        match self.pinned_extra.iter().position(|(f, _)| *f == format) {
            Some(i) => self.pinned = Some(self.pinned_extra.swap_remove(i).1),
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
    pub(crate) fn set_uber_check_wake(&self, wake: crate::Waker) {
        let already_answered = self.uber_check.has_answer() || self.breakers.has_answer();
        *self.uber_check_wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake.clone());
        if already_answered {
            wake();
        }
    }

    /// Advances the async primary-shader check and returns the rejection reason if the browser
    /// rejected the uber shader or pipeline.
    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    pub(crate) fn poll_uber_check(&mut self) -> Option<String> {
        if let Some(event) = self.uber_check.answered()
            && let Some(shader_check::UberCheckEffect::Fail(reason)) =
                self.uber_check.step(&mut self.uber_check_seq, event).into_iter().next()
        {
            return Some(reason);
        }
        self.uber_check.failed_reason().map(str::to_owned)
    }
}
