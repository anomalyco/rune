//! Lazy GPU composite pipeline for general 2×3 affine isolated layers (`Instance::affine`,
//! `El::scale_xy`, `El::skew_xy`, `El::transform_matrix`).
//!
//! Pure rotations (`El::rotate` alone) stay on the uber shader's `Instance::turned` path so the
//! precompiled Metal `.metallib` and DX12 `.dxbc` uber blobs remain untouched and fresh.
use super::plan::Planned;
use super::*;

/// Fragment + vertex shader body appended to `clip.wgsl` (`uber_wgsl::CLIP`).
///
/// Shares group 0 (`Renderer::bind_layout`, bound via `Target::composite`) and vertex buffer 0
/// (`Instance`, 128 bytes) with the uber shader:
/// - For affine (`params.w == 3.0`): `border = [a, b, c, d]`, `uv.xy = [tx, ty]`
/// - For perspective (`params.w == 5.0`): row-major 3×3 homography with
///   `border = [h00, h01, h10, h11]`, `uv.xy = [h02, h12]`, `fill.xyz = [h20, h21, h22]`
/// - `uv.zw = [content_w, content_h]` (optional resized cached layer extent; zero when 1:1)
/// - `fill.a` carries layer opacity; for affine (`params.w == 3.0`), `fill.x == 1.0` opts
///   presence-scale turns into hardware bilinear interior sampling (keeping legacy `scale_xy`,
///   skew, `transform_matrix`, and perspective on exact f32 4-tap sampling)
/// - `params.x == 1.0` marks `Blend::PlusLighter` source clamping before bilinear filtering
/// - `radii` carries an optional `El::cutout_circle` hole `[cx, cy, r_in, r_out]`
pub const WGSL: &str = r#"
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

fn affine_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) { return 1.0; }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn affine_texel(t: vec2<i32>, size: vec2<f32>, clamp_unit: bool) -> vec4<f32> {
    if (any(t < vec2<i32>(0)) || any(t >= vec2<i32>(size))) { return vec4<f32>(0.0); }
    let c = textureLoad(images, t, 0);
    return select(c, clamp(c, vec4<f32>(0.0), vec4<f32>(1.0)), clamp_unit);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    var p: vec2<f32>;
    if (i.params.w == 5.0) {
        if (i.pos.w <= 1e-6) {
            discard;
        }
        p = i.local_p;
    } else {
        let a = i.border.x;
        let b = i.border.y;
        let c = i.border.z;
        let d = i.border.w;
        let det = a * d - b * c;
        let norm_sq = a * a + b * b + c * c + d * d;
        if (abs(det) <= 1e-12 * max(norm_sq, 1.0)) {
            discard;
        }
        let q = screen - i.uv.xy;
        let inv = vec2<f32>(d * q.x - b * q.y, -c * q.x + a * q.y) / det;
        p = inv - i.rect.xy;
    }
    let scaled = i.uv.z > 0.0 && i.uv.w > 0.0 && i.rect.z > 0.0 && i.rect.w > 0.0;
    let span = select(i.rect.zw, i.uv.zw, scaled);
    if (scaled) {
        p = p * span / i.rect.zw;
    }
    let additive = i.params.x == 1.0;
    let hw_bilinear = i.params.w == 3.0 && i.fill.x == 1.0;
    var color: vec4<f32>;
    if (hw_bilinear && !additive && all(p >= vec2<f32>(0.5)) && all(p <= span - vec2<f32>(0.5))) {
        let dims = vec2<f32>(textureDimensions(images, 0));
        color = textureSampleLevel(images, image_sampler, p / dims, 0.0);
    } else {
        let local = p - vec2<f32>(0.5);
        let base = floor(local);
        let f = local - base;
        let t0 = vec2<i32>(base);
        color = mix(
            mix(affine_texel(t0, span, additive), affine_texel(t0 + vec2<i32>(1, 0), span, additive), f.x),
            mix(affine_texel(t0 + vec2<i32>(0, 1), span, additive), affine_texel(t0 + vec2<i32>(1, 1), span, additive), f.x),
            f.y,
        );
    }
    return color * i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * affine_hole_alpha(screen, i.radii);
}
"#;

/// Complete WGSL source (`clip.wgsl` + [`WGSL`]) compiled for affine layer composites.
pub fn source() -> String {
    [super::super::uber_wgsl::CLIP, "\n", WGSL].concat()
}

/// Lazily compiled per-`(format, blend)` composite pipelines for general 2×3 affine layers.
pub struct AffinePipelines {
    layout: wgpu::PipelineLayout,
    shader: Option<crate::dxbc::TrackedShader>,
    entries: Vec<(wgpu::TextureFormat, BlendMode, wgpu::RenderPipeline)>,
}

impl AffinePipelines {
    pub fn new(device: &wgpu::Device, bind_layout: &wgpu::BindGroupLayout) -> Self {
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("affine layer composite"),
            bind_group_layouts: &[Some(bind_layout)],
            immediate_size: 0,
        });
        Self { layout, shader: None, entries: Vec::new() }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_shader_module(&self) -> bool {
        self.shader.is_some()
    }

    pub fn ensure(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat, blend: BlendMode) {
        if self.entries.iter().any(|(f, b, _)| *f == format && *b == blend) {
            return;
        }
        let shader = self.shader.get_or_insert_with(|| {
            let wgsl = source();
            crate::dxbc::TrackedShader::from_wgsl(device, Some("affine layer composite"), &wgsl)
        });
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let pipeline = shader.with_module(|shader| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("affine layer composite"),
                layout: Some(&self.layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[Some(super::super::metallib::uber_vertex_layout())],
                },
                primitive: super::super::metallib::uber_primitive(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(super::super::blend_mode_state(blend)),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: pipeline_cache.as_deref(),
            })
        });
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        // `Normal` plus at most one mode per entry, so the pushes below never reallocate.
        let mut modes: Vec<BlendMode> = Vec::with_capacity(self.entries.len() + 1);
        modes.push(BlendMode::Normal);
        for &(_, m, _) in &self.entries {
            if !modes.contains(&m) {
                modes.push(m);
            }
        }
        for mode in modes {
            self.ensure(device, format, mode);
        }
    }

    #[inline]
    pub fn get(&self, format: wgpu::TextureFormat, blend: BlendMode) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }
}

impl Renderer {
    /// Ensures the lazy affine layer composite pipeline exists for every active target format when
    /// the current frame contains at least one visible non-rotation affine layer.
    pub fn ensure_affine_layer_pipelines(&mut self, device: &wgpu::Device, plus_lighter: bool) {
        let mut modes: Vec<BlendMode> = Vec::new();
        let mut has_affine = false;
        for l in &self.layers.plan {
            if l.planned != Planned::Hidden
                && matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_)))
            {
                has_affine = true;
                if !modes.contains(&l.blend_mode) {
                    modes.push(l.blend_mode);
                }
            }
        }
        if !has_affine {
            return;
        }
        if !modes.contains(&BlendMode::Normal) {
            modes.push(BlendMode::Normal);
        }
        if plus_lighter && !modes.contains(&BlendMode::PlusLighter) {
            modes.push(BlendMode::PlusLighter);
        }
        let layer_fmt = self.layer_format();
        let main_fmt = self.format;
        let cache = self.layers.affine.get_or_insert_with(|| AffinePipelines::new(device, &self.bind_layout));
        for &mode in &modes {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure(device, fmt, mode);
            }
        }
    }
}
