//! Lazy GPU composite pipeline for general 2×3 affine isolated layers (`Instance::affine`,
//! `El::scale_xy`, `El::skew_xy`, `El::transform_matrix`).
//!
//! Pure rotations (`El::rotate` alone) stay on the uber shader's `Instance::turned` path so the
//! precompiled Metal `.metallib` and DX12 `.dxbc` uber blobs remain untouched and fresh.
use rune_alloc::SmallBuf;

use super::plan::Planned;
#[cfg(not(target_arch = "wasm32"))]
use crate::effect_warm::hooks::EffectWarmHooks2FxExt as _;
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
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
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
        // Invert the 3x3 homography per pixel from `screen` instead of interpolating a varying
        // across vertices with differing `w` (avoids torn vertical stripes on Tegra X1 Vulkan).
        let ab = vec2<f32>(i.border.x - screen.x * i.fill.x, i.border.y - screen.x * i.fill.y);
        let cd = vec2<f32>(i.border.z - screen.y * i.fill.x, i.border.w - screen.y * i.fill.y);
        let e = vec2<f32>(screen.x * i.fill.z - i.uv.x, screen.y * i.fill.z - i.uv.y);
        let det = ab.x * cd.y - ab.y * cd.x;
        let norm_sq = dot(ab, ab) + dot(cd, cd);
        if (abs(det) <= 1e-12 * max(norm_sq, 1.0)) {
            discard;
        }
        p = vec2<f32>(cd.y * e.x - ab.y * e.y, ab.x * e.y - cd.x * e.x) / det - i.rect.xy;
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
    let layer_flags = u32(max(i.params.x, 0.0) + 0.5);
    let additive = (layer_flags & 1u) != 0u;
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
    let out_c = color * i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * affine_hole_alpha(screen, i.radii);
    if (dither_target_on(g.pad.y, projection.z)) {
        return dither_layer(out_c, layer_flags, screen - i.rect.xy, g.flags.x > 0.5);
    }
    return out_c;
}
"#;
/// Affine layer composite shader body (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const WGSL: &str = crate::fx_wgsl::AFFINE;

/// Complete WGSL source (`clip.wgsl` + [`WGSL`]) compiled for affine layer composites.
pub fn source() -> String {
    crate::fx_wgsl::clip_with(WGSL)
}

/// Compiles the affine layer composite pipeline directly from WGSL (bypassing DXBC), for
/// `regen_dxbc` and `dxbc_tests`.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("affine layer composite"),
        bind_group_layouts: &[Some(bind_layout)],
        immediate_size: 0,
    });
    let wgsl = source();
    let shaders = crate::dxbc::Shaders::from_effect_wgsl(device, Some("affine layer composite"), &wgsl);
    let _ = shaders.create_render_pipeline(
        device,
        &crate::dxbc::RenderPipelineSpec {
            label: Some("affine layer composite"),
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

/// Lazily compiled per-`(format, blend)` composite pipelines for general 2×3 affine layers.
pub struct AffinePipelines {
    uber_key: crate::pipelines::cache::UberKey,
    layout: rune_gpu::PipelineLayout,
    shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    last_built_precompiled: bool,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
}

impl AffinePipelines {
    pub fn new(
        device: &rune_gpu::Device,
        bind_layout: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
    ) -> Self {
        rune_gpu::register_effects_metallib();
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("affine layer composite"),
            bind_group_layouts: &[Some(bind_layout)],
            immediate_size: 0,
        });
        Self {
            uber_key,
            layout,
            shader: None,
            #[cfg(target_os = "windows")]
            shaders_precompiled: false,
            #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
            last_built_precompiled: false,
            entries: Vec::new(),
        }
    }

    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    pub fn used_precompiled_dxbc(&self) -> bool {
        self.last_built_precompiled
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

    fn ensure_shaders(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.shader.is_some() {
            return;
        }
        let wgsl = source();
        #[cfg(target_os = "windows")]
        let precompiled = if format != rune_gpu::TextureFormat::Rgba8Snorm
            && matches!(self.uber_key, crate::pipelines::cache::UberKey::Windfoil { precompiled: true })
        {
            crate::dxbc::affine(device, &wgsl)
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
            crate::dxbc::Shaders::from_effect_wgsl(device, Some("affine layer composite"), &wgsl)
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
                    label: Some("affine layer composite"),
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
            let shaders = self.shader.as_ref().expect("affine shaders ensured");
            if let Some(pipeline) = crate::dxbc::checked(
                device,
                "affine layer composite",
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
                Some("affine layer composite"),
                &wgsl,
            ));
            self.shaders_precompiled = false;
        }
        #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
        {
            self.last_built_precompiled = false;
        }
        let pipeline = make(self.shader.as_ref().expect("affine shaders ensured"));
        super::super::pipelines::cache::note_pipeline_compiled(device);
        self.entries.push((format, blend, pipeline));
    }

    pub fn ensure_for_format(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        // `Normal` plus each distinct mode already cached; stays inline up to 16 modes.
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
    pub fn get(&self, format: rune_gpu::TextureFormat, blend: BlendMode) -> Option<&rune_gpu::RenderPipeline> {
        self.entries.iter().find(|(f, b, _)| *f == format && *b == blend).map(|(_, _, p)| p)
    }
}

impl LayersAffineFxExt for crate::Renderer {
    /// Ensures the lazy affine layer composite pipeline exists for every active target format when
    /// the current frame contains at least one visible non-rotation affine layer.
    fn ensure_affine_layer_pipelines(&mut self, device: &rune_gpu::Device, plus_lighter: bool) {
        let mut modes: SmallBuf<BlendMode, 16> = SmallBuf::new();
        let mut has_affine = false;
        let Some(fx) = self.layers.fx.layers_ref() else {
            return;
        };
        for l in &fx.plan {
            if l.planned != Planned::Hidden
                && !l.uses_filtered_composite()
                && matches!(l.turn, Some(LayerTransform::Affine(_) | LayerTransform::Perspective(_)))
            {
                has_affine = true;
                if !modes.iter().any(|seen| *seen == l.blend_mode) {
                    modes.push(l.blend_mode);
                }
            }
        }
        if !has_affine {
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
        let need_warmed = fx.affine.is_none();
        #[cfg(not(target_arch = "wasm32"))]
        let warmed = if need_warmed { self.harvest_warmed_affine() } else { None };
        #[cfg(target_arch = "wasm32")]
        let warmed: Option<AffinePipelines> = { let _ = need_warmed; None };
        let cache = self.layers.fx.layers_or_init().affine.get_or_insert_with(|| {
            warmed.unwrap_or_else(|| AffinePipelines::new(device, &self.bind_layout, self.uber_key))
        });
        for &mode in &modes {
            cache.ensure(device, main_fmt, mode);
            cache.ensure(device, layer_fmt, mode);
            for fmt in self.layers.explicit_formats.iter().copied().chain(self.extra.iter().map(|&(f, _)| f)) {
                cache.ensure(device, fmt, mode);
            }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersAffineFxExt {
    fn ensure_affine_layer_pipelines(&mut self, p0: &rune_gpu::Device, p1: bool);
}
