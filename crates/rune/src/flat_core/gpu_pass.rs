#![forbid(unsafe_code)]
//! Minimal two-pipeline GPU pass (`rect_fast` + `glyph_compact_unfaded`) for `flat_core`.
//!
//! Resolves both shaders from `rune-gpu`'s always-linked flat-core archives via `"b3:<64-hex>"`
//! sentinels without registering the lazy uber or effects shader libraries, sharing the exact
//! 8-entry `WindfoilGroup0` group-0 layout so precompiled DXBC/SPIR-V/MSL bindings match.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
mod imp {
    use std::borrow::Cow;
    use std::future::Future;
    use std::num::NonZeroU64;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    use rune_gpu::{self as g, BufferUsages as BU, ShaderStages as SS, TextureFormat as TF};
    use rune_paint::{Globals, Instance, SPATIAL_TABLE_BYTES, SpatialNode};
    use rune_window::window::Window;

    use super::super::layout_text::{
        ATLAS_W, DrawCmd, RawCompactGlyph, RawCompactStyle, STYLE_BLOCK_LEN,
    };

    const RECT_FAST_VERTICES: u32 = 14;
    const RECT_FAST_SENTINEL: &str =
        "b3:79147f988c72afb4dcbc0e49de2872baa44b913e9c928165398ec5509cc24465";
    const GLYPH_COMPACT_UNFADED_SENTINEL: &str =
        "b3:a489e435363cf745a1a58b57501fb7971367023261e4af170df150154ae7f676";
    const STYLE_BLOCK_BYTES: u64 = 4096;
    /// Uniform buffers required by `glyph_compact_unfaded` (`g`, `projection`, `spatial`, and `style_block`).
    const MIN_UNIFORM_BUFFERS_PER_STAGE: u32 = 4;
    const RECT_ATTRS: [g::VertexAttribute; 8] = g::vertex_attr_array![
        0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4,
        4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Uint32x4,
    ];
    const GLYPH_ATTRS: [g::VertexAttribute; 3] =
        g::vertex_attr_array![0 => Float32x4, 1 => Uint16x2, 2 => Uint32];

    const _: () = {
        assert!(size_of::<Globals>() == 32 && size_of::<Instance>() == 128);
        assert!(size_of::<RawCompactGlyph>() == 24);
        assert!(STYLE_BLOCK_LEN * size_of::<RawCompactStyle>() == 4096);
    };

