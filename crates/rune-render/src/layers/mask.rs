//! Lazy GPU composite pipeline for linear-gradient alpha-masked isolated layers
//! (`El::mask_linear`, `El::mask_fade_x`, `El::mask_fade_y`).
//!
//! Runs directly on the layer's composite quad without touching `shader.wgsl` (so precompiled
//! Metal `.metallib` and DX12 `.dxbc` uber blobs remain fresh) and without allocating an extra
//! scratch texture or render pass.
use std::hash::Hasher;
use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use super::plan::Planned;
use super::*;

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying a linear-gradient
/// alpha mask (distinct from `0.0` plain, `1.0` `El::cache`, `2.0` `El::shader`, and `3.0` affine).
pub const LAYER_MASK_PARAM: f32 = 4.0;

/// Maximum `(position, alpha)` stops supported by a linear alpha mask.
pub const MAX_MASK_STOPS: usize = 16;


/// Per-layer linear-gradient alpha mask record emitted beside `Runtime::instances`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerMaskDraw {
    /// Index of the opening `Kind::Layer` marker in the frame's `Instance` stream.
    pub layer_instance: u32,
    /// Element border box `[x, y, w, h]` in window/local device pixels over which the gradient runs.
    pub box_rect: [f32; 4],
    /// CSS gradient angle in radians (`0.0` bottom-to-top, `FRAC_PI_2` left-to-right, `PI` top-to-bottom).
    pub angle: f32,
    /// Active stop count (`2..=MAX_MASK_STOPS`).
    pub stop_count: u8,
    /// Sorted `(position, alpha)` stops in `0.0..=1.0`; entries `>= stop_count` are zeroed.
    pub stops: [[f32; 2]; MAX_MASK_STOPS],
    /// Canonical bitwise hash of `box_rect`, `angle`, and active `stops`, packed into the opening
    /// `Kind::Layer` marker's `uv` so instance diffing detects any mask change immediately.
    pub state_hash: u64,
}

#[inline]
fn canon_bits(v: f32) -> u32 {
    if v == 0.0 { 0.0f32.to_bits() } else { v.to_bits() }
}

fn hash_mask_state(box_rect: [f32; 4], angle: f32, stop_count: u8, stops: &[[f32; 2]; MAX_MASK_STOPS]) -> u64 {
    let mut h = rune_motion::Fx::default();
    for v in box_rect {
        h.write_u32(canon_bits(v));
    }
    h.write_u32(canon_bits(angle));
    h.write_u8(stop_count);
    for &[t, a] in &stops[..usize::from(stop_count).min(MAX_MASK_STOPS)] {
        h.write_u32(canon_bits(t));
        h.write_u32(canon_bits(a));
    }
    h.finish()
}

