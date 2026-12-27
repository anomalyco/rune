//! Lazy runtime-WGSL GPU composite pipeline for backdrop-reading [`BlendMode`]s (`Difference`,
//! `Overlay`, `ColorDodge`, `ColorBurn`, `HardLight`, `SoftLight`, `Hue`, `Saturation`, `Color`,
//! and `Luminosity`) on plain, untransformed isolated layers.
//!
//! Kept separate from the uber shader and `layers::affine::WGSL` (following `layers::filter`) so
//! precompiled `.dxbc`, `.spv`, and `.metallib` archives stay untouched. When a pass cannot split,
//! runtime WGSL compilation is unavailable, or a layer uses a specialized composite path, callers
//! fall back to the fixed-function preset in `blend_mode_state`.

use super::*;

const WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(2) var images: texture_2d<f32>;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var backdrop: texture_2d<f32>;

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
    @location(3) @interpolate(flat) uv: vec4<f32>,
    @location(4) @interpolate(flat) clip: vec4<f32>,
    @location(5) @interpolate(flat) fade: vec4<u32>,
    @location(6) @interpolate(flat) params_x: f32,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    let p = select(i.rect.xy, i.rect.xy + i.rect.zw, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = p - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.fill = i.fill;
    o.uv = i.uv;
    o.clip = i.clip;
    o.fade = i.fade;
    o.params_x = i.params.x;
    return o;
}

fn diff_hole_alpha(p: vec2<f32>, h: vec4<f32>) -> f32 {
    if (h.w <= 0.0) {
        return 1.0;
    }
    return clamp((length(p - h.xy) - (h.z + h.w) * 0.5) / max(h.w - h.z, 1.0) + 0.5, 0.0, 1.0);
}

fn load_src(i: Out) -> vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    var p = screen - i.rect.xy;
    let scaled = i.uv.z > 0.0 && i.uv.w > 0.0 && i.rect.z > 0.0 && i.rect.w > 0.0;
    let span = select(i.rect.zw, i.uv.zw, scaled);
    if (scaled) {
        p = p * span / i.rect.zw;
    }
    let src_dims = vec2<i32>(textureDimensions(images, 0));
    let t = vec2<i32>(floor(p));
    if (any(t < vec2<i32>(0)) || any(t >= min(src_dims, vec2<i32>(ceil(span))))) {
        return vec4<f32>(0.0);
    }
    let cov = i.fill.a * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * diff_hole_alpha(screen, i.radii);
    return textureLoad(images, t, 0) * cov;
}

fn load_dst(i: Out) -> vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let bd_dims = vec2<i32>(textureDimensions(backdrop, 0));
    let bd_coord = clamp(vec2<i32>(floor(screen)), vec2<i32>(0), max(bd_dims - vec2<i32>(1), vec2<i32>(0)));
    return textureLoad(backdrop, bd_coord, 0);
}

fn overlay_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    var b: f32;
    if (2.0 * d <= da) {
        b = 2.0 * s * d;
    } else {
        b = sa * da - 2.0 * (da - d) * (sa - s);
    }
    return b + s * (1.0 - da) + d * (1.0 - sa);
}

fn color_dodge_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (d <= 0.0) {
        return s * (1.0 - da);
    }
    if (s >= sa) {
        return sa * da + s * (1.0 - da) + d * (1.0 - sa);
    }
    let delta = min(d * sa / (sa - s), da);
    return delta * sa + s * (1.0 - da) + d * (1.0 - sa);
}

fn color_burn_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (d >= da) {
        return sa * da + s * (1.0 - da) + d * (1.0 - sa);
    }
    if (s <= 0.0) {
        return d * (1.0 - sa);
    }
    let delta = da - min((da - d) * sa / s, da);
    return delta * sa + s * (1.0 - da) + d * (1.0 - sa);
}

fn soft_light_ch(s: f32, sa: f32, d: f32, da: f32) -> f32 {
    if (da <= 0.0) {
        return s;
    }
    let cd = max(d / da, 0.0);
    var b: f32;
    if (2.0 * s <= sa) {
        b = d * (2.0 * s + (sa - 2.0 * s) * cd);
    } else {
        var gv: f32;
        if (cd <= 0.25) {
            gv = ((16.0 * cd - 12.0) * cd + 4.0) * cd;
        } else {
            gv = sqrt(cd);
        }
        b = sa * d + (2.0 * s - sa) * da * (gv - cd);
    }
    return b + s * (1.0 - da) + d * (1.0 - sa);
}

fn hsl_lum(c: vec3<f32>) -> f32 {
    return dot(c, vec3<f32>(0.3, 0.59, 0.11));
}

fn hsl_sat(c: vec3<f32>) -> f32 {
    return max(max(c.r, c.g), c.b) - min(min(c.r, c.g), c.b);
}

