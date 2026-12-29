//! Lazy runtime-WGSL GPU pass for [`rune_paint::PaintShader`] and [`rune_paint::ColorFilter`].
//!
//! Renders solid colours, tiled/3×3-transformed image shaders (`Clamp`, `Repeat`, `Mirror`,
//! `Decal`), linear/radial/two-point-conical/sweep gradients (up to
//! [`MAX_PAINT_SHADER_STOPS`] stops, unpremultiplied or premultiplied interpolation), composed
//! shaders, and 4×5 matrix / blend-mode / lighting colour filters without touching `shader.wgsl`
//! or any precompiled `.dxbc`, `.spv`, or `.metallib` archive.

pub(crate) mod wgsl;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::Zeroable;
use rune_paint::{
    ColorFilter, ColorFilterStep, GradientKind, LocalMatrix, MAX_INLINE_WGSL_BLEND_MODE,
    MAX_PAINT_SHADER_STOPS, PaintShader, normalize_gradient_stops,
};

use crate::layer_blur::{packed_uniform_stride, work_target_size};

const OP_COLOR: u32 = 0;
const OP_IMAGE: u32 = 1;
const OP_GRADIENT: u32 = 2;
const OP_COMPOSE: u32 = 3;
const OP_COLOR_MATRIX: u32 = 4;
const OP_COLOR_BLEND: u32 = 5;

/// GPU image input referenced by [`PaintShader::Image::image`].
#[derive(Clone, Copy)]
pub struct GpuShaderImage<'a> {
    pub view: &'a rune_gpu::TextureView,
    pub size: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ShaderUniforms {
    shader_meta: [u32; 4],
    meta2: [u32; 4],
    inv0: [f32; 4],
    inv1: [f32; 4],
    inv2: [f32; 4],
    geom0: [f32; 4],
    geom1: [f32; 4],
    geom2: [f32; 4],
    color: [f32; 4],
    stop_colors: [[f32; 4]; MAX_PAINT_SHADER_STOPS],
    stop_pos: [[f32; 4]; MAX_PAINT_SHADER_STOPS / 4],
}

const _: () = {
    assert!(size_of::<ShaderUniforms>() == 464);
    assert!(offset_of!(ShaderUniforms, shader_meta) == 0);
    assert!(offset_of!(ShaderUniforms, stop_colors) == 144);
    assert!(offset_of!(ShaderUniforms, stop_pos) == 400);
};
crate::pod::impl_pod_zeroable!(ShaderUniforms {
    shader_meta: [u32; 4],
    meta2: [u32; 4],
    inv0: [f32; 4],
    inv1: [f32; 4],
    inv2: [f32; 4],
    geom0: [f32; 4],
    geom1: [f32; 4],
    geom2: [f32; 4],
    color: [f32; 4],
    stop_colors: [[f32; 4]; MAX_PAINT_SHADER_STOPS],
    stop_pos: [[f32; 4]; MAX_PAINT_SHADER_STOPS / 4],
});

#[derive(Clone, Copy)]
enum TexRef {
    Dummy,
    Image(usize),
    Source,
    Scratch(usize),
    Dest,
}

struct PlannedDraw {
    a: TexRef,
    b: TexRef,
    dst: TexRef,
    uniforms: ShaderUniforms,
}