impl LayerMaskDraw {
    /// Builds a normalized `LayerMaskDraw` from sorted `(position, alpha)` stops.
    pub fn new(layer_instance: u32, box_rect: [f32; 4], angle: f32, raw_stops: &[(f32, f32)]) -> Self {
        let angle = if angle.is_finite() {
            if angle == 0.0 { 0.0 } else { angle }
        } else {
            0.0
        };
        let box_rect = box_rect.map(|v| if v.is_finite() { v } else { 0.0 });
        let count = raw_stops.len().min(MAX_MASK_STOPS);
        let mut stops = [[0.0f32; 2]; MAX_MASK_STOPS];
        for (dst, &(t, a)) in stops.iter_mut().zip(raw_stops.iter().take(count)) {
            let tc = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) };
            let ac = if a.is_nan() { 0.0 } else { a.clamp(0.0, 1.0) };
            *dst = [if tc == 0.0 { 0.0 } else { tc }, if ac == 0.0 { 0.0 } else { ac }];
        }
        let stop_count = count as u8;
        let state_hash = hash_mask_state(box_rect, angle, stop_count, &stops);
        Self { layer_instance, box_rect, angle, stop_count, stops, state_hash }
    }

    /// Translates the element gradient box in device pixels (used by isolated subtree captures).
    pub fn translate(&mut self, dx: f32, dy: f32) {
        self.box_rect[0] += dx;
        self.box_rect[1] += dy;
        self.state_hash = hash_mask_state(self.box_rect, self.angle, self.stop_count, &self.stops);
    }

    /// Returns `(center, axis)` matching `El::linear_gradient`'s CSS gradient line formula:
    /// `t = 0.5 + dot(pos - center, axis)`.
    #[inline]
    pub fn center_and_axis(&self) -> ([f32; 2], [f32; 2]) {
        let [x, y, w, h] = self.box_rect;
        let (sin, cos) = self.angle.sin_cos();
        let (dx, dy) = (sin, -cos);
        let span = (dx.abs() * w.max(0.0) + dy.abs() * h.max(0.0)).max(1e-3);
        ([x + w * 0.5, y + h * 0.5], [dx / span, dy / span])
    }

    /// Packs this mask into its 160-byte GPU uniform block.
    pub fn to_uniforms(&self) -> MaskUniforms {
        let (center, axis) = self.center_and_axis();
        let mut packed = [[0.0f32; 4]; MAX_MASK_STOPS / 2];
        let count = usize::from(self.stop_count).min(MAX_MASK_STOPS);
        for (i, &[t, a]) in self.stops[..count].iter().enumerate() {
            let slot = &mut packed[i >> 1];
            if (i & 1) == 0 {
                slot[0] = t;
                slot[1] = a;
            } else {
                slot[2] = t;
                slot[3] = a;
            }
        }
        MaskUniforms {
            box_center_axis: [center[0], center[1], axis[0], axis[1]],
            mask_meta: [count as u32, 0, 0, 0],
            stops: packed,
        }
    }

    /// Evaluates the mask alpha at device-pixel coordinate `pos`, matching WGSL `eval_mask_alpha`.
    #[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
    pub fn eval_alpha(&self, pos: [f32; 2]) -> f32 {
        let count = usize::from(self.stop_count).min(MAX_MASK_STOPS);
        if count == 0 {
            return 1.0;
        }
        let first = self.stops[0];
        if count == 1 {
            return first[1].clamp(0.0, 1.0);
        }
        let (center, axis) = self.center_and_axis();
        let t = 0.5 + (pos[0] - center[0]) * axis[0] + (pos[1] - center[1]) * axis[1];
        if t < first[0] {
            return first[1].clamp(0.0, 1.0);
        }
        let last = self.stops[count - 1];
        if t >= last[0] {
            return last[1].clamp(0.0, 1.0);
        }
        let mut prev = first;
        for &next in &self.stops[1..count] {
            if t < next[0] {
                let span = next[0] - prev[0];
                let u = if span > 1e-6 { ((t - prev[0]) / span).clamp(0.0, 1.0) } else { 0.0 };
                return (prev[1] + (next[1] - prev[1]) * u).clamp(0.0, 1.0);
            }
            prev = next;
        }
        last[1].clamp(0.0, 1.0)
    }
}

/// GPU uniform block matching `MaskUniforms` in [`WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MaskUniforms {
    /// `[center_x, center_y, dx / span, dy / span]` in device pixels.
    pub box_center_axis: [f32; 4],
    /// `[stop_count, 0, 0, 0]`.
    pub mask_meta: [u32; 4],
    /// Packed `(t0, a0, t1, a1)` pairs for up to 16 stops.
    pub stops: [[f32; 4]; MAX_MASK_STOPS / 2],
}

const _: () = {
    assert!(size_of::<MaskUniforms>() == 160);
    assert!(offset_of!(MaskUniforms, box_center_axis) == 0);
    assert!(offset_of!(MaskUniforms, mask_meta) == 16);
    assert!(offset_of!(MaskUniforms, stops) == 32);
};
crate::pod::impl_pod_zeroable!(MaskUniforms {
    box_center_axis: [f32; 4], mask_meta: [u32; 4], stops: [[f32; 4]; MAX_MASK_STOPS / 2],
});