fn hsl_set_sat(c: vec3<f32>, sat: f32) -> vec3<f32> {
    let mn = min(min(c.r, c.g), c.b);
    let mx = max(max(c.r, c.g), c.b);
    let delta = mx - mn;
    if (delta > 0.0) {
        return (c - vec3<f32>(mn)) * (sat / delta);
    }
    return vec3<f32>(0.0);
}

fn hsl_clip_color(c_in: vec3<f32>, alpha: f32) -> vec3<f32> {
    var c = c_in;
    let l = hsl_lum(c);
    let mn = min(min(c.r, c.g), c.b);
    let mx = max(max(c.r, c.g), c.b);
    if (mn < 0.0 && l > mn) {
        c = vec3<f32>(l) + (c - vec3<f32>(l)) * (l / (l - mn));
    }
    if (mx > alpha && mx > l) {
        c = vec3<f32>(l) + (c - vec3<f32>(l)) * ((alpha - l) / (mx - l));
    }
    return c;
}

fn finish_hsl(base: vec3<f32>, lum_src: vec3<f32>, src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    let shift = hsl_lum(lum_src) - hsl_lum(base);
    let r = hsl_clip_color(base + vec3<f32>(shift), src.a * dst.a);
    let rgb = r + dst.rgb * (1.0 - src.a) + src.rgb * (1.0 - dst.a);
    return vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a));
}

fn finish_blend(i: Out, out_c: vec4<f32>) -> vec4<f32> {
    if (dither_target_on(g.pad.y, projection.z)) {
        let layer_flags = u32(max(i.params_x, 0.0) + 0.5);
        let screen = i.pos.xy + projection.xy;
        return dither_layer(out_c, layer_flags, screen - i.rect.xy, g.flags.x > 0.5);
    }
    return out_c;
}

