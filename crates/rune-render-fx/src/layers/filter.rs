//! Lazy filtered affine/perspective composite pipeline and mipmap helpers for
//! `El::layer_filter` (`LayerFilter::{Linear, Nearest, Sharp}`) and opt-in `El::layer_mips`.
//!
//! Kept separate from `layers::affine::WGSL` and the uber shader so all precompiled `.dxbc`,
//! `.spv`, and `.metallib` archives remain untouched, and compiled strictly on demand only when a
//! visible layer requests a non-default filter or mip chain.

use std::sync::Mutex;

use rune_alloc::SmallBuf;

use super::plan::Planned;
use super::*;

/// Fragment + vertex shader body appended to `clip.wgsl` (`crate::CLIP_WGSL`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber and affine shaders:
/// - `params.w == 3.0`: row-major 2×3 affine `border = [a, b, c, d]`, `uv.xy = [tx, ty]`
///   (pure rotations and un-transformed filtered layers are converted to 2×3 affine in
///   `write_layer_quad`).
/// - `params.w == 5.0`: row-major 3×3 homography `border = [h00, h01, h10, h11]`,
///   `uv.xy = [h02, h12]`, `fill.xyz = [h20, h21, h22]`.
/// - `uv.zw = [content_w, content_h]` (optional resized cached layer extent; zero when 1:1).
/// - `fill.a` carries layer opacity.
/// - `params.x` packs layer flags as an exact integer:
///   bit 0 = `Blend::PlusLighter` source clamp,
///   bits 9..=10 = `LayerFilter` (`0 = Linear`, `1 = Nearest`, `2 = Sharp`),
///   bit 11 (`2048`) = target carries generated mips (`mip_level_count > 1`).
/// - `radii` carries an optional `El::cutout_circle` hole `[cx, cy, r_in, r_out]`.
pub(crate) const FILTERED_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(0) @binding(4) var image_sampler: sampler;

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
    @location(3) @interpolate(flat) border: vec4<f32>,
    @location(4) @interpolate(flat) params: vec4<f32>,
    @location(5) @interpolate(flat) uv: vec4<f32>,
    @location(6) @interpolate(flat) clip: vec4<f32>,
    @location(7) @interpolate(flat) fade: vec4<u32>,
    @location(8) local_p: vec2<f32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let lo = i.rect.xy - vec2<f32>(1.0);
    let hi = i.rect.xy + i.rect.zw + vec2<f32>(1.0);
    let p = select(lo, hi, corner > vec2<f32>(0.5));
    let is_persp = i.params.w == 5.0;
    let sx = i.border.x * p.x + i.border.y * p.y + i.uv.x;
    let sy = i.border.z * p.x + i.border.w * p.y + i.uv.y;
    let w = select(1.0, i.fill.x * p.x + i.fill.y * p.y + i.fill.z, is_persp);
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local_x = sx - projection.x * w;
    let local_y = sy - projection.y * w;
    var o: Out;
    o.pos = vec4<f32>(local_x / size_px.x * 2.0 - w, w - local_y / size_px.y * 2.0, 0.0, w);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.border = i.border;
    o.params = i.params;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    o.local_p = p - i.rect.xy;
    return o;
}

fn filtered_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn filtered_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) { return vec4<f32>(0.0); }
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