/// Vertex + fragment shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber shader; group 1 binding 0 holds the dynamic-offset
/// `MaskUniforms` block. Multiplies premultiplied RGBA uniformly by the evaluated gradient mask
/// alpha so the premultiplied invariant (`rgb <= a`) holds in both `srgb_blend == true` (sRGB
/// premultiplied) and `srgb_blend == false` (linear premultiplied) modes.
pub const WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

struct MaskUniforms {
    box_center_axis: vec4<f32>,
    mask_meta: vec4<u32>,
    stops: array<vec4<f32>, 8>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var<uniform> m: MaskUniforms;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(3) border: vec4<f32>,
    @location(4) params: vec4<f32>,
    @location(5) uv: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) fill: vec4<f32>,
    @location(3) @interpolate(flat) params: vec4<f32>,
    @location(4) @interpolate(flat) uv: vec4<f32>,
    @location(5) @interpolate(flat) clip: vec4<f32>,
    @location(6) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let lo = i.rect.xy - vec2<f32>(1.0);
    let hi = i.rect.xy + i.rect.zw + vec2<f32>(1.0);
    let screen = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = screen - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn mask_stop(idx: u32) -> vec2<f32> {
    let v = m.stops[min(idx >> 1u, 7u)];
    return select(v.xy, v.zw, (idx & 1u) != 0u);
}

fn eval_mask_alpha(screen: vec2<f32>) -> f32 {
    let count = min(m.mask_meta.x, 16u);
    if (count == 0u) { return 1.0; }
    let first = mask_stop(0u);
    if (count == 1u) { return clamp(first.y, 0.0, 1.0); }
    let t = 0.5 + dot(screen - m.box_center_axis.xy, m.box_center_axis.zw);
    if (t < first.x) { return clamp(first.y, 0.0, 1.0); }
    let last = mask_stop(count - 1u);
    if (t >= last.x) { return clamp(last.y, 0.0, 1.0); }
    var prev = first;
    for (var k = 1u; k < 16u; k = k + 1u) {
        if (k >= count) { break; }
        let next = mask_stop(k);
        if (t < next.x) {
            let span = next.x - prev.x;
            let u = select(0.0, clamp((t - prev.x) / span, 0.0, 1.0), span > 1e-6);
            return clamp(mix(prev.y, next.y, u), 0.0, 1.0);
        }
        prev = next;
    }
    return clamp(last.y, 0.0, 1.0);
}

fn mask_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn mask_layer_load(t: vec2<i32>, clamp_unit: bool) -> vec4<f32> {
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let p = screen - i.rect.xy;
    if (any(p < vec2<f32>(0.0)) || any(p >= i.rect.zw)) {
        discard;
    }
    let additive = i.params.x == 1.0;
    var color: vec4<f32>;
    if (i.uv.z > 0.0) {
        let local = p * i.uv.zw / i.rect.zw - vec2<f32>(0.5);
        let hi = max(vec2<i32>(i.uv.zw) - vec2<i32>(1), vec2<i32>(0));
        let base = floor(local);
        let f = local - base;
        let t0 = clamp(vec2<i32>(base), vec2<i32>(0), hi);
        let t1 = clamp(vec2<i32>(base) + vec2<i32>(1, 1), vec2<i32>(0), hi);
        color = mix(
            mix(mask_layer_load(t0, additive), mask_layer_load(vec2<i32>(t1.x, t0.y), additive), f.x),
            mix(mask_layer_load(vec2<i32>(t0.x, t1.y), additive), mask_layer_load(t1, additive), f.x),
            f.y,
        );
    } else {
        color = mask_layer_load(vec2<i32>(floor(p)), additive);
    }
    let alpha = i.fill.a
        * eval_mask_alpha(screen)
        * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw)
        * mask_hole_alpha(screen, i.radii);
    return color * alpha;
}
"#;