    /// Explicit result of one [`FlatGpu::render`] submission attempt.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum RenderOutcome {
        Presented,
        Suboptimal,
        Retry,
        Skipped,
    }

    impl RenderOutcome {
        #[inline]
        pub(crate) const fn presented(self) -> bool {
            matches!(self, Self::Presented | Self::Suboptimal)
        }

        #[inline]
        pub(crate) const fn should_retry(self) -> bool {
            matches!(self, Self::Suboptimal | Self::Retry)
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum ActivePipe {
        None,
        Rect,
        Glyph(u32),
    }

    pub(crate) struct FlatGpu {
        surface: g::Surface<'static>,
        config: g::SurfaceConfiguration,
        device: g::Device,
        queue: g::Queue,
        globals_buf: g::Buffer,
        spatial_buf: g::Buffer,
        proj_offset: u64,
        last_viewport_bits: Option<[u32; 2]>,
        atlas: g::Texture,
        atlas_rows: u32,
        dummy_rgba: g::Texture,
        dummy_uint: g::Texture,
        sampler: g::Sampler,
        group0_bgl: g::BindGroupLayout,
        group0_bg: g::BindGroup,
        style_bgl: g::BindGroupLayout,
        style_bg: g::BindGroup,
        style_stride: u64,
        rect_pipeline: g::RenderPipeline,
        glyph_pipeline: g::RenderPipeline,
        rect_buf: (g::Buffer, u64),
        glyph_buf: (g::Buffer, u64),
        style_buf: (g::Buffer, u64),
    }

    impl FlatGpu {
        pub(crate) fn new(
            window: Arc<Window>,
            w: u32,
            h: u32,
            rows: u32,
        ) -> Result<Self, &'static str> {
            let inst = g::Instance::new(g::InstanceDescriptor::new_without_display_handle());
            let surface = inst
                .create_surface(window)
                .map_err(|_| "failed to create GPU surface")?;
            let req = g::RequestAdapterOptions {
                compatible_surface: Some(&surface),
                ..Default::default()
            };
            let adapter = poll_ready(inst.request_adapter(&req))
                .ok_or("GPU adapter request did not complete synchronously")?
                .map_err(|_| "no compatible GPU adapter")?;
            if !supports_compact_glyphs(&adapter.get_info(), &adapter.limits()) {
                return Err("GPU adapter does not support compact glyph pipeline");
            }
            let desc = g::DeviceDescriptor {
                required_limits: adapter.limits(),
                ..Default::default()
            };
            let (device, queue) = poll_ready(adapter.request_device(&desc))
                .ok_or("GPU device request did not complete synchronously")?
                .map_err(|_| "failed to open GPU device")?;
            let limits = device.limits();
            if !supports_compact_glyphs(&device.adapter_info(), &limits) {
                return Err("GPU device does not support compact glyph pipeline");
            }
            let mut config = surface
                .get_default_config(&adapter, w.max(1), h.max(1))
                .ok_or("GPU surface has no compatible configuration")?;
            config.present_mode = g::PresentMode::Fifo;
            surface.configure(&device, &config);

            let align = u64::from(limits.min_uniform_buffer_offset_alignment.max(1));
            let proj_offset = align.max(32);
            let style_stride = STYLE_BLOCK_BYTES.next_multiple_of(align);
            let globals_buf = mk_buf(&device, proj_offset + 16, BU::UNIFORM);
            queue.write_buffer(&globals_buf, proj_offset, &[0u8; 16]);
            let spatial_buf = mk_spatial_buf(&device);

            let atlas_rows = rows.max(1);
            let atlas = mk_tex(&device, TF::R8Unorm, ATLAS_W, atlas_rows);
            let dummy_rgba = mk_tex(&device, TF::Rgba8UnormSrgb, 1, 1);
            let dummy_uint = mk_tex(&device, TF::Rgba32Uint, 1, 1);
            let sampler = device.create_sampler(&g::SamplerDescriptor {
                mag_filter: g::FilterMode::Linear,
                min_filter: g::FilterMode::Linear,
                ..Default::default()
            });

            let group0_bgl = mk_group0_bgl(&device);
            let group0_bg = mk_group0_bg(
                &device,
                &group0_bgl,
                &globals_buf,
                proj_offset,
                &spatial_buf,
                &atlas,
                &dummy_rgba,
                &dummy_uint,
                &sampler,
            );
            let style_bgl = mk_style_bgl(&device);
            let style_buf = (mk_buf(&device, style_stride, BU::UNIFORM), style_stride);
            let style_bg = mk_style_bg(&device, &style_bgl, &style_buf.0);

            let fmt = config.format;
            let rect_pipeline = mk_pipe(
                &device,
                &[Some(&group0_bgl)],
                RECT_FAST_SENTINEL,
                ("vs", "fs"),
                128,
                &RECT_ATTRS,
                fmt,
            );
            let glyph_pipeline = mk_pipe(
                &device,
                &[Some(&group0_bgl), Some(&style_bgl)],
                GLYPH_COMPACT_UNFADED_SENTINEL,
                ("vs_glyph_compact_unfaded", "fs_glyph_compact_unfaded"),
                24,
                &GLYPH_ATTRS,
                fmt,
            );
            let rect_buf = (mk_buf(&device, 64 * 128, BU::VERTEX), 64 * 128);
            let glyph_buf = (mk_buf(&device, 128 * 24, BU::VERTEX), 128 * 24);
            Ok(Self {
                surface,
                config,
                device,
                queue,
                globals_buf,
                spatial_buf,
                proj_offset,
                last_viewport_bits: None,
                atlas,
                atlas_rows,
                dummy_rgba,
                dummy_uint,
                sampler,
                group0_bgl,
                group0_bg,
                style_bgl,
                style_bg,
                style_stride,
                rect_pipeline,
                glyph_pipeline,
                rect_buf,
                glyph_buf,
                style_buf,
            })
        }

        pub(crate) fn srgb_blend(&self) -> bool {
            matches!(self.config.format, TF::Bgra8Unorm | TF::Rgba8Unorm)
        }

        pub(crate) fn atlas_rows(&self) -> u32 {
            self.atlas_rows
        }

        pub(crate) fn resize(&mut self, w: u32, h: u32) {
            if w > 0 && h > 0 && (self.config.width != w || self.config.height != h) {
                (self.config.width, self.config.height) = (w, h);
                self.surface.configure(&self.device, &self.config);
            }
        }

        pub(crate) fn recreate_atlas(&mut self, rows: u32) {
            let rows = rows.max(1);
            if rows == self.atlas_rows {
                return;
            }
            self.atlas = mk_tex(&self.device, TF::R8Unorm, ATLAS_W, rows);
            self.atlas_rows = rows;
            self.group0_bg = mk_group0_bg(
                &self.device,
                &self.group0_bgl,
                &self.globals_buf,
                self.proj_offset,
                &self.spatial_buf,
                &self.atlas,
                &self.dummy_rgba,
                &self.dummy_uint,
                &self.sampler,
            );
        }

        pub(crate) fn upload_atlas_dirty(&self, data: &[u8], [x0, y0, x1, y1]: [u32; 4]) {
            let (x1, y1) = (x1.min(ATLAS_W), y1.min(self.atlas_rows));
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let (w, h, stride) = (x1 - x0, y1 - y0, ATLAS_W as usize);
            let start = (y0 as usize)
                .saturating_mul(stride)
                .saturating_add(x0 as usize);
            if start.saturating_add((h as usize - 1) * stride + w as usize) > data.len() {
                return;
            }
            let dst = g::TexelCopyTextureInfo {
                texture: &self.atlas,
                mip_level: 0,
                origin: g::Origin3d { x: x0, y: y0, z: 0 },
                aspect: g::TextureAspect::All,
            };
            let layout = g::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(ATLAS_W),
                rows_per_image: Some(h),
            };
            let size = g::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            };
            self.queue.write_texture(dst, &data[start..], layout, size);
        }

        /// Uploads frame buffers, submits `cmds`, and returns whether the frame was presented or
        /// requires a retry redraw.
        pub(crate) fn render(
            &mut self,
            viewport: [f32; 2],
            rects: &[Instance],
            glyphs: &[RawCompactGlyph],
            styles: &[RawCompactStyle],
            cmds: &[DrawCmd],
        ) -> RenderOutcome {
            if self.config.width == 0 || self.config.height == 0 {
                return RenderOutcome::Skipped;
            }
            let (frame, suboptimal) = match self.surface.get_current_texture() {
                g::CurrentSurfaceTexture::Success(f) => (f, false),
                g::CurrentSurfaceTexture::Suboptimal(f) => (f, true),
                g::CurrentSurfaceTexture::Outdated | g::CurrentSurfaceTexture::Lost => {
                    self.surface.configure(&self.device, &self.config);
                    return RenderOutcome::Retry;
                }
                g::CurrentSurfaceTexture::Timeout => return RenderOutcome::Retry,
                g::CurrentSurfaceTexture::Occluded | g::CurrentSurfaceTexture::Validation => {
                    return RenderOutcome::Skipped;
                }
            };
            let vp_bits = viewport.map(f32::to_bits);
            if self.last_viewport_bits != Some(vp_bits) {
                let gl = Globals {
                    viewport,
                    pad: [0.0; 2],
                    flags: [f32::from(self.srgb_blend()), 0.0, 0.0, 0.0],
                };
                self.queue
                    .write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&gl));
                self.last_viewport_bits = Some(vp_bits);
            }
            upload_vb(
                &self.device,
                &self.queue,
                &mut self.rect_buf,
                bytemuck::cast_slice(rects),
            );
            upload_vb(
                &self.device,
                &self.queue,
                &mut self.glyph_buf,
                bytemuck::cast_slice(glyphs),
            );
            self.upload_styles(styles);

            let view = frame.texture.create_view(&Default::default());
            let mut enc = self
                .device
                .create_command_encoder(&g::CommandEncoderDescriptor { label: None });
            self.record_pass(&mut enc, &view, rects.len(), glyphs.len(), cmds);
            self.queue.submit([enc.finish()]);
            frame.present();
            if suboptimal {
                self.surface.configure(&self.device, &self.config);
                RenderOutcome::Suboptimal
            } else {
                RenderOutcome::Presented
            }
        }

        fn upload_styles(&mut self, styles: &[RawCompactStyle]) {
            if styles.is_empty() {
                return;
            }
            let blocks = styles.len().div_ceil(STYLE_BLOCK_LEN) as u64;
            let need = blocks.saturating_mul(self.style_stride);
            if grow(&self.device, &mut self.style_buf, need, BU::UNIFORM) {
                self.style_bg = mk_style_bg(&self.device, &self.style_bgl, &self.style_buf.0);
            }
            if self.style_stride == STYLE_BLOCK_BYTES {
                self.queue
                    .write_buffer(&self.style_buf.0, 0, bytemuck::cast_slice(styles));
            } else {
                for (i, chunk) in styles.chunks(STYLE_BLOCK_LEN).enumerate() {
                    let off = (i as u64).saturating_mul(self.style_stride);
                    self.queue
                        .write_buffer(&self.style_buf.0, off, bytemuck::cast_slice(chunk));
                }
            }
        }

        fn record_pass(
            &self,
            enc: &mut g::CommandEncoder,
            view: &g::TextureView,
            r_len: usize,
            g_len: usize,
            cmds: &[DrawCmd],
        ) {
            let ops = g::Operations {
                load: g::LoadOp::Clear(g::Color::TRANSPARENT),
                store: g::StoreOp::Store,
            };
            let att = [Some(g::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops,
            })];
            let mut pass = enc.begin_render_pass(&g::RenderPassDescriptor {
                label: None,
                color_attachments: &att,
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_bind_group(0, &self.group0_bg, &[]);
            let mut active = ActivePipe::None;
            for cmd in cmds {
                match cmd {
                    DrawCmd::RectRange(r) if r.start < r.end && (r.end as usize) <= r_len => {
                        if active != ActivePipe::Rect {
                            pass.set_pipeline(&self.rect_pipeline);
                            pass.set_vertex_buffer(0, self.rect_buf.0.slice(..));
                            active = ActivePipe::Rect;
                        }
                        pass.draw(0..RECT_FAST_VERTICES, r.clone());
                    }
                    DrawCmd::GlyphRange {
                        glyphs: r,
                        style_block: blk,
                    } if r.start < r.end && (r.end as usize) <= g_len => {
                        let off = u64::from(*blk).saturating_mul(self.style_stride);
                        let Ok(dyn_off) = u32::try_from(off) else {
                            continue;
                        };
                        if off.saturating_add(STYLE_BLOCK_BYTES) > self.style_buf.1 {
                            continue;
                        }
                        if !matches!(active, ActivePipe::Glyph(_)) {
                            pass.set_pipeline(&self.glyph_pipeline);
                            pass.set_vertex_buffer(0, self.glyph_buf.0.slice(..));
                        }
                        if active != ActivePipe::Glyph(*blk) {
                            pass.set_bind_group(1, &self.style_bg, &[dyn_off]);
                            active = ActivePipe::Glyph(*blk);
                        }
                        pass.draw(0..4, r.clone());
                    }
                    _ => {}
                }
            }
        }
    }

    /// Mirrors `rune-render`'s `supports_compact_glyphs` guard (rejecting driver-quirked adapters
    /// such as pre-27 / Haswell Intel DX12 and Linux Vulkan Qualcomm Adreno, plus adapters lacking
    /// the 2-group, 4-uniform, `4 KiB` dynamic style limits).
    fn supports_compact_glyphs(info: &g::AdapterInfo, limits: &g::Limits) -> bool {
        !g::present_policy::disables_compact_glyphs(info)
            && limits.max_bind_groups >= 2
            && limits.max_uniform_buffers_per_shader_stage >= MIN_UNIFORM_BUFFERS_PER_STAGE
            && limits.max_uniform_buffer_binding_size >= STYLE_BLOCK_BYTES
            && limits.max_dynamic_uniform_buffers_per_pipeline_layout >= 1
    }

    fn poll_ready<F: Future>(fut: F) -> Option<F::Output> {
        match pin!(fut).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => Some(v),
            Poll::Pending => None,
        }
    }

    fn mk_buf(dev: &g::Device, size: u64, usage: BU) -> g::Buffer {
        dev.create_buffer(&g::BufferDescriptor {
            label: None,
            size: size.max(4),
            usage: usage | BU::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn grow(dev: &g::Device, slot: &mut (g::Buffer, u64), need: u64, usage: BU) -> bool {
        if need <= slot.1 {
            return false;
        }
        let next = need.checked_next_power_of_two().unwrap_or(need).max(64);
        *slot = (mk_buf(dev, next, usage), next);
        true
    }

    fn upload_vb(dev: &g::Device, queue: &g::Queue, slot: &mut (g::Buffer, u64), bytes: &[u8]) {
        if !bytes.is_empty() {
            grow(dev, slot, bytes.len() as u64, BU::VERTEX);
            queue.write_buffer(&slot.0, 0, bytes);
        }
    }

    fn mk_tex(dev: &g::Device, format: TF, width: u32, height: u32) -> g::Texture {
        dev.create_texture(&g::TextureDescriptor {
            label: None,
            size: g::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: g::TextureDimension::D2,
            format,
            usage: g::TextureUsages::TEXTURE_BINDING | g::TextureUsages::COPY_DST,
            view_formats: &[],
        })
    }

    fn mk_spatial_buf(dev: &g::Device) -> g::Buffer {
        let buf = dev.create_buffer(&g::BufferDescriptor {
            label: None,
            size: SPATIAL_TABLE_BYTES as u64,
            usage: BU::UNIFORM | BU::COPY_DST,
            mapped_at_creation: true,
        });
        if let Ok(mut range) = buf.slice(..).get_mapped_range_mut() {
            range.slice(..).fill(0);
            range
                .slice(0..size_of::<SpatialNode>())
                .copy_from_slice(bytemuck::bytes_of(&SpatialNode::IDENTITY));
        }
        buf.unmap();
        buf
    }

    fn mk_group0_bgl(dev: &g::Device) -> g::BindGroupLayout {
        let u = g::BindingType::Buffer {
            ty: g::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        };
        let spatial = g::BindingType::Buffer {
            ty: g::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(SPATIAL_TABLE_BYTES as u64),
        };
        let t = |sample_type| g::BindingType::Texture {
            sample_type,
            view_dimension: g::TextureViewDimension::D2,
            multisampled: false,
        };
        let flt = t(g::TextureSampleType::Float { filterable: true });
        let smp = g::BindingType::Sampler(g::SamplerBindingType::Filtering);
        let e = |binding, visibility, ty| g::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let entries = [
            e(0, SS::VERTEX_FRAGMENT, u),
            e(
                1,
                SS::FRAGMENT,
                t(g::TextureSampleType::Float { filterable: false }),
            ),
            e(2, SS::FRAGMENT, flt),
            e(3, SS::VERTEX_FRAGMENT, u),
            e(4, SS::FRAGMENT, smp),
            e(5, SS::FRAGMENT, t(g::TextureSampleType::Uint)),
            e(6, SS::FRAGMENT, flt),
            e(7, SS::VERTEX_FRAGMENT, spatial),
        ];
        dev.create_bind_group_layout(&g::BindGroupLayoutDescriptor {
            label: None,
            entries: &entries,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn mk_group0_bg(
        dev: &g::Device,
        layout: &g::BindGroupLayout,
        globals: &g::Buffer,
        proj_off: u64,
        spatial: &g::Buffer,
        atlas: &g::Texture,
        rgba: &g::Texture,
        uint: &g::Texture,
        smp: &g::Sampler,
    ) -> g::BindGroup {
        let av = atlas.create_view(&Default::default());
        let rv = rgba.create_view(&Default::default());
        let uv = uint.create_view(&Default::default());
        let proj = g::BufferBinding {
            buffer: globals,
            offset: proj_off,
            size: NonZeroU64::new(16),
        };
        let b = |binding, resource| g::BindGroupEntry { binding, resource };
        let tv = |binding, v| b(binding, g::BindingResource::TextureView(v));
        let entries = [
            b(0, globals.as_entire_binding()),
            tv(1, &av),
            tv(2, &rv),
            b(3, g::BindingResource::Buffer(proj)),
            b(4, g::BindingResource::Sampler(smp)),
            tv(5, &uv),
            tv(6, &rv),
            b(
                7,
                g::BindingResource::Buffer(g::BufferBinding {
                    buffer: spatial,
                    offset: 0,
                    size: NonZeroU64::new(SPATIAL_TABLE_BYTES as u64),
                }),
            ),
        ];
        dev.create_bind_group(&g::BindGroupDescriptor {
            label: None,
            layout,
            entries: &entries,
        })
    }

    fn mk_style_bgl(dev: &g::Device) -> g::BindGroupLayout {
        let ty = g::BindingType::Buffer {
            ty: g::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(STYLE_BLOCK_BYTES),
        };
        let entries = [g::BindGroupLayoutEntry {
            binding: 0,
            visibility: SS::VERTEX,
            ty,
            count: None,
        }];
        dev.create_bind_group_layout(&g::BindGroupLayoutDescriptor {
            label: None,
            entries: &entries,
        })
    }

    fn mk_style_bg(
        dev: &g::Device,
        layout: &g::BindGroupLayout,
        buffer: &g::Buffer,
    ) -> g::BindGroup {
        let binding = g::BufferBinding {
            buffer,
            offset: 0,
            size: NonZeroU64::new(STYLE_BLOCK_BYTES),
        };
        let entries = [g::BindGroupEntry {
            binding: 0,
            resource: g::BindingResource::Buffer(binding),
        }];
        dev.create_bind_group(&g::BindGroupDescriptor {
            label: None,
            layout,
            entries: &entries,
        })
    }

    fn mk_pipe(
        dev: &g::Device,
        bgls: &[Option<&g::BindGroupLayout>],
        sentinel: &str,
        (vs, fs): (&str, &str),
        array_stride: u64,
        attributes: &[g::VertexAttribute],
        format: TF,
    ) -> g::RenderPipeline {
        let layout = dev.create_pipeline_layout(&g::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: bgls,
            immediate_size: 0,
        });
        let module = dev.create_shader_module(g::ShaderModuleDescriptor {
            label: None,
            source: g::ShaderSource::Wgsl(Cow::Borrowed(sentinel)),
        });
        let buffers = [Some(g::VertexBufferLayout {
            array_stride,
            step_mode: g::VertexStepMode::Instance,
            attributes,
        })];
        let targets = [Some(g::ColorTargetState {
            format,
            blend: Some(g::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
            write_mask: g::ColorWrites::ALL,
        })];
        let primitive = g::PrimitiveState {
            topology: g::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        };
        dev.create_render_pipeline(&g::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: g::VertexState {
                module: &module,
                entry_point: Some(vs),
                compilation_options: Default::default(),
                buffers: &buffers,
            },
            primitive,
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(g::FragmentState {
                module: &module,
                entry_point: Some(fs),
                compilation_options: Default::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) use imp::FlatGpu;

#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[allow(dead_code)]
pub(crate) struct FlatGpu;