fn filtered_bilinear(p: vec2<f32>, span: vec2<f32>, fw: vec2<f32>, sharp: bool, additive: bool) -> vec4<f32> {
    let local = p - vec2<f32>(0.5);
    let base = floor(local);
    let frac_p = local - base;
    let sharp_f = clamp(
        (frac_p - vec2<f32>(0.5)) / clamp(fw, vec2<f32>(1e-5), vec2<f32>(1.0)) + vec2<f32>(0.5),
        vec2<f32>(0.0),
        vec2<f32>(1.0),
    );
    let f = select(frac_p, sharp_f, sharp);
    let t0 = vec2<i32>(base);
    return mix(
        mix(filtered_texel(t0, span, additive), filtered_texel(t0 + vec2<i32>(1, 0), span, additive), f.x),
        mix(filtered_texel(t0 + vec2<i32>(0, 1), span, additive), filtered_texel(t0 + vec2<i32>(1, 1), span, additive), f.x),
        f.y,
    );
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let is_persp = i.params.w == 5.0;
    let a = i.border.x;
    let b = i.border.y;
    let c = i.border.z;
    let d = i.border.w;
    let det = a * d - b * c;
    let norm_sq = a * a + b * b + c * c + d * d;
    let singular = !is_persp && abs(det) <= 1e-12 * max(norm_sq, 1.0);
    let behind = is_persp && i.pos.w <= 1e-6;
    let safe_det = select(det, 1.0, singular);
    let q = screen - i.uv.xy;
    let aff_p = vec2<f32>(d * q.x - b * q.y, -c * q.x + a * q.y) / safe_det - i.rect.xy;
    let p_raw = select(aff_p, i.local_p, is_persp);
    let scaled = i.uv.z > 0.0 && i.uv.w > 0.0 && i.rect.z > 0.0 && i.rect.w > 0.0;
    let span = select(i.rect.zw, i.uv.zw, scaled);
    let safe_rw = select(vec2<f32>(1.0), i.rect.zw, scaled);
    let p = select(p_raw, p_raw * span / safe_rw, scaled);
    // Evaluate screen-space derivatives in guaranteed uniform control flow before any discard.
    let dpx = dpdx(p);
    let dpy = dpdy(p);
    if (behind || singular || span.x <= 0.0 || span.y <= 0.0) {
        discard;
    }
    let fw = max(vec2<f32>(length(vec2<f32>(dpx.x, dpy.x)), length(vec2<f32>(dpx.y, dpy.y))), vec2<f32>(1e-5));
    let rho = max(length(dpx), length(dpy));
    let flags = u32(max(i.params.x, 0.0) + 0.5);
    let additive = (flags & 1u) != 0u;
    let filter_mode = (flags >> 9u) & 3u;
    let has_mips = (flags & 2048u) != 0u;
    var color: vec4<f32>;
    if (has_mips && rho > 1.0) {
        let dims = max(vec2<f32>(textureDimensions(images, 0)), vec2<f32>(1.0));
        let half_span = span * 0.5;
        let uv_lo = min(vec2<f32>(0.5), half_span);
        let uv_hi = max(span - vec2<f32>(0.5), half_span);
        let uv = clamp(p, uv_lo, uv_hi) / dims;
        var sampled = textureSampleGrad(images, image_sampler, uv, dpx / dims, dpy / dims);
        if (additive) {
            sampled = clamp(sampled, vec4<f32>(0.0), vec4<f32>(1.0));
        }
        let edge_lo = clamp(p / fw + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0));
        let edge_hi = clamp((span - p) / fw + vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(1.0));
        color = sampled * (edge_lo.x * edge_lo.y * edge_hi.x * edge_hi.y);
    } else if (filter_mode == 1u) {
        color = filtered_texel(vec2<i32>(floor(p)), span, additive);
    } else {
        color = filtered_bilinear(p, span, fw, filter_mode == 2u, additive);
    }
    return color * i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * filtered_hole_alpha(screen, i.radii);
}
"#;

/// Complete WGSL source (`clip.wgsl` + [`FILTERED_WGSL`]) for filtered affine layer composites.
#[inline]
pub fn filtered_source() -> String {
    [crate::CLIP_WGSL, "\n", FILTERED_WGSL].concat()
}

/// Safe `anisotropy_clamp` for a trilinear (`Linear`/`Linear`/`Linear`) layer mip sampler on
/// `backend`. Metal, DX12, and core WebGPU guarantee `>= 16×` anisotropy; Vulkan, GL/WebGL2, and
/// `Noop` stay at `1` so adapters without anisotropic filtering never fail sampler creation.
#[inline]
pub(crate) const fn mip_sampler_anisotropy(backend: rune_gpu::Backend) -> u16 {
    if matches!(
        backend,
        rune_gpu::Backend::Metal | rune_gpu::Backend::Dx12 | rune_gpu::Backend::BrowserWebGpu
    ) {
        16
    } else {
        1
    }
}