/// Complete WGSL source (`clip.wgsl` + [`WGSL`]) compiled for linear-mask layer composites.
pub fn source() -> String {
    [super::super::uber_wgsl::CLIP, "\n", WGSL].concat()
}

/// Group 1 bind-group layout entries for linear-gradient alpha-masked layer compositing.
pub const fn mask_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 1] {
    [rune_gpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: NonZeroU64::new(size_of::<MaskUniforms>() as u64),
        },
        count: None,
    }]
}

/// Pipeline ABI hash for the linear-mask layer composite pass under Windfoil (group 0 Windfoil
/// bindings + group 1 `mask_bind_entries` + `uber_vertex_layout` + `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn layer_mask_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = mask_bind_entries();
    crate::metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &crate::metallib::uber_vertex_layout(),
        crate::metallib::uber_primitive(),
        0,
    )
}

/// Compiles the linear-mask layer composite pipeline directly from WGSL (bypassing DXBC), for
/// `regen_dxbc` and `dxbc_tests`.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let mask_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("linear mask bind layout"),
        entries: &mask_bind_entries(),
    });
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("linear mask layer composite"),
        bind_group_layouts: &[Some(bind_layout), Some(&mask_layout)],
        immediate_size: 0,
    });
    let wgsl = source();
    let shaders =
        crate::dxbc::Shaders::from_effect_wgsl(device, Some("linear mask layer composite"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("linear mask layer composite"),
            layout: Some(&layout),
            vertex_entry: Some("vs"),
            vertex_buffers: &[Some(super::super::metallib::uber_vertex_layout())],
            primitive: super::super::metallib::uber_primitive(),
            fragment_entry: Some("fs"),
            fragment_constants: &[],
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: Some(super::super::blend_mode_state(BlendMode::Normal)),
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
            cache: None,
        },
    );
}

fn make_uniform_slab(
    device: &rune_gpu::Device,
    mask_layout: &rune_gpu::BindGroupLayout,
    stride: u32,
    capacity: usize,
) -> (rune_staging::OwnedBuffer, rune_gpu::BindGroup) {
    let bytes = u64::from(stride) * (capacity.max(1) as u64);
    let buffer = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("linear mask uniforms"),
        size: bytes,
        usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    }));
    let bind_group = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
        label: Some("linear mask uniforms"),
        layout: mask_layout,
        entries: &[rune_gpu::BindGroupEntry {
            binding: 0,
            resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size_of::<MaskUniforms>() as u64),
            }),
        }],
    });
    (buffer, bind_group)
}

/// Lazily compiled per-`(format, blend)` composite pipelines and dynamic-offset uniform slab for
/// linear-gradient alpha-masked layers.
pub struct MaskPipelines {
    uber_key: crate::pipelines::cache::UberKey,
    layout: rune_gpu::PipelineLayout,
    mask_layout: rune_gpu::BindGroupLayout,
    shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    last_built_precompiled: bool,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: rune_staging::OwnedBuffer,
    pub bind_group: rune_gpu::BindGroup,
    upload_meta: super::descriptor::SlotMeta,
}

