//! Lazy runtime-WGSL GPU executor for composable [`rune_paint::RenderEffectChain`]s.
//!
//! Reuses [`crate::layer_blur::ScratchPool`] (`primary` and `work`) for ping-ponging across
//! anisotropic Gaussian blurs (including `sigma > 64` via iterative per-axis 2× downsampling),
//! all four [`TileMode`]s, `Normal`/`Solid`/`Outer`/`Inner` blur mask filters, alpha-cast drop
//! shadows, colour filters, offsets, clip-to-layer, and layer alpha. Allocates at most one extra
//! pooled `aux` texture only when a multi-step chain must preserve an intermediate source across
//! a `BlurMask` or `DropShadow` blur.

mod layer;
mod wgsl;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use layer::LayerRenderEffectState;
pub(crate) use layer::{prepare_layer_render_effects, scratch_needs_in_place};

use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::Zeroable;
use rune_paint::{
    BlurKernel, ColorFilterStep, MAX_BLUR_KERNEL_TAPS, MAX_INLINE_WGSL_BLEND_MODE, RenderEffect,
    RenderEffectChain, TileMode, plan_blur,
};

use crate::layer_blur::{ScratchPool, make_scratch_texture, packed_uniform_stride, work_target_size};

const OP_RESAMPLE: u32 = 0;
const OP_BLUR_H: u32 = 1;
const OP_BLUR_V: u32 = 2;
const OP_BLUR_MASK: u32 = 3;
const OP_DROP_SHADOW: u32 = 4;
const OP_COLOR_MATRIX: u32 = 5;
const OP_COLOR_BLEND: u32 = 6;
const OP_OFFSET: u32 = 7;
const OP_CLIP_ALPHA: u32 = 8;
const OP_BLEND_IMAGES: u32 = 9;
const MAX_AUX_SLOTS: u8 = 8;

#[repr(C)]
#[derive(Clone, Copy)]
struct EffectUniforms {
    effect_meta: [u32; 4],
    sizes: [f32; 4],
    params0: [f32; 4],
    params1: [f32; 4],
    params2: [f32; 4],
    params3: [f32; 4],
    params4: [f32; 4],
    taps: [[f32; 4]; MAX_BLUR_KERNEL_TAPS],
}