/// Returns the trilinear (optionally anisotropic) sampler descriptor used for mipped layer targets.
#[inline]
pub(crate) fn mip_sampler_descriptor(
    backend: rune_gpu::Backend,
) -> rune_gpu::SamplerDescriptor<Option<&'static str>> {
    rune_gpu::SamplerDescriptor {
        label: Some("layer trilinear mip"),
        address_mode_u: rune_gpu::AddressMode::ClampToEdge,
        address_mode_v: rune_gpu::AddressMode::ClampToEdge,
        address_mode_w: rune_gpu::AddressMode::ClampToEdge,
        mag_filter: rune_gpu::FilterMode::Linear,
        min_filter: rune_gpu::FilterMode::Linear,
        mipmap_filter: rune_gpu::MipmapFilterMode::Linear,
        anisotropy_clamp: mip_sampler_anisotropy(backend),
        ..Default::default()
    }
}

/// Creates the lazy trilinear mip sampler for `device`.
#[inline]
pub(crate) fn create_mip_sampler(device: &rune_gpu::Device) -> rune_gpu::Sampler {
    let desc = mip_sampler_descriptor(device.adapter_info().backend);
    device.create_sampler(&desc)
}

/// Builds a layer target's group-0 composite bind group, exposing the full mip chain and binding
/// `mip_sampler` when `texture` has multiple mip levels.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn composite_bind_group(
    device: &rune_gpu::Device,
    layout: &rune_gpu::BindGroupLayout,
    globals: &rune_gpu::Buffer,
    outlines: Option<&rune_gpu::Texture>,
    atlas: &rune_gpu::Texture,
    texture: &rune_gpu::Texture,
    image_sampler: &rune_gpu::Sampler,
    mip_sampler: Option<&rune_gpu::Sampler>,
    parent_proj: Option<(&rune_gpu::Buffer, u64)>,
) -> rune_gpu::BindGroup {
    if texture.mip_level_count() > 1 {
        let sampler = mip_sampler.unwrap_or(image_sampler);
        slab::bind_group_all_mips(device, layout, globals, outlines, atlas, texture, sampler, parent_proj)
    } else {
        slab::bind_group(device, layout, globals, outlines, atlas, texture, image_sampler, parent_proj)
    }
}

/// Converts a clockwise rotation about `pivot` (in device pixels) into a row-major 2×3 affine
/// matrix matching `Instance::turned` and `Instance::affine`.
#[inline]
pub(crate) fn rotate_to_affine(angle: f32, pivot: [f32; 2]) -> [f32; 6] {
    let (s, c) = f64::from(angle).sin_cos();
    let (px, py) = (f64::from(pivot[0]), f64::from(pivot[1]));
    [
        c as f32,
        (-s) as f32,
        s as f32,
        c as f32,
        (px - c * px + s * py) as f32,
        (py - s * px - c * py) as f32,
    ]
}

/// Looks up the compiled composite pipeline for a filtered or standard affine/perspective layer.
#[inline]
pub(crate) fn lookup_pipeline(
    fx: &Layers,
    format: rune_gpu::TextureFormat,
    blend_mode: BlendMode,
    filtered: bool,
) -> Option<&rune_gpu::RenderPipeline> {
    if filtered {
        fx.filtered_affine.as_ref()?.get(format, blend_mode)
    } else {
        fx.affine.as_ref()?.get(format, blend_mode)
    }
}

/// Generates mip levels `1..texture.mip_level_count()` from mip 0 using `Layers::mipmap_gen`.
pub(crate) fn generate_layer_mipmaps(
    fx: &Layers,
    encoder: &mut rune_gpu::CommandEncoder,
    texture: &rune_gpu::Texture,
) {
    if texture.mip_level_count() <= 1 {
        return;
    }
    let Some(mip_gen) = fx.mipmap_gen.as_ref() else {
        debug_assert!(false, "prepared MipmapGenerator for mipped layer target");
        return;
    };
    let mut guard = mip_gen.lock().unwrap_or_else(|e| e.into_inner());
    let res = guard.generate(encoder, texture);
    drop(guard);
    if let Err(err) = res {
        debug_assert!(false, "layer mipmap generation failed: {err:?}");
        let _ = err;
    }
}