impl MaskPipelines {
    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn new(
        device: &rune_gpu::Device,
        bind_layout: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let mask_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("linear mask bind layout"),
            entries: &mask_bind_entries(),
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("linear mask layer composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&mask_layout)],
            immediate_size: 0,
        });
        let align = device.limits().min_uniform_buffer_offset_alignment.max(1);
        let stride = (size_of::<MaskUniforms>() as u32).next_multiple_of(align);
        let capacity = 8;
        let (uniforms, bind_group) = make_uniform_slab(device, &mask_layout, stride, capacity);
        Self {
            uber_key,
            layout,
            mask_layout,
            shader: None,
            #[cfg(target_os = "windows")]
            shaders_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            last_built_precompiled: false,
            entries: Vec::new(),
            stride,
            capacity,
            uniforms,
            bind_group,
            upload_meta: super::descriptor::SlotMeta::new(),
        }
    }

    #[inline]
    pub fn forget_descriptors(&mut self) {
        self.upload_meta.invalidate();
    }

    #[inline]
    pub fn is_confirmed_for(&self, ctx: super::descriptor::DescriptorCtx) -> bool {
        self.upload_meta.is_confirmed_for(ctx)
    }

    pub fn drop_shader_module(&mut self) {
        self.shader = None;
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = false;
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> bool {
        self.last_built_precompiled
    }

    fn ensure_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.shader.is_some() {
            return;
        }
        let wgsl = source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm
            && matches!(self.uber_key, crate::pipelines::cache::UberKey::Windfoil { precompiled: true })
        {
            crate::dxbc::layer_mask(device, &wgsl)
        } else {
            None
        };
        #[cfg(not(target_os = "windows"))]
        let (precompiled, _, _) = (None::<crate::dxbc::Shaders>, format, self.uber_key);
        #[cfg(target_os = "windows")]
        {
            self.shaders_precompiled = precompiled.is_some();
        }
        #[allow(
            clippy::unnecessary_literal_unwrap,
            reason = "off Windows there is no precompiled bytecode, so the option is a literal None"
        )]
        let shaders = precompiled.unwrap_or_else(|| {
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("linear mask layer composite"), &wgsl)
        });
        self.shader = Some(shaders);
    }

    pub fn ensure(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat, blend: BlendMode) {
        if self.entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        self.ensure_shaders(device, format);
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let make = |shaders: &crate::dxbc::Shaders| {
            shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("linear mask layer composite"),
                    layout: Some(&self.layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(super::super::metallib::uber_vertex_layout())],
                    primitive: super::super::metallib::uber_primitive(),
                    fragment_entry: Some("fs"),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: Some(super::super::blend_mode_state(blend)),
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            )
        };
        #[cfg(target_os = "windows")]
        if self.shaders_precompiled {
            let shaders = self.shader.as_ref().expect("mask shaders ensured");
            if let Some(pipeline) = crate::dxbc::checked(
                device,
                "linear mask layer composite",
                "compiling WGSL",
                || make(shaders),
            ) {
                #[cfg(any(test, feature = "test-hooks"))]
                {
                    self.last_built_precompiled = true;
                }
                super::super::pipelines::cache::note_pipeline_compiled(device);
                self.entries.push((format, blend, pipeline));
                return;
            }
            let wgsl = source();
            self.shader = Some(crate::dxbc::Shaders::from_effect_wgsl(
                device,
                Some("linear mask layer composite"),
                &wgsl,
            ));
            self.shaders_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.last_built_precompiled = false;
        }
        let pipeline = make(self.shader.as_ref().expect("mask shaders ensured"));
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        // At most `BlendMode::COUNT` distinct modes: dedup on the stack in first-seen order.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 1;
        for &(_, m, _) in &self.entries {
            if !modes[..len].contains(&m) {
                modes[len] = m;
                len += 1;
            }
        }
        for &mode in &modes[..len] {
            self.ensure(device, format, mode);
        }
    }

    fn upload(
        &mut self,
        device: &rune_gpu::Device,
        staging: &rune_staging::Staging,
        masks: &[LayerMaskDraw],
        ctx: super::descriptor::DescriptorCtx,
        commit: &mut super::descriptor::DescriptorCommit,
    ) {
        if masks.is_empty() {
            return;
        }
        if masks.len() > self.capacity {
            let new_cap = masks.len().next_power_of_two();
            let (uniforms, bind_group) = make_uniform_slab(device, &self.mask_layout, self.stride, new_cap);
            self.uniforms = uniforms;
            self.bind_group = bind_group;
            self.capacity = new_cap;
            self.upload_meta.on_new_buffer();
            self.upload_meta.reset();
        }
        for (idx, draw) in masks.iter().enumerate() {
            let u = draw.to_uniforms();
            let offset = u64::from(self.stride) * (idx as u64);
            staging.write_buffer(&self.uniforms, offset, bytemuck::bytes_of(&u));
        }
        if !ctx.device_lost {
            self.upload_meta.stage_new_value(ctx);
            self.upload_meta.record_flushed_write(ctx, commit);
        } else {
            self.upload_meta.invalidate();
        }
    }

    #[inline]
    pub fn get(&self, format: rune_gpu::TextureFormat, blend: BlendMode) -> Option<&rune_gpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }

    #[inline]
    pub fn dynamic_offset(&self, mask_idx: usize) -> u32 {
        (mask_idx as u32) * self.stride
    }
}