@fragment
fn fs_difference(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = src.rgb + dst.rgb - 2.0 * min(src.rgb * dst.a, dst.rgb * src.a);
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_overlay(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = vec3<f32>(
        overlay_ch(src.r, src.a, dst.r, dst.a),
        overlay_ch(src.g, src.a, dst.g, dst.a),
        overlay_ch(src.b, src.a, dst.b, dst.a),
    );
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_color_dodge(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = vec3<f32>(
        color_dodge_ch(src.r, src.a, dst.r, dst.a),
        color_dodge_ch(src.g, src.a, dst.g, dst.a),
        color_dodge_ch(src.b, src.a, dst.b, dst.a),
    );
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_color_burn(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = vec3<f32>(
        color_burn_ch(src.r, src.a, dst.r, dst.a),
        color_burn_ch(src.g, src.a, dst.g, dst.a),
        color_burn_ch(src.b, src.a, dst.b, dst.a),
    );
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_hard_light(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = vec3<f32>(
        overlay_ch(dst.r, dst.a, src.r, src.a),
        overlay_ch(dst.g, dst.a, src.g, src.a),
        overlay_ch(dst.b, dst.a, src.b, src.a),
    );
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_soft_light(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let rgb = vec3<f32>(
        soft_light_ch(src.r, src.a, dst.r, dst.a),
        soft_light_ch(src.g, src.a, dst.g, dst.a),
        soft_light_ch(src.b, src.a, dst.b, dst.a),
    );
    return finish_blend(i, vec4<f32>(rgb, src.a + dst.a * (1.0 - src.a)));
}

@fragment
fn fs_hue(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let sda = src.rgb * dst.a;
    let dsa = dst.rgb * src.a;
    return finish_blend(i, finish_hsl(hsl_set_sat(sda, hsl_sat(dsa)), dsa, src, dst));
}

@fragment
fn fs_saturation(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    let sda = src.rgb * dst.a;
    let dsa = dst.rgb * src.a;
    return finish_blend(i, finish_hsl(hsl_set_sat(dsa, hsl_sat(sda)), dsa, src, dst));
}

@fragment
fn fs_color(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    return finish_blend(i, finish_hsl(src.rgb * dst.a, dst.rgb * src.a, src, dst));
}

@fragment
fn fs_luminosity(i: Out) -> @location(0) vec4<f32> {
    let src = load_src(i);
    if (src.a <= 0.0 && all(src.rgb == vec3<f32>(0.0))) { discard; }
    let dst = load_dst(i);
    return finish_blend(i, finish_hsl(dst.rgb * src.a, src.rgb * dst.a, src, dst));
}
"#;

#[inline]
fn fragment_entry(mode: BlendMode) -> Option<&'static str> {
    match mode {
        BlendMode::Difference => Some("fs_difference"),
        BlendMode::Overlay => Some("fs_overlay"),
        BlendMode::ColorDodge => Some("fs_color_dodge"),
        BlendMode::ColorBurn => Some("fs_color_burn"),
        BlendMode::HardLight => Some("fs_hard_light"),
        BlendMode::SoftLight => Some("fs_soft_light"),
        BlendMode::Hue => Some("fs_hue"),
        BlendMode::Saturation => Some("fs_saturation"),
        BlendMode::Color => Some("fs_color"),
        BlendMode::Luminosity => Some("fs_luminosity"),
        _ => None,
    }
}

/// Lazily compiled per-`(format, mode)` programmable blend composite pipelines and per-frame
/// backdrop `BindGroup`s.
pub struct DifferencePipelines {
    bd_layout: Option<rune_gpu::BindGroupLayout>,
    layout: Option<rune_gpu::PipelineLayout>,
    shader: Option<crate::dxbc::Shaders>,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    bindings: Vec<(rune_gpu::TextureFormat, rune_gpu::BindGroup)>,
    unavailable: bool,
}

impl DifferencePipelines {
    pub fn new(device: &rune_gpu::Device, bind_layout: &rune_gpu::BindGroupLayout) -> Self {
        let bd_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blend bind layout"),
            entries: &[rune_gpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: rune_gpu::ShaderStages::FRAGMENT,
                ty: rune_gpu::BindingType::Texture {
                    sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                    view_dimension: rune_gpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("backdrop blend layer composite"),
            bind_group_layouts: &[Some(bind_layout), Some(&bd_layout)],
            immediate_size: 0,
        });
        Self {
            bd_layout: Some(bd_layout),
            layout: Some(layout),
            shader: None,
            entries: Vec::new(),
            bindings: Vec::new(),
            unavailable: false,
        }
    }

    #[inline]
    pub fn drop_shader_module(&mut self) {
        self.shader = None;
    }

    #[inline]
    pub fn clear_bindings(&mut self) {
        self.bindings.clear();
    }

    fn ensure(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
        mode: BlendMode,
    ) -> bool {
        if self.unavailable {
            return false;
        }
        let Some(entry) = fragment_entry(mode) else {
            return false;
        };
        if self.entries.iter().any(|(f, m, _)| *f == format && *m == mode) {
            return true;
        }
        if self.shader.is_none() && !super::filter::can_compile_runtime_wgsl(device) {
            self.unavailable = true;
            return false;
        }
        let Some(layout) = self.layout.as_ref() else {
            self.unavailable = true;
            return false;
        };
        let pipeline_cache = super::super::pipelines::cache::borrow_pipeline_cache(device);
        let built = crate::shader_check::checked_sync(device, || {
            let shaders = match &self.shader {
                Some(existing) => existing.clone(),
                None => {
                    let wgsl = [crate::CLIP_WGSL, "\n", WGSL].concat();
                    crate::dxbc::Shaders::from_flat_wgsl(
                        device,
                        Some("backdrop blend layer composite"),
                        &wgsl,
                    )
                }
            };
            let pipeline = shaders.create_render_pipeline(
                device,
                &crate::dxbc::RenderPipelineSpec {
                    label: Some("backdrop blend layer composite"),
                    layout: Some(layout),
                    vertex_entry: Some("vs"),
                    vertex_buffers: &[Some(super::super::metallib::uber_vertex_layout())],
                    primitive: super::super::metallib::uber_primitive(),
                    fragment_entry: Some(entry),
                    fragment_constants: &[],
                    targets: &[Some(rune_gpu::ColorTargetState {
                        format,
                        blend: None,
                        write_mask: rune_gpu::ColorWrites::ALL,
                    })],
                    cache: pipeline_cache.as_deref(),
                },
            );
            (shaders, pipeline)
        });
        match built {
            Ok((shaders, pipeline)) => {
                if self.shader.is_none() {
                    self.shader = Some(shaders);
                }
                self.entries.push((format, mode, pipeline));
                true
            }
            Err(_) => {
                self.unavailable = true;
                self.shader = None;
                false
            }
        }
    }

    #[inline]
    fn pipeline(
        &self,
        format: rune_gpu::TextureFormat,
        mode: BlendMode,
    ) -> Option<&rune_gpu::RenderPipeline> {
        self.entries
            .iter()
            .find(|(f, m, _)| *f == format && *m == mode)
            .map(|(_, _, p)| p)
    }

    #[inline]
    fn binding(&self, format: rune_gpu::TextureFormat) -> Option<&rune_gpu::BindGroup> {
        self.bindings.iter().find(|(f, _)| *f == format).map(|(_, b)| b)
    }
}

#[inline]
fn is_plain_backdrop_layer(fx: &Layers, idx: usize, l: &plan::Layer) -> bool {
    l.blend_mode.reads_backdrop()
        && l.turn.is_none()
        && l.drop_shadow.is_none()
        && l.motion_blur.is_none()
        && l.mask.is_none()
        && !l.uses_filtered_composite()
        && matches!(
            fx.planner.dispositions.get(idx),
            Some(Disposition::Render { .. } | Disposition::Cached { .. })
        )
}

/// Returns `(main_used, layer_used)` for visible plain layers whose [`BlendMode`] reads the
/// backdrop.
pub(super) fn backdrop_usage(r: &Renderer) -> (bool, bool) {
    let Some(fx) = r.layers.fx.layers_ref() else {
        return (false, false);
    };
    let (mut main_used, mut layer_used) = (false, false);
    for (idx, l) in fx.plan.iter().enumerate() {
        if !is_plain_backdrop_layer(fx, idx, l) {
            continue;
        }
        let mut cur = l.parent;
        let mut in_layer = false;
        while let Some(p) = cur {
            if matches!(fx.planner.dispositions.get(p), Some(Disposition::Render { .. })) {
                in_layer = true;
                break;
            }
            cur = fx.plan.get(p).and_then(|pl| pl.parent);
        }
        if in_layer {
            layer_used = true;
        } else {
            main_used = true;
        }
        if main_used && layer_used {
            break;
        }
    }
    (main_used, layer_used)
}

#[inline]
pub(super) fn has_backdrop_blend(r: &Renderer) -> bool {
    let (m, l) = backdrop_usage(r);
    m || l
}

/// Ensures `DifferencePipelines` for active backdrop-reading modes and refreshes per-format
/// backdrop `BindGroup`s after `prepare_backdrops` finishes pooling/evicting `r.backdrops`.
pub(super) fn sync_after_prepare(r: &mut Renderer, device: &rune_gpu::Device, active: bool) {
    const _: () = assert!(BlendMode::COUNT <= 32);
    if !active {
        if let Some(d) = r.layers.fx.layers_mut().and_then(|fx| fx.difference.as_mut()) {
            d.clear_bindings();
        }
        return;
    }
    let (bind_layout, backdrops, layers) = (&r.bind_layout, &r.backdrops, &mut r.layers);
    let Some(fx) = layers.fx.layers_mut() else {
        return;
    };
    let mut mode_bits = 0u32;
    for (idx, l) in fx.plan.iter().enumerate() {
        if is_plain_backdrop_layer(fx, idx, l) {
            mode_bits |= 1u32 << l.blend_mode.as_u8();
        }
    }
    let diff = fx
        .difference
        .get_or_insert_with(|| DifferencePipelines::new(device, bind_layout));
    diff.bindings.clear();
    if diff.unavailable || mode_bits == 0 {
        return;
    }
    for bd in backdrops {
        if bd.origin != [0, 0] {
            continue;
        }
        let mut any_ready = false;
        for mode in BlendMode::ALL {
            if (mode_bits & (1u32 << mode.as_u8())) != 0 && diff.ensure(device, bd.format, mode) {
                any_ready = true;
            }
        }
        if !any_ready {
            continue;
        }
        if let Some(bd_layout) = diff.bd_layout.as_ref() {
            let bg = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
                label: Some("backdrop blend texture"),
                layout: bd_layout,
                entries: &[rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: rune_gpu::BindingResource::TextureView(&bd.view),
                }],
            });
            diff.bindings.push((bd.format, bg));
        }
    }
}

/// Splits `pass` to copy `rect` of the active target into the pooled backdrop and draws the layer
/// with exact W3C/Skia premultiplied programmable blending. Returns `false` if the caller should
/// fall back to the fixed-function pipeline.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_draw(
    renderer: &Renderer,
    fx: &Layers,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    mode: BlendMode,
    target: Option<usize>,
    rect: [f32; 4],
    t: &Target,
) -> bool {
    let Some(diff) = fx.difference.as_ref() else { return false };
    let Some(pipeline) = diff.pipeline(format, mode) else { return false };
    let Some(bd_bg) = diff.binding(format) else { return false };
    let Some(quad) = fx.slabs.quad_slice(t.slab_slot.index()) else { return false };
    if !renderer.backdrops.iter().any(|b| b.format == format && b.origin == [0, 0]) {
        return false;
    }
    let (origin, size) = renderer.target_frame(target);
    let copy = [rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]];
    if pass
        .split_raw(renderer, format, origin, size, target.is_some(), Some(&[copy]), |_, _| {})
        .is_none()
    {
        return false;
    }
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, &t.composite, &[]);
    pass.set_bind_group(1, bd_bg, &[]);
    pass.set_vertex_buffer(0, quad);
    renderer.frame_draw_counters.add_draws(1);
    pass.draw(0..4, 0..1);
    true
}