/// Lazily compiled per-format GPU evaluator for [`PaintShader`] and [`ColorFilter`].
#[derive(Default)]
pub struct PaintShaderPass {
    bind_layout: Option<rune_gpu::BindGroupLayout>,
    pipeline_layout: Option<rune_gpu::PipelineLayout>,
    shader: Option<crate::dxbc::Shaders>,
    pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    dummy: Option<(rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    scratch: Vec<(rune_gpu::TextureFormat, rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    uniform_buf: Option<rune_staging::OwnedBuffer>,
    uniform_cursor: u64,
    retired_uniforms: Vec<rune_staging::OwnedBuffer>,
    unavailable: bool,
}

impl PaintShaderPass {
    /// Creates an empty, uncompiled pass (zero GPU allocations until first encode).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the per-frame uniform sub-allocation cursor after prior submissions complete or are
    /// queued.
    pub fn begin_frame(&mut self) {
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
    }

    /// Drops the cached `ShaderModule` on idle trim while keeping compiled pipelines warm.
    #[inline]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    /// Releases pooled scratch textures, uniform buffers, and the cached shader module.
    pub fn release(&mut self) {
        self.shader = None;
        self.scratch.clear();
        self.dummy = None;
        self.uniform_buf = None;
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
    }

    /// Returns total logical GPU bytes held by pooled scratch and dummy textures.
    pub fn scratch_bytes(&self) -> u64 {
        let s: u64 = self
            .scratch
            .iter()
            .map(|(_, t, _)| crate::residency::texture_logical_bytes(t))
            .sum();
        let d = self
            .dummy
            .as_ref()
            .map_or(0, |(t, _)| crate::residency::texture_logical_bytes(t));
        s.saturating_add(d)
    }

    fn ensure_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> bool {
        if self.unavailable {
            return false;
        }
        if self.pipelines.iter().any(|(f, _)| *f == format) {
            return true;
        }
        if self.shader.is_none() && !crate::layers::filter::can_compile_runtime_wgsl(device) {
            self.unavailable = true;
            return false;
        }
        let bind_layout = self.bind_layout.get_or_insert_with(|| {
            let tex_entry = |binding| rune_gpu::BindGroupLayoutEntry {
                binding,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            };
            device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                label: Some("paint shader inputs"),
                entries: &[
                    tex_entry(0),
                    tex_entry(1),
                    rune_gpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: rune_gpu::ShaderStages::FRAGMENT,
                        ty: rune_gpu::BindingType::Buffer {
                            ty: rune_gpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(size_of::<ShaderUniforms>() as u64),
                        },
                        count: None,
                    },
                ],
            })
        });
        let pipeline_layout = self.pipeline_layout.get_or_insert_with(|| {
            device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("paint shader"),
                bind_group_layouts: &[Some(bind_layout)],
                immediate_size: 0,
            })
        });
        let cache = crate::pipelines::cache::borrow_pipeline_cache(device);
        let built = crate::shader_check::checked_sync(device, || {
            let shaders = match &self.shader {
                Some(existing) => existing.clone(),
                None => {
                    let src = [wgsl::COMMON_WGSL, "\n", wgsl::BODY_WGSL].concat();
                    crate::dxbc::Shaders::from_flat_wgsl(device, Some("paint shader"), &src)
                }
            };
            let pipeline = shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("paint shader"),
                    layout: Some(pipeline_layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[],
                    primitive: rune_gpu::PrimitiveState::default(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: cache.as_deref(),
                },
            );
            (shaders, pipeline)
        });
        match built {
            Ok((shaders, pipeline)) => {
                if self.shader.is_none() {
                    self.shader = Some(shaders);
                }
                self.pipelines.push((format, pipeline));
                true
            }
            Err(_) => {
                self.unavailable = true;
                self.shader = None;
                false
            }
        }
    }

    fn ensure_dummy(&mut self, device: &rune_gpu::Device) {
        if self.dummy.is_some() {
            return;
        }
        let tex = rune_staging::OwnedTexture::from(device.create_texture(
            &rune_gpu::TextureDescriptor {
                label: Some("paint shader dummy"),
                size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: rune_gpu::TextureFormat::Rgba8Unorm,
                usage: rune_gpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
        ));
        let view = tex.create_view(&Default::default());
        self.dummy = Some((tex, view));
    }

    fn ensure_scratch(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        count: usize,
    ) {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        let cap = [max_dim, max_dim];
        let need = [size[0] as f32, size[1] as f32];
        for i in 0..count {
            let have = self
                .scratch
                .get(i)
                .filter(|(f, _, _)| *f == format)
                .map(|(_, t, _)| [t.width(), t.height()]);
            let want = work_target_size(have, need, cap);
            if have != Some(want) {
                let (tex, view) = crate::layer_blur::make_scratch_texture(
                    device,
                    format,
                    "paint shader scratch",
                    want,
                );
                if i < self.scratch.len() {
                    self.scratch[i] = (format, tex, view);
                } else {
                    self.scratch.push((format, tex, view));
                }
            }
        }
    }

    fn alloc_uniforms(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        draws: &[PlannedDraw],
    ) -> (u64, u64) {
        let stride = packed_uniform_stride(
            size_of::<ShaderUniforms>() as u64,
            device.limits().min_uniform_buffer_offset_alignment,
        );
        let total = stride.saturating_mul(draws.len() as u64);
        let fits = self
            .uniform_buf
            .as_ref()
            .is_some_and(|b| self.uniform_cursor.saturating_add(total) <= b.size());
        if !fits {
            if let Some(old) = self.uniform_buf.take() {
                self.retired_uniforms.push(old);
            }
            let cap = total.max(stride * 8);
            self.uniform_buf = Some(rune_staging::OwnedBuffer::from(device.create_buffer(
                &rune_gpu::BufferDescriptor {
                    label: Some("paint shader uniforms"),
                    size: cap,
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            )));
            self.uniform_cursor = 0;
        }
        let base = self.uniform_cursor;
        if let Some(buf) = self.uniform_buf.as_ref() {
            for (i, d) in draws.iter().enumerate() {
                queue.write_buffer(buf, base + (i as u64) * stride, bytemuck::bytes_of(&d.uniforms));
            }
        }
        self.uniform_cursor = base + total;
        (base, stride)
    }

    /// Encodes `shader` into `destination` (`size` device pixels starting at canvas `origin`).
    ///
    /// Returns `false` if runtime WGSL compilation is unavailable, `size` is empty or exceeds the
    /// device limit, or the shader uses an unsupported `BlendMode` discriminant.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_shader(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        shader: &PaintShader,
        images: &[GpuShaderImage<'_>],
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        origin: [f32; 2],
        srgb: bool,
    ) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        if size[0] == 0 || size[1] == 0 || size[0] > max_dim || size[1] > max_dim {
            return false;
        }
        let mut draws = Vec::new();
        let mut max_scratch = 0usize;
        if !plan_shader(
            shader,
            LocalMatrix::IDENTITY,
            images,
            origin,
            srgb,
            TexRef::Dest,
            0,
            &mut max_scratch,
            &mut draws,
        ) {
            return false;
        }
        self.submit_draws(device, queue, encoder, &draws, max_scratch, images, None, destination, format, size)
    }

    /// Encodes `filter` reading `source` and writing `destination` (must be distinct textures).
    /// Returns `false` if runtime WGSL is unavailable or a blend mode is unsupported.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_color_filter(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        filter: &ColorFilter,
        source: &rune_gpu::TextureView,
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        srgb: bool,
    ) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        if size[0] == 0 || size[1] == 0 || size[0] > max_dim || size[1] > max_dim {
            return false;
        }
        let mut steps = Vec::new();
        filter.flatten_into(&mut steps);
        if steps.is_empty() {
            steps.push(ColorFilterStep::Matrix(rune_core::ColorMatrix::IDENTITY));
        }
        let mut draws = Vec::new();
        let mut max_scratch = 0usize;
        if !plan_filter_steps(&steps, TexRef::Source, TexRef::Dest, 0, srgb, &mut max_scratch, &mut draws) {
            return false;
        }
        self.submit_draws(device, queue, encoder, &draws, max_scratch, &[], Some(source), destination, format, size)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_draws(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        draws: &[PlannedDraw],
        max_scratch: usize,
        images: &[GpuShaderImage<'_>],
        source: Option<&rune_gpu::TextureView>,
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
    ) -> bool {
        if draws.is_empty() || !self.ensure_pipeline(device, format) {
            return false;
        }
        self.ensure_dummy(device);
        self.ensure_scratch(device, format, size, max_scratch);
        let (base, stride) = self.alloc_uniforms(device, queue, draws);
        let Some(bind_layout) = self.bind_layout.as_ref() else { return false };
        let Some((_, dummy_view)) = self.dummy.as_ref() else { return false };
        let Some(ubuf) = self.uniform_buf.as_ref() else { return false };
        let Some((_, pipeline)) = self.pipelines.iter().find(|(f, _)| *f == format) else {
            return false;
        };
        let resolve = |r: TexRef| -> &rune_gpu::TextureView {
            match r {
                TexRef::Dummy => dummy_view,
                TexRef::Image(i) => images.get(i).map_or(dummy_view, |img| img.view),
                TexRef::Source => source.unwrap_or(dummy_view),
                TexRef::Scratch(i) => &self.scratch[i].2,
                TexRef::Dest => destination,
            }
        };
        let u_size = NonZeroU64::new(size_of::<ShaderUniforms>() as u64);
        for (i, d) in draws.iter().enumerate() {
            let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("paint shader bind"),
                layout: bind_layout,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::TextureView(resolve(d.a)),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 1,
                        resource: rune_gpu::BindingResource::TextureView(resolve(d.b)),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 2,
                        resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                            buffer: ubuf,
                            offset: base + (i as u64) * stride,
                            size: u_size,
                        }),
                    },
                ],
            });
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("paint shader pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: resolve(d.dst),
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, size[0], size[1]);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