const _: () = {
    assert!(size_of::<EffectUniforms>() == 624);
    assert!(offset_of!(EffectUniforms, effect_meta) == 0);
    assert!(offset_of!(EffectUniforms, sizes) == 16);
    assert!(offset_of!(EffectUniforms, taps) == 112);
};
crate::pod::impl_pod_zeroable!(EffectUniforms {
    effect_meta: [u32; 4],
    sizes: [f32; 4],
    params0: [f32; 4],
    params1: [f32; 4],
    params2: [f32; 4],
    params3: [f32; 4],
    params4: [f32; 4],
    taps: [[f32; 4]; MAX_BLUR_KERNEL_TAPS],
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Source,
    Primary,
    Work,
    Aux(u8),
    Dest,
}

impl Slot {
    #[inline]
    fn other_ping(self) -> Self {
        if self == Self::Primary { Self::Work } else { Self::Primary }
    }

    #[inline]
    fn is_preserved(self) -> bool {
        matches!(self, Self::Source | Self::Aux(_))
    }
}

struct PlannedPass {
    a: Slot,
    b: Slot,
    dst: Slot,
    viewport: [u32; 2],
    uniforms: EffectUniforms,
}

/// Lazily compiled per-format GPU executor for [`RenderEffectChain`].
#[derive(Default)]
pub struct RenderEffectPass {
    bind_layout: Option<rune_gpu::BindGroupLayout>,
    pipeline_layout: Option<rune_gpu::PipelineLayout>,
    shader: Option<crate::dxbc::Shaders>,
    pipelines: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
    aux: Vec<(rune_gpu::TextureFormat, rune_staging::OwnedTexture, rune_gpu::TextureView)>,
    uniform_buf: Option<rune_staging::OwnedBuffer>,
    uniform_cursor: u64,
    retired_uniforms: Vec<rune_staging::OwnedBuffer>,
    unavailable: bool,
}

impl RenderEffectPass {
    /// Creates an empty, uncompiled pass (zero GPU allocations until first encode).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the per-frame uniform sub-allocation cursor.
    pub fn begin_frame(&mut self) {
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
    }

    /// Drops the cached `ShaderModule` on idle trim while keeping compiled pipelines warm.
    #[inline]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    /// Releases the optional `aux` scratch texture, uniform buffers, and cached shader module.
    /// Call `ScratchPool::release` separately to release the shared `layer_blur` pool.
    pub fn release(&mut self) {
        self.shader = None;
        self.aux.clear();
        self.uniform_buf = None;
        self.uniform_cursor = 0;
        self.retired_uniforms.clear();
    }

    /// Logical GPU bytes held by this pass's optional `aux` textures (excluding `ScratchPool`).
    pub fn aux_bytes(&self) -> u64 {
        self.aux
            .iter()
            .map(|(_, t, _)| crate::residency::texture_logical_bytes(t))
            .sum()
    }

    /// Number of auxiliary scratch textures currently held by this pass.
    #[inline]
    pub fn aux_allocations(&self) -> u32 {
        self.aux.len() as u32
    }

    /// Logical GPU bytes held by this pass's uniform buffers (active and retired this frame).
    pub fn uniform_bytes(&self) -> u64 {
        let active = self.uniform_buf.as_ref().map_or(0, |b| b.size());
        let retired: u64 = self.retired_uniforms.iter().map(|b| b.size()).sum();
        active.saturating_add(retired)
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
                label: Some("render effect inputs"),
                entries: &[
                    tex_entry(0),
                    tex_entry(1),
                    rune_gpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: rune_gpu::ShaderStages::FRAGMENT,
                        ty: rune_gpu::BindingType::Buffer {
                            ty: rune_gpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(size_of::<EffectUniforms>() as u64),
                        },
                        count: None,
                    },
                ],
            })
        });
        let pipeline_layout = self.pipeline_layout.get_or_insert_with(|| {
            device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some("render effect"),
                bind_group_layouts: &[Some(bind_layout)],
                immediate_size: 0,
            })
        });
        let cache = crate::pipelines::cache::borrow_pipeline_cache(device);
        let built = crate::shader_check::checked_sync(device, || {
            let shaders = match &self.shader {
                Some(existing) => existing.clone(),
                None => {
                    let src = [crate::paint_shader::wgsl::COMMON_WGSL, "\n", wgsl::BODY_WGSL].concat();
                    crate::dxbc::Shaders::from_flat_wgsl(device, Some("render effect"), &src)
                }
            };
            let pipeline = shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("render effect"),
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

    fn ensure_aux(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        count: usize,
    ) {
        let max_dim = device.limits().max_texture_dimension_2d.max(1);
        for i in 0..count {
            let have = self
                .aux
                .get(i)
                .filter(|(f, _, _)| *f == format)
                .map(|(_, t, _)| [t.width(), t.height()]);
            let want = work_target_size(have, [size[0] as f32, size[1] as f32], [max_dim, max_dim]);
            if have != Some(want) {
                let (tex, view) = make_scratch_texture(device, format, "render effect aux", want);
                if i < self.aux.len() {
                    self.aux[i] = (format, tex, view);
                } else {
                    self.aux.push((format, tex, view));
                }
            }
        }
    }

    fn alloc_uniforms_with(
        &mut self,
        device: &rune_gpu::Device,
        passes: &[PlannedPass],
        mut write: impl FnMut(&rune_gpu::Buffer, u64, &[u8]),
    ) -> (u64, u64) {
        let stride = packed_uniform_stride(
            size_of::<EffectUniforms>() as u64,
            device.limits().min_uniform_buffer_offset_alignment,
        );
        let total = stride.saturating_mul(passes.len() as u64);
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
                    label: Some("render effect uniforms"),
                    size: cap,
                    usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                },
            )));
            self.uniform_cursor = 0;
        }
        let base = self.uniform_cursor;
        if let Some(buf) = self.uniform_buf.as_ref() {
            for (i, p) in passes.iter().enumerate() {
                write(buf, base + (i as u64) * stride, bytemuck::bytes_of(&p.uniforms));
            }
        }
        self.uniform_cursor = base + total;
        (base, stride)
    }

    /// Encodes `chain` reading `source` and writing `destination` (`size` device pixels), reusing
    /// `pool` for intermediate ping-pong textures. `source` and `destination` must be distinct
    /// textures; use [`Self::encode_chain_in_place`] when updating a single layer target.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_chain(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        pool: &mut ScratchPool,
        source: &rune_gpu::TextureView,
        destination: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        chain: &RenderEffectChain,
        srgb: bool,
    ) -> bool {
        self.encode_inner(device, queue, encoder, pool, source, destination, false, format, size, chain, srgb)
    }

    /// Encodes `chain` in place on `target` (which must have both `TEXTURE_BINDING` and
    /// `RENDER_ATTACHMENT`), bouncing through `pool` so `target` is never read and written in the
    /// same render pass.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_chain_in_place(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        pool: &mut ScratchPool,
        target: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        chain: &RenderEffectChain,
        srgb: bool,
    ) -> bool {
        self.encode_inner(device, queue, encoder, pool, target, target, true, format, size, chain, srgb)
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_inner(
        &mut self,
        device: &rune_gpu::Device,
        queue: &rune_gpu::Queue,
        encoder: &mut rune_gpu::CommandEncoder,
        pool: &mut ScratchPool,
        source: &rune_gpu::TextureView,
        destination: &rune_gpu::TextureView,
        in_place: bool,
        format: rune_gpu::TextureFormat,
        size: [u32; 2],
        chain: &RenderEffectChain,
        srgb: bool,
    ) -> bool {
        let max_dim = device.limits().max_texture_dimension_2d;
        if size[0] == 0 || size[1] == 0 || size[0] > max_dim || size[1] > max_dim {
            return false;
        }
        let Some((mut passes, aux_used)) = plan_chain(size, chain, srgb, in_place) else {
            return false;
        };
        if passes.is_empty() {
            return true;
        }
        finalize_dest(&mut passes, size, in_place);
        if !self.ensure_pipeline(device, format) {
            return false;
        }
        let uses = |slot: Slot| passes.iter().any(|p| p.a == slot || p.b == slot || p.dst == slot);
        let need_primary = uses(Slot::Primary);
        let need_work = uses(Slot::Work);
        if need_primary || need_work {
            let need = [size[0] as f32, size[1] as f32];
            let cap = [max_dim, max_dim];
            pool.prepare_for_format(
                device,
                format,
                need,
                cap,
                need_work.then_some((need, cap)),
            );
        }
        if aux_used > 0 {
            self.ensure_aux(device, format, size, usize::from(aux_used));
        }
        let (base, stride) = self.alloc_uniforms_with(device, &passes, |buf, off, bytes| {
            queue.write_buffer(buf, off, bytes);
        });
        let Some(bind_layout) = self.bind_layout.as_ref() else { return false };
        let Some(ubuf) = self.uniform_buf.as_ref() else { return false };
        let Some((_, pipeline)) = self.pipelines.iter().find(|(f, _)| *f == format) else {
            return false;
        };
        let resolve = |slot: Slot| -> Option<&rune_gpu::TextureView> {
            match slot {
                Slot::Source => Some(source),
                Slot::Primary => pool.primary_view(),
                Slot::Work => pool.work_view(),
                Slot::Aux(idx) => self.aux.get(usize::from(idx)).map(|(_, _, v)| v),
                Slot::Dest => Some(destination),
            }
        };
        let u_size = NonZeroU64::new(size_of::<EffectUniforms>() as u64);
        for (i, p) in passes.iter().enumerate() {
            let (Some(va), Some(vb), Some(vd)) = (resolve(p.a), resolve(p.b), resolve(p.dst)) else {
                return false;
            };
            let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("render effect bind"),
                layout: bind_layout,
                entries: &[
                    rune_gpu::BindGroupEntry {
                        binding: 0,
                        resource: rune_gpu::BindingResource::TextureView(va),
                    },
                    rune_gpu::BindGroupEntry {
                        binding: 1,
                        resource: rune_gpu::BindingResource::TextureView(vb),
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
                label: Some("render effect pass"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: vd,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_viewport(0.0, 0.0, p.viewport[0] as f32, p.viewport[1] as f32, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, p.viewport[0], p.viewport[1]);
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bg, &[]);
            pass.draw(0..3, 0..1);
        }
        true
    }
}

fn clip_alpha_pass(
    src: Slot,
    dst: Slot,
    size: [u32; 2],
    clip: Option<[f32; 4]>,
    alpha: f32,
) -> PlannedPass {
    let mut u = EffectUniforms::zeroed();
    u.effect_meta = [OP_CLIP_ALPHA, u32::from(clip.is_some()), 0, 0];
    u.sizes = [size[0] as f32, size[1] as f32, size[0] as f32, size[1] as f32];
    if let Some(c) = clip {
        u.params0 = c;
    }
    u.params1[0] = alpha;
    PlannedPass { a: src, b: src, dst, viewport: size, uniforms: u }
}

fn push_blur(
    passes: &mut Vec<PlannedPass>,
    input: Slot,
    size: [u32; 2],
    sigma_x: f32,
    sigma_y: f32,
    tile: TileMode,
) -> Slot {
    let plan = plan_blur(size, sigma_x, sigma_y);
    let mut cur = input;
    let mut cur_size = size;
    for &next_size in &plan.down_steps {
        let dst = cur.other_ping();
        let mut u = EffectUniforms::zeroed();
        u.effect_meta = [OP_RESAMPLE, tile.as_u32(), 0, 0];
        u.sizes = [cur_size[0] as f32, cur_size[1] as f32, next_size[0] as f32, next_size[1] as f32];
        passes.push(PlannedPass { a: cur, b: cur, dst, viewport: next_size, uniforms: u });
        cur = dst;
        cur_size = next_size;
    }
    for (op, sigma) in [(OP_BLUR_H, plan.work_sigma[0]), (OP_BLUR_V, plan.work_sigma[1])] {
        let k = BlurKernel::new(sigma, tile);
        if k.radius == 0 {
            continue;
        }
        let dst = cur.other_ping();
        let mut u = EffectUniforms::zeroed();
        u.effect_meta = [op, tile.as_u32(), k.radius as u32, 0];
        u.sizes = [cur_size[0] as f32, cur_size[1] as f32, cur_size[0] as f32, cur_size[1] as f32];
        for (idx, &w) in k.weights[..=k.radius].iter().enumerate() {
            u.taps[idx][0] = w;
        }
        passes.push(PlannedPass { a: cur, b: cur, dst, viewport: cur_size, uniforms: u });
        cur = dst;
    }
    if cur_size != size {
        let dst = cur.other_ping();
        let mut u = EffectUniforms::zeroed();
        u.effect_meta = [OP_RESAMPLE, tile.as_u32(), 0, 0];
        u.sizes = [cur_size[0] as f32, cur_size[1] as f32, size[0] as f32, size[1] as f32];
        passes.push(PlannedPass { a: cur, b: cur, dst, viewport: size, uniforms: u });
        cur = dst;
    }
    cur
}

fn finalize_dest(passes: &mut Vec<PlannedPass>, size: [u32; 2], in_place: bool) {
    if let Some(last) = passes.last_mut() {
        if !(in_place && (last.a == Slot::Source || last.b == Slot::Source)) {
            last.dst = Slot::Dest;
        } else {
            let from = last.dst;
            passes.push(clip_alpha_pass(from, Slot::Dest, size, None, 1.0));
        }
    }
}

#[inline]
fn alloc_aux(depth: &mut u8, max_aux: &mut u8) -> Option<Slot> {
    if *depth >= MAX_AUX_SLOTS {
        return None;
    }
    let idx = *depth;
    *depth += 1;
    *max_aux = (*max_aux).max(*depth);
    Some(Slot::Aux(idx))
}

fn plan_step(
    passes: &mut Vec<PlannedPass>,
    mut cur: Slot,
    size: [u32; 2],
    step: &RenderEffect,
    srgb: bool,
    aux_depth: &mut u8,
    max_aux: &mut u8,
) -> Option<Slot> {
    if step.is_noop() {
        return Some(cur);
    }
    let sz = [size[0] as f32, size[1] as f32, size[0] as f32, size[1] as f32];
    match step {
        RenderEffect::Blur { sigma_x, sigma_y, tile } => {
            Some(push_blur(passes, cur, size, *sigma_x, *sigma_y, *tile))
        }
        RenderEffect::BlurMask { style, sigma_x, sigma_y } => {
            let saved_depth = *aux_depth;
            let orig = if cur.is_preserved() {
                cur
            } else {
                let slot = alloc_aux(aux_depth, max_aux)?;
                passes.push(clip_alpha_pass(cur, slot, size, None, 1.0));
                slot
            };
            let blurred = push_blur(passes, orig, size, *sigma_x, *sigma_y, TileMode::Decal);
            let dst = blurred.other_ping();
            let mut u = EffectUniforms::zeroed();
            u.effect_meta = [OP_BLUR_MASK, style.as_u32(), 0, 0];
            u.sizes = sz;
            passes.push(PlannedPass { a: blurred, b: orig, dst, viewport: size, uniforms: u });
            *aux_depth = saved_depth;
            Some(dst)
        }
        RenderEffect::DropShadow { dx, dy, sigma_x, sigma_y, color, shadow_only } => {
            let saved_depth = *aux_depth;
            let orig = if cur.is_preserved() || *shadow_only {
                cur
            } else {
                let slot = alloc_aux(aux_depth, max_aux)?;
                passes.push(clip_alpha_pass(cur, slot, size, None, 1.0));
                slot
            };
            let blurred = push_blur(passes, orig, size, *sigma_x, *sigma_y, TileMode::Decal);
            let dst = blurred.other_ping();
            let mut u = EffectUniforms::zeroed();
            u.effect_meta = [OP_DROP_SHADOW, u32::from(*shadow_only), 0, 0];
            u.sizes = sz;
            u.params0 = [
                if dx.is_finite() { *dx } else { 0.0 },
                if dy.is_finite() { *dy } else { 0.0 },
                0.0,
                0.0,
            ];
            u.params1 = color.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
            let b_slot = if *shadow_only { blurred } else { orig };
            passes.push(PlannedPass { a: blurred, b: b_slot, dst, viewport: size, uniforms: u });
            *aux_depth = saved_depth;
            Some(dst)
        }
        RenderEffect::ColorFilter(filter) => {
            let mut flat = Vec::new();
            filter.flatten_into(&mut flat);
            for f in flat {
                let dst = cur.other_ping();
                let mut u = EffectUniforms::zeroed();
                u.sizes = sz;
                match f {
                    ColorFilterStep::Matrix(m) => {
                        let rows = m.to_rows();
                        u.effect_meta = [OP_COLOR_MATRIX, u32::from(srgb), 0, 0];
                        u.params0 = [rows[0][0], rows[0][1], rows[0][2], rows[0][3]];
                        u.params1 = [rows[1][0], rows[1][1], rows[1][2], rows[1][3]];
                        u.params2 = [rows[2][0], rows[2][1], rows[2][2], rows[2][3]];
                        u.params3 = [rows[3][0], rows[3][1], rows[3][2], rows[3][3]];
                        u.params4 = [rows[0][4], rows[1][4], rows[2][4], rows[3][4]];
                    }
                    ColorFilterStep::Blend { color, mode } => {
                        if mode.as_u8() > MAX_INLINE_WGSL_BLEND_MODE {
                            return None;
                        }
                        u.effect_meta = [OP_COLOR_BLEND, u32::from(mode.as_u8()), u32::from(srgb), 0];
                        u.params1 = color;
                    }
                }
                passes.push(PlannedPass { a: cur, b: cur, dst, viewport: size, uniforms: u });
                cur = dst;
            }
            Some(cur)
        }
        RenderEffect::Offset { dx, dy } => {
            let dst = cur.other_ping();
            let mut u = EffectUniforms::zeroed();
            u.effect_meta = [OP_OFFSET, 0, 0, 0];
            u.sizes = sz;
            u.params0 = [
                if dx.is_finite() { *dx } else { 0.0 },
                if dy.is_finite() { *dy } else { 0.0 },
                0.0,
                0.0,
            ];
            passes.push(PlannedPass { a: cur, b: cur, dst, viewport: size, uniforms: u });
            Some(dst)
        }
        RenderEffect::Compose { outer, inner } => {
            let mid = plan_step(passes, cur, size, inner, srgb, aux_depth, max_aux)?;
            plan_step(passes, mid, size, outer, srgb, aux_depth, max_aux)
        }
        RenderEffect::Blend { dst, src, mode } => {
            if mode.as_u8() > MAX_INLINE_WGSL_BLEND_MODE {
                return None;
            }
            let saved_depth = *aux_depth;
            let saved_in = if cur.is_preserved() {
                cur
            } else {
                let slot = alloc_aux(aux_depth, max_aux)?;
                passes.push(clip_alpha_pass(cur, slot, size, None, 1.0));
                slot
            };
            let dst_out = plan_chain_inner(passes, saved_in, size, dst, srgb, aux_depth, max_aux)?;
            let saved_dst = if dst_out.is_preserved() {
                dst_out
            } else {
                let slot = alloc_aux(aux_depth, max_aux)?;
                passes.push(clip_alpha_pass(dst_out, slot, size, None, 1.0));
                slot
            };
            let src_out = plan_chain_inner(passes, saved_in, size, src, srgb, aux_depth, max_aux)?;
            let out = src_out.other_ping();
            let mut u = EffectUniforms::zeroed();
            u.effect_meta = [OP_BLEND_IMAGES, u32::from(mode.as_u8()), 0, 0];
            u.sizes = sz;
            passes.push(PlannedPass { a: src_out, b: saved_dst, dst: out, viewport: size, uniforms: u });
            *aux_depth = saved_depth;
            Some(out)
        }
    }
}

fn plan_chain_inner(
    passes: &mut Vec<PlannedPass>,
    mut cur: Slot,
    size: [u32; 2],
    chain: &RenderEffectChain,
    srgb: bool,
    aux_depth: &mut u8,
    max_aux: &mut u8,
) -> Option<Slot> {
    for step in &chain.steps {
        cur = plan_step(passes, cur, size, step, srgb, aux_depth, max_aux)?;
    }
    let alpha = if chain.alpha.is_finite() { chain.alpha.clamp(0.0, 1.0) } else { 0.0 };
    if chain.clip_rect.is_some() || alpha < 1.0 {
        let dst = cur.other_ping();
        passes.push(clip_alpha_pass(cur, dst, size, chain.clip_rect, alpha));
        cur = dst;
    }
    Some(cur)
}

fn plan_chain(
    size: [u32; 2],
    chain: &RenderEffectChain,
    srgb: bool,
    in_place: bool,
) -> Option<(Vec<PlannedPass>, u8)> {
    let mut passes = Vec::new();
    let mut aux_depth = 0u8;
    let mut max_aux = 0u8;
    let cur = plan_chain_inner(&mut passes, Slot::Source, size, chain, srgb, &mut aux_depth, &mut max_aux)?;
    if passes.is_empty() && !in_place {
        let dst = cur.other_ping();
        passes.push(clip_alpha_pass(cur, dst, size, None, 1.0));
    }
    Some((passes, max_aux))
}