impl Renderer {
    /// Ensures the lazy linear-mask composite pipeline exists for every active target format when
    /// the current frame contains at least one visible masked layer.
    pub fn ensure_mask_layer_pipelines(&mut self, device: &rune_gpu::Device, plus_lighter: bool) {
        // Runs every frame with an isolated layer: dedup the (at most `BlendMode::COUNT`) modes
        // on the stack in first-seen order instead of allocating a `Vec`.
        let mut modes = [BlendMode::Normal; BlendMode::COUNT];
        let mut len = 0;
        let mut has_mask = false;
        for l in &self.layers.plan {
            if l.planned != Planned::Hidden && l.mask.is_some() {
                has_mask = true;
                if !modes[..len].contains(&l.blend_mode) {
                    modes[len] = l.blend_mode;
                    len += 1;
                }
            }
        }
        if !has_mask {
            return;
        }
        if !modes[..len].contains(&BlendMode::Normal) {
            modes[len] = BlendMode::Normal;
            len += 1;
        }
        if plus_lighter && !modes[..len].contains(&BlendMode::PlusLighter) {
            modes[len] = BlendMode::PlusLighter;
            len += 1;
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        #[cfg(not(target_arch = "wasm32"))]
        let warmed = if self.layers.mask.is_none() { self.harvest_warmed_mask() } else { None };
        #[cfg(target_arch = "wasm32")]
        let warmed: Option<MaskPipelines> = None;
        let cache = self.layers.mask.get_or_insert_with(|| {
            warmed.unwrap_or_else(|| MaskPipelines::new(device, &self.bind_layout, self.uber_key))
        });
        for &mode in &modes[..len] {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure(device, fmt, mode);
            }
        }
    }

    /// Uploads uniform blocks for this frame's pending linear-mask draws when the cache is active.
    pub fn upload_layer_masks(&mut self, device: &rune_gpu::Device, staging: &rune_staging::Staging) {
        if self.layers.mask.is_some() && self.layers.plan.iter().any(|l| l.mask.is_some()) {
            let ctx = self.descriptor_ctx(staging);
            let layers = &mut self.layers;
            if let Some(cache) = layers.mask.as_mut() {
                cache.upload(device, staging, &layers.pending_masks, ctx, &mut layers.descriptor_commit);
            }
        }
    }

    /// Composites a masked isolated layer into `pass` using `MaskPipelines`.
    pub fn draw_masked_layer(
        &self,
        pass: &mut ActivePass<'_, '_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mask_idx: usize,
    ) {
        self.draw_masked_pass(pass, format, blend, target, mask_idx);
    }

    pub(crate) fn draw_masked_pass(
        &self,
        pass: &mut rune_gpu::RenderPass<'_>,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
        target: &Target,
        mask_idx: usize,
    ) {
        let Some(cache) = self.layers.mask.as_ref() else {
            debug_assert!(false, "prepared linear mask layer composite cache");
            return;
        };
        let Some(pipeline) = cache.get(format, blend) else {
            debug_assert!(false, "prepared linear mask layer composite pipeline");
            return;
        };
        let Some(quad) = self.layers.slabs.quad_slice(target.slab_slot.index()) else {
            return;
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &target.composite, &[]);
        pass.set_bind_group(1, &cache.bind_group, &[cache.dynamic_offset(mask_idx)]);
        pass.set_vertex_buffer(0, quad);
        pass.draw(0..4, 0..1);
    }
}