/// Lazily compiled per-`(format, blend)` composite pipelines for filtered and mipped layers.
pub struct FilteredAffinePipelines {
    layout: rune_gpu::PipelineLayout,
    shader: Option<crate::dxbc::Shaders>,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
}

impl FilteredAffinePipelines {
    pub fn new(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout) -> Self {
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("filtered affine layer composite"),
            bind_group_layouts: &[Some(bind_layout)],
            immediate_size: 0,
        });
        Self { layout, shader: None, entries: Vec::new() }
    }

    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    fn ensure_shaders(&mut self, device: &rune_gpu::Device) {
        if self.shader.is_some() {
            return;
        }
        crate::register_wgsl_compiler();
        let wgsl = filtered_source();
        self.shader = Some(crate::dxbc::Shaders::from_flat_wgsl(
            device,
            Some("filtered affine layer composite"),
            &wgsl,
        ));
    }

    pub fn ensure(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
    ) {
        if self.entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        self.ensure_shaders(device);
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let shaders = self.shader.as_ref().expect("filtered affine shaders ensured");
        let pipeline = shaders.create_render_pipeline(
            device,
            &crate::dxbc::RenderPipelineSpec {
                label: Some("filtered affine layer composite"),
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
        );
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) {
        let mut modes: SmallBuf<BlendMode, 16> = SmallBuf::new();
        modes.push(BlendMode::Normal);
        for &(_, m, _) in &self.entries {
            if !modes.iter().any(|seen| *seen == m) {
                modes.push(m);
            }
        }
        for mode in modes {
            self.ensure(device, format, mode);
        }
    }

    #[inline]
    pub fn get(
        &self,
        format: rune_gpu::TextureFormat,
        blend: BlendMode,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }
}

impl LayersFilterFxExt for crate::Renderer {
    /// Lazily ensures the filtered affine composite pipeline, trilinear mip sampler, and
    /// `MipmapGenerator` when the current frame has visible filtered or mipped layers.
    fn ensure_filtered_layer_pipelines(&mut self, device: &rune_gpu::Device, plus_lighter: bool) {
        let mut modes: SmallBuf<BlendMode, 16> = SmallBuf::new();
        let mut has_filtered = false;
        let mut has_mips = false;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
            if l.planned == Planned::Hidden {
                continue;
            }
            if l.mips {
                has_mips = true;
            }
            if l.uses_filtered_composite() {
                has_filtered = true;
                if !modes.iter().any(|seen| *seen == l.blend_mode) {
                    modes.push(l.blend_mode);
                }
            }
        }
        if !has_filtered && !has_mips {
            return;
        }
        if has_mips {
            let fx = self.layers.fx.layers_or_init();
            if fx.mip_sampler.is_none() {
                fx.mip_sampler = Some(create_mip_sampler(device));
            }
            if fx.mipmap_gen.is_none() {
                fx.mipmap_gen = Some(Mutex::new(rune_gpu::MipmapGenerator::new(device)));
            }
        }
        if !has_filtered {
            return;
        }
        if !modes.iter().any(|seen| *seen == BlendMode::Normal) {
            modes.push(BlendMode::Normal);
        }
        if plus_lighter && !modes.iter().any(|seen| *seen == BlendMode::PlusLighter) {
            modes.push(BlendMode::PlusLighter);
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self
            .layers
            .fx
            .layers_or_init()
            .filtered_affine
            .get_or_insert_with(|| FilteredAffinePipelines::new(device, &self.bind_layout));
        for &mode in &modes {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self
                .layers
                .explicit_formats
                .iter()
                .copied()
                .chain(self.extra.iter().map(|&(f, _)| f))
            {
                cache.ensure(device, fmt, mode);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersFilterFxExt {
    fn ensure_filtered_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod tests;