fn color_draw(dst: TexRef, color: [f32; 4]) -> PlannedDraw {
    let mut u = ShaderUniforms::zeroed();
    u.shader_meta[0] = OP_COLOR;
    u.color = color.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    PlannedDraw { a: TexRef::Dummy, b: TexRef::Dummy, dst, uniforms: u }
}

fn plan_filter_steps(
    steps: &[ColorFilterStep],
    input: TexRef,
    final_dst: TexRef,
    depth: usize,
    srgb: bool,
    max_scratch: &mut usize,
    out: &mut Vec<PlannedDraw>,
) -> bool {
    let mut cur = input;
    for (idx, step) in steps.iter().enumerate() {
        let is_last = idx + 1 == steps.len();
        let dst = if is_last {
            final_dst
        } else {
            let slot = depth + (idx & 1);
            let slot = if matches!(cur, TexRef::Scratch(s) if s == slot) {
                depth + ((idx + 1) & 1)
            } else {
                slot
            };
            *max_scratch = (*max_scratch).max(slot + 1);
            TexRef::Scratch(slot)
        };
        let mut u = ShaderUniforms::zeroed();
        match step {
            ColorFilterStep::Matrix(m) => {
                let rows = m.to_rows();
                u.shader_meta = [OP_COLOR_MATRIX, u32::from(srgb), 0, 0];
                for (r, row) in rows.iter().enumerate() {
                    u.stop_colors[r] = [row[0], row[1], row[2], row[3]];
                }
                u.stop_colors[4] = [rows[0][4], rows[1][4], rows[2][4], rows[3][4]];
            }
            ColorFilterStep::Blend { color, mode } => {
                if mode.as_u8() > MAX_INLINE_WGSL_BLEND_MODE {
                    return false;
                }
                u.shader_meta = [OP_COLOR_BLEND, u32::from(mode.as_u8()), u32::from(srgb), 0];
                u.color = *color;
            }
        }
        out.push(PlannedDraw { a: cur, b: TexRef::Dummy, dst, uniforms: u });
        cur = dst;
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn plan_shader(
    shader: &PaintShader,
    outer: LocalMatrix,
    images: &[GpuShaderImage<'_>],
    origin: [f32; 2],
    srgb: bool,
    dst: TexRef,
    depth: usize,
    max_scratch: &mut usize,
    out: &mut Vec<PlannedDraw>,
) -> bool {
    match shader {
        PaintShader::Color(c) => {
            out.push(color_draw(dst, *c));
            true
        }
        PaintShader::Image { image, tile_x, tile_y, sampling, local_matrix } => {
            let idx = *image as usize;
            let Some(img) = images.get(idx) else {
                out.push(color_draw(dst, [0.0; 4]));
                return true;
            };
            let Some(inv) = local_matrix.then(outer).invert_rows_f32() else {
                out.push(color_draw(dst, [0.0; 4]));
                return true;
            };
            let mut u = ShaderUniforms::zeroed();
            u.shader_meta = [OP_IMAGE, tile_x.as_u32(), tile_y.as_u32(), sampling.as_u32()];
            [u.inv0, u.inv1, u.inv2] = inv;
            u.geom0 = [origin[0], origin[1], img.size[0] as f32, img.size[1] as f32];
            out.push(PlannedDraw { a: TexRef::Image(idx), b: TexRef::Dummy, dst, uniforms: u });
            true
        }
        PaintShader::Gradient { kind, stops, tile, interpolation, local_matrix } => {
            let Some(inv) = local_matrix.then(outer).invert_rows_f32() else {
                out.push(color_draw(dst, [0.0; 4]));
                return true;
            };
            let mut norm = normalize_gradient_stops(stops);
            if norm.is_empty() {
                out.push(color_draw(dst, [0.0; 4]));
                return true;
            }
            if norm.len() > MAX_PAINT_SHADER_STOPS {
                norm.truncate(MAX_PAINT_SHADER_STOPS);
            }
            let mut u = ShaderUniforms::zeroed();
            let kind_id = match *kind {
                GradientKind::Linear { start, end } => {
                    u.geom1 = [start[0], start[1], end[0], end[1]];
                    0
                }
                GradientKind::Radial { center, radius } => {
                    u.geom1 = [center[0], center[1], radius, 0.0];
                    1
                }
                GradientKind::TwoPointConical { start, start_radius, end, end_radius } => {
                    u.geom1 = [start[0], start[1], start_radius, 0.0];
                    u.geom2 = [end[0], end[1], end_radius, 0.0];
                    2
                }
                GradientKind::Sweep { center, start_angle_deg, end_angle_deg } => {
                    u.geom1 = [center[0], center[1], start_angle_deg, end_angle_deg];
                    3
                }
            };
            u.shader_meta = [OP_GRADIENT, kind_id, tile.as_u32(), interpolation.as_u32()];
            u.meta2 = [norm.len() as u32, 0, 0, 0];
            [u.inv0, u.inv1, u.inv2] = inv;
            u.geom0 = [origin[0], origin[1], 0.0, 0.0];
            for (i, s) in norm.iter().enumerate() {
                u.stop_colors[i] = s.color;
                u.stop_pos[i >> 2][i & 3] = s.pos;
            }
            out.push(PlannedDraw { a: TexRef::Dummy, b: TexRef::Dummy, dst, uniforms: u });
            true
        }
        PaintShader::Compose { dst: d_sh, src: s_sh, mode } => {
            if mode.as_u8() > MAX_INLINE_WGSL_BLEND_MODE {
                return false;
            }
            let slot_d = depth;
            let slot_s = depth + 1;
            *max_scratch = (*max_scratch).max(slot_s + 1);
            if !plan_shader(d_sh, outer, images, origin, srgb, TexRef::Scratch(slot_d), depth + 2, max_scratch, out) {
                return false;
            }
            if !plan_shader(s_sh, outer, images, origin, srgb, TexRef::Scratch(slot_s), depth + 2, max_scratch, out) {
                return false;
            }
            let mut u = ShaderUniforms::zeroed();
            u.shader_meta = [OP_COMPOSE, u32::from(mode.as_u8()), 0, 0];
            out.push(PlannedDraw {
                a: TexRef::Scratch(slot_d),
                b: TexRef::Scratch(slot_s),
                dst,
                uniforms: u,
            });
            true
        }
        PaintShader::WithColorFilter { shader: inner, filter } => {
            let mut steps = Vec::new();
            filter.flatten_into(&mut steps);
            if steps.is_empty() {
                return plan_shader(inner, outer, images, origin, srgb, dst, depth, max_scratch, out);
            }
            let slot = depth;
            *max_scratch = (*max_scratch).max(slot + 1);
            if !plan_shader(inner, outer, images, origin, srgb, TexRef::Scratch(slot), depth + 1, max_scratch, out) {
                return false;
            }
            plan_filter_steps(&steps, TexRef::Scratch(slot), dst, depth, srgb, max_scratch, out)
        }
        PaintShader::WithLocalMatrix { shader: inner, matrix } => {
            let combined = matrix.then(outer);
            if !combined.is_identity() && combined.invert_rows_f32().is_none() {
                out.push(color_draw(dst, [0.0; 4]));
                return true;
            }
            plan_shader(inner, combined, images, origin, srgb, dst, depth, max_scratch, out)
        }
    }
}
