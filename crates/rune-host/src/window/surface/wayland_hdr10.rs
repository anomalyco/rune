//! Opt-in Wayland same-window SDR <-> HDR10 swap-chain switching (`wayland-hdr10` feature).
//!
//! Promotes a Wayland Vulkan surface to `Rgb10a2Unorm` + `SurfaceColorSpace::Bt2100Pq` when a
//! visible PQ or HLG native-surface video is drawn, composes UI and video in linear
//! `Rgba16Float` with 203 cd/m² SDR reference white and full PQ headroom, encodes to BT.2020 PQ
//! via the precompiled `rune/hdr_encode` fullscreen shader, and demotes back to SDR at the
//! current window size once the last qualifying video disappears.

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
use std::num::NonZeroU64;

/// Full PQ dynamic-range headroom relative to 203 cd/m² SDR reference white (`10_000 / 203`).
///
/// Preserves the entire SMPTE ST 2084 range while the Wayland compositor performs display mapping.
pub(crate) const HDR10_HEADROOM: f32 =
    rune_image::PQ_PEAK_NITS / rune_image::SDR_REFERENCE_WHITE_NITS;

/// Offscreen linear composition target format used while Wayland HDR10 presentation is active.
pub(crate) const COMPOSE_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgba16Float;

/// Swap-chain format requested when promoting a Wayland surface to HDR10.
pub(crate) const SWAPCHAIN_FORMAT: rune_gpu::TextureFormat = rune_gpu::TextureFormat::Rgb10a2Unorm;

/// Swap-chain color space requested when promoting a Wayland surface to HDR10.
pub(crate) const SWAPCHAIN_COLOR_SPACE: rune_gpu::SurfaceColorSpace =
    rune_gpu::SurfaceColorSpace::Bt2100Pq;

/// Explicit presentation mode phase for Wayland HDR10 switching.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Hdr10Phase {
    #[default]
    Sdr,
    Active {
        saved_srgb_blend: bool,
    },
    Unavailable,
}

/// Pure transition action decided by [`plan_transition`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hdr10Action {
    None,
    Promote,
    Demote {
        restore_srgb_blend: bool,
    },
    ClearUnavailable,
}

/// Computes the next transition from `phase` given whether a visible HDR10 video is present and
/// whether explicit `wide_color` (`Rgba16Float` extended sRGB) already owns the swap chain.
#[inline]
pub(crate) const fn plan_transition(
    phase: Hdr10Phase,
    want_hdr: bool,
    wide_color_active: bool,
) -> Hdr10Action {
    match (phase, want_hdr && !wide_color_active) {
        (Hdr10Phase::Sdr, true) => Hdr10Action::Promote,
        (Hdr10Phase::Active { saved_srgb_blend }, false) => Hdr10Action::Demote {
            restore_srgb_blend: saved_srgb_blend,
        },
        (Hdr10Phase::Unavailable, false) => Hdr10Action::ClearUnavailable,
        (Hdr10Phase::Sdr, false)
        | (Hdr10Phase::Active { .. }, true)
        | (Hdr10Phase::Unavailable, true) => Hdr10Action::None,
    }
}

/// Whether `transfer` identifies native HDR video eligible to request Wayland HDR10 output.
///
/// Plain `Transfer::Linear` floating-point surfaces do not imply HDR presentation.
#[inline]
pub(crate) const fn is_hdr10_transfer(transfer: rune_image::Transfer) -> bool {
    matches!(transfer, rune_image::Transfer::Pq | rune_image::Transfer::Hlg)
}

/// Whether a single painted surface draw has visible fitted video pixels and an HDR10 transfer.
///
/// Preloaded surfaces (`frame == None`), zero-sized frames, zero/non-finite opacity draws
/// (ignoring the Smart Invert sign bit in `opacity`), zero-sized rects, non-finite geometry, and
/// draws whose fitted video rect (cropped to `rect`, `clip`, and `viewport`, matching
/// `SurfaceRenderer::prepare`) is empty (e.g. clipped letterbox/pillarbox bars) return `false`.
#[inline]
pub(crate) fn draw_is_visible_hdr10(
    rect: [f32; 4],
    clip: [f32; 4],
    opacity: f32,
    viewport: (u32, u32),
    fit: rune_image::SurfaceFit,
    place: rune_image::SurfacePlace,
    frame: Option<(rune_image::Transfer, [u32; 2])>,
) -> bool {
    let Some((transfer, display_size)) = frame else { return false; };
    if !is_hdr10_transfer(transfer)
        || display_size[0] == 0
        || display_size[1] == 0
        || !opacity.is_finite()
        || opacity.abs() <= 0.0
        || viewport.0 == 0
        || viewport.1 == 0
        || !rect.iter().all(|v| v.is_finite())
        || !clip.iter().all(|v| v.is_finite())
        || rect[2] <= 0.0
        || rect[3] <= 0.0
    {
        return false;
    }
    let image = rune_image::place::image_rect(rect, display_size, fit, place);
    if !image.iter().all(|v| v.is_finite()) || image[2] <= 0.0 || image[3] <= 0.0 {
        return false;
    }
    let x0 = rect[0].max(image[0]).max(clip[0]).max(0.0);
    let y0 = rect[1].max(image[1]).max(clip[1]).max(0.0);
    let x1 = (rect[0] + rect[2]).min(image[0] + image[2]).min(clip[2]).min(viewport.0 as f32);
    let y1 = (rect[1] + rect[3]).min(image[1] + image[3]).min(clip[3]).min(viewport.1 as f32);
    x1 > x0 && y1 > y0
}

/// Whether `caps` advertises `Rgb10a2Unorm` paired with `SurfaceColorSpaces::BT2100_PQ`.
#[inline]
pub(crate) fn supports_hdr10_pq(caps: &rune_gpu::SurfaceCapabilities) -> bool {
    caps.formats.contains(&SWAPCHAIN_FORMAT)
        && caps.format_capabilities.iter().any(|fc| {
            fc.format == SWAPCHAIN_FORMAT
                && fc
                    .color_spaces
                    .contains(rune_gpu::SurfaceColorSpaces::BT2100_PQ)
        })
}

/// Packs the 32-byte `HdrEncodeUniforms` block for full-range BT.2020 PQ encoding with 203 cd/m²
/// SDR reference white (`[203 / 10_000, 1.0, 0.0, 0.0, 0, 0, 0, 0]`).
#[inline]
pub(crate) const fn pq_uniform_words() -> [u32; 8] {
    [
        (rune_image::SDR_REFERENCE_WHITE_NITS / rune_image::PQ_PEAK_NITS).to_bits(),
        1.0f32.to_bits(),
        0.0f32.to_bits(),
        0.0f32.to_bits(),
        0,
        0,
        0,
        0,
    ]
}

/// Byte-identical copy of `rune_devtools::tooling::headless::hdr_encode::WGSL` so Vulkan resolves
/// the already-precompiled `rune/hdr_encode` entry in `effects_vulkan.spv` via BLAKE3 lookup.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
const WGSL: &str = r#"
struct HdrEncodeUniforms {
    params: vec4<f32>,
    flags: vec4<u32>,
};

@group(0) @binding(0) var<uniform> u: HdrEncodeUniforms;
@group(0) @binding(1) var source: texture_2d<f32>;

// Exact rational constants from SMPTE ST 2084-2014 / ITU-R BT.2100 Table 4.
const PQ_M1: f32 = 0.1593017578125;
const PQ_M2: f32 = 78.84375;
const PQ_C1: f32 = 0.8359375;
const PQ_C2: f32 = 18.8515625;
const PQ_C3: f32 = 18.6875;

// ITU-R BT.2100-2 Table 5 HLG constants (OETF knee at E = 1/12, nominal OOTF gamma = 1.2).
const HLG_A: f32 = 0.17883277;
const HLG_B: f32 = 0.28466892;
const HLG_C: f32 = 0.55991073;
const HLG_INV_TWELVE: f32 = 1.0 / 12.0;
const HLG_INV_GAMMA_EXP: f32 = -1.0 / 6.0;

@vertex fn vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(points[index], 0.0, 1.0);
}

// Replaces NaN with 0.0 and clamps +/-Inf to finite half-float bounds while preserving finite
// negative extended-sRGB channels (such as Display P3) ahead of the gamut matrix.
fn sanitize_finite(v: vec3<f32>) -> vec3<f32> {
    let neg = max(v, vec3<f32>(-65504.0));
    let pos = min(v, vec3<f32>(65504.0));
    return select(select(vec3<f32>(0.0), neg, v < vec3<f32>(0.0)), pos, v >= vec3<f32>(0.0));
}

fn sanitize_alpha(a: f32) -> f32 {
    if a > 0.0 {
        return min(a, 1.0);
    }
    return 0.0;
}

// ITU-R BT.709 / extended linear sRGB -> ITU-R BT.2020 linear RGB (D65 white point).
// Matches `rune_core::color::linear_srgb_to_bt2020` and inverts `linear_bt2020_to_srgb`.
fn srgb_to_bt2020_linear(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>(
        0.6274039 * c.r + 0.32928303 * c.g + 0.043313067 * c.b,
        0.06909729 * c.r + 0.9195404 * c.g + 0.011362315 * c.b,
        0.01639144 * c.r + 0.08801331 * c.g + 0.89559525 * c.b,
    );
}

fn pq_inv_eotf_scalar(y: f32) -> f32 {
    if y <= 0.0 { return 0.0; }
    if y >= 1.0 { return 1.0; }
    let ym = pow(y, PQ_M1);
    return clamp(pow((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym), PQ_M2), 0.0, 1.0);
}

fn encode_pq(bt2020_edr: vec3<f32>, sdr_over_pq_peak: f32, peak_norm: f32) -> vec3<f32> {
    let y = clamp(bt2020_edr * sdr_over_pq_peak, vec3<f32>(0.0), vec3<f32>(peak_norm));
    return vec3<f32>(
        pq_inv_eotf_scalar(y.r),
        pq_inv_eotf_scalar(y.g),
        pq_inv_eotf_scalar(y.b),
    );
}

fn hlg_oetf_scalar(e: f32) -> f32 {
    if e <= 0.0 { return 0.0; }
    let x = min(e, 1.0);
    if x <= HLG_INV_TWELVE {
        return clamp(sqrt(3.0 * x), 0.0, 1.0);
    }
    return clamp(HLG_A * log(12.0 * x - HLG_B) + HLG_C, 0.0, 1.0);
}

// Inverse of `hlg_eotf_edr` (BT.2100 1000 cd/m² OOTF, gamma = 1.2, BT.2020 luminance weights)
// followed by the ARIB STD-B67 / BT.2100 HLG OETF.
fn encode_hlg(bt2020_edr: vec3<f32>, inv_hlg_peak_scale: f32) -> vec3<f32> {
    let d = clamp(bt2020_edr * inv_hlg_peak_scale, vec3<f32>(0.0), vec3<f32>(1.0));
    let yd = dot(vec3<f32>(0.2627, 0.6780, 0.0593), d);
    if yd <= 0.0 {
        return vec3<f32>(0.0);
    }
    let inv_gain = pow(yd, HLG_INV_GAMMA_EXP);
    let scene = clamp(d * inv_gain, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec3<f32>(
        hlg_oetf_scalar(scene.r),
        hlg_oetf_scalar(scene.g),
        hlg_oetf_scalar(scene.b),
    );
}

@fragment fn fs(@builtin(position) point: vec4<f32>) -> @location(0) vec4<f32> {
    let texel = textureLoad(source, vec2<i32>(point.xy), 0);
    let rgb = sanitize_finite(texel.rgb);
    let bt2020 = srgb_to_bt2020_linear(rgb);
    var encoded: vec3<f32>;
    if u.flags.x == 1u {
        encoded = encode_hlg(bt2020, u.params.z);
    } else {
        encoded = encode_pq(bt2020, u.params.x, u.params.y);
    }
    return vec4<f32>(encoded, sanitize_alpha(texel.a));
}
"#;

/// Offscreen linear `Rgba16Float` composition buffer and fullscreen BT.2020 PQ encode pass.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
#[doc(hidden)]
pub struct Hdr10Pass {
    texture: rune_staging::OwnedTexture,
    view: rune_gpu::TextureView,
    bind: rune_gpu::BindGroup,
    pipeline: rune_gpu::RenderPipeline,
    layout: rune_gpu::BindGroupLayout,
    uniforms: rune_gpu::Buffer,
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
impl Hdr10Pass {
    fn new(device: &rune_gpu::Device, queue: &rune_gpu::Queue, size: (u32, u32)) -> Self {
        let layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("hdr capture encode"),
            entries: &[
                rune_gpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Buffer {
                        ty: rune_gpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(32),
                    },
                    count: None,
                },
                rune_gpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: rune_gpu::ShaderStages::FRAGMENT,
                    ty: rune_gpu::BindingType::Texture {
                        sample_type: rune_gpu::TextureSampleType::Float { filterable: false },
                        view_dimension: rune_gpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("hdr capture encode"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        crate::gpu::register_effects_metallib();
        crate::gpu::register_wgsl_compiler();
        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("hdr capture encode"),
            source: rune_gpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
            label: Some("hdr capture encode"),
            layout: Some(&pipeline_layout),
            vertex: rune_gpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(rune_gpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(rune_gpu::ColorTargetState {
                    format: SWAPCHAIN_FORMAT,
                    blend: None,
                    write_mask: rune_gpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniforms = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("hdr capture encode uniforms"),
            size: 32,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniforms, 0, bytemuck::bytes_of(&pq_uniform_words()));
        let (texture, view, bind) = Self::target(device, &layout, &uniforms, size);
        Self { texture, view, bind, pipeline, layout, uniforms }
    }

    fn target(
        device: &rune_gpu::Device,
        layout: &rune_gpu::BindGroupLayout,
        uniforms: &rune_gpu::Buffer,
        size: (u32, u32),
    ) -> (rune_staging::OwnedTexture, rune_gpu::TextureView, rune_gpu::BindGroup) {
        let texture = rune_staging::OwnedTexture::from(device.create_texture(
            &rune_gpu::TextureDescriptor {
                label: Some("wayland hdr10 compose"),
                size: rune_gpu::Extent3d {
                    width: size.0.max(1),
                    height: size.1.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: COMPOSE_FORMAT,
                usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
                    | rune_gpu::TextureUsages::TEXTURE_BINDING
                    | rune_gpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            },
        ));
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("hdr capture encode"),
            layout,
            entries: &[
                rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: rune_gpu::BindingResource::TextureView(&view),
                },
            ],
        });
        (texture, view, bind)
    }

    fn resize(&mut self, device: &rune_gpu::Device, size: (u32, u32)) {
        let (w, h) = (size.0.max(1), size.1.max(1));
        if (self.texture.width(), self.texture.height()) == (w, h) {
            return;
        }
        (self.texture, self.view, self.bind) =
            Self::target(device, &self.layout, &self.uniforms, (w, h));
    }

    pub(crate) fn encode_timed(
        &self,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        timestamp_writes: Option<rune_gpu::RenderPassTimestampWrites<'_>>,
    ) {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("hdr capture encode"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: target,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// Outcome of [`WaylandHdr10::sync`].
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hdr10Sync {
    PassThrough,
    Handled { reconfigured: bool },
    Failed,
}

/// Per-window Wayland HDR10 state and boxed offscreen encode pass.
#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
#[derive(Default)]
#[doc(hidden)]
pub enum WaylandHdr10 {
    #[default]
    Sdr,
    Active {
        saved_srgb_blend: bool,
        pass: Box<Hdr10Pass>,
    },
    Unavailable,
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
pub(crate) fn any_visible_hdr10_surface(
    draws: &[crate::native_surface::SurfaceDraw],
    viewport: (u32, u32),
) -> bool {
    draws.iter().any(|d| {
        draw_is_visible_hdr10(
            d.rect, d.clip, d.opacity, viewport, d.fit, d.place,
            d.surface.latest_transfer_and_display_size(),
        )
    })
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
#[cold]
#[inline(never)]
fn emit_fallback(window_key: Option<&str>, msg: &str) {
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Surface,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
        window_key,
        msg,
    );
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
    feature = "wayland-hdr10",
))]
impl WaylandHdr10 {
    #[inline]
    fn phase(&self) -> Hdr10Phase {
        match *self {
            Self::Sdr => Hdr10Phase::Sdr,
            Self::Active { saved_srgb_blend, .. } => Hdr10Phase::Active { saved_srgb_blend },
            Self::Unavailable => Hdr10Phase::Unavailable,
        }
    }

    #[inline]
    pub(crate) fn is_active(&self) -> bool {
        matches!(self, Self::Active { .. })
    }

    #[inline]
    pub(crate) fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable)
    }

    #[inline]
    pub(crate) fn needs_reconfigure(&self, want_hdr: bool, wide_color_active: bool) -> bool {
        matches!(
            plan_transition(self.phase(), want_hdr, wide_color_active),
            Hdr10Action::Promote | Hdr10Action::Demote { .. }
        )
    }

    #[inline]
    pub(crate) fn clear_unavailable_if_idle(&mut self, want_hdr: bool) {
        if matches!(self, Self::Unavailable) && !want_hdr {
            *self = Self::Sdr;
        }
    }

    #[inline]
    pub(crate) fn reset(&mut self) -> Option<bool> {
        let saved = match *self {
            Self::Active { saved_srgb_blend, .. } => Some(saved_srgb_blend),
            _ => None,
        };
        *self = Self::Sdr;
        saved
    }

    #[inline]
    pub(crate) fn resize(&mut self, device: &rune_gpu::Device, size: (u32, u32)) {
        if let Self::Active { pass, .. } = self {
            pass.resize(device, size);
        }
    }

    #[inline]
    pub(crate) fn compose_view(&self) -> Option<&rune_gpu::TextureView> {
        match self {
            Self::Active { pass, .. } => Some(&pass.view),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn compose_texture(&self) -> Option<&rune_gpu::Texture> {
        match self {
            Self::Active { pass, .. } => Some(&pass.texture),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn active_pass(&self) -> Option<&Hdr10Pass> {
        match self {
            Self::Active { pass, .. } => Some(pass),
            _ => None,
        }
    }

    pub(crate) fn sync(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        gpu: &crate::render::Gpu,
        config: &mut rune_gpu::SurfaceConfiguration,
        renderer: &mut crate::render::Renderer,
        alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>,
        rt: &mut crate::runtime::RuntimeCore,
        want_hdr: bool,
        meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
    ) -> Hdr10Sync {
        let wide_color = super::is_wide_color_config(config);
        match plan_transition(self.phase(), want_hdr, wide_color) {
            Hdr10Action::Promote => {
                if self.promote(surface, gpu, config, renderer, alpha, rt, meter) {
                    Hdr10Sync::Handled { reconfigured: true }
                } else {
                    Hdr10Sync::PassThrough
                }
            }
            Hdr10Action::Demote { restore_srgb_blend } => {
                let restore = restore_srgb_blend || rt.srgb_blend();
                if self.demote(surface, gpu, config, renderer, alpha, rt, restore, meter) {
                    Hdr10Sync::Handled { reconfigured: true }
                } else {
                    Hdr10Sync::Failed
                }
            }
            Hdr10Action::ClearUnavailable => {
                *self = Self::Sdr;
                Hdr10Sync::PassThrough
            }
            Hdr10Action::None => {
                if let Self::Active { saved_srgb_blend, .. } = self {
                    if rt.srgb_blend() {
                        *saved_srgb_blend = true;
                        rt.set_srgb_blend(false);
                    }
                    renderer.set_srgb_blend(false);
                    Hdr10Sync::Handled { reconfigured: false }
                } else {
                    Hdr10Sync::PassThrough
                }
            }
        }
    }

    fn promote(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        gpu: &crate::render::Gpu,
        config: &mut rune_gpu::SurfaceConfiguration,
        renderer: &mut crate::render::Renderer,
        alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>,
        rt: &mut crate::runtime::RuntimeCore,
        meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
    ) -> bool {
        let caps = surface.get_capabilities(&gpu.adapter);
        if !supports_hdr10_pq(&caps) {
            *self = Self::Unavailable;
            return false;
        }
        let saved_config = config.clone();
        let saved_srgb_blend = rt.srgb_blend();
        let old_layer_fmt = renderer.layer_format();
        if let Err(error) = renderer.try_set_format(&gpu.device, COMPOSE_FORMAT) {
            *self = Self::Unavailable;
            emit_fallback(rt.window_key(), &format!("could not build HDR10 renderer pipeline: {error}"));
            return false;
        }
        config.format = SWAPCHAIN_FORMAT;
        config.view_formats.clear();
        config.color_space = SWAPCHAIN_COLOR_SPACE;
        if let Err(error) = super::configure(surface, gpu, config) {
            *config = saved_config;
            let prev_target = super::blend_target(config.format, saved_srgb_blend);
            renderer.try_set_format(&gpu.device, prev_target).ok();
            renderer.set_srgb_blend(saved_srgb_blend);
            *self = Self::Unavailable;
            emit_fallback(rt.window_key(), &format!("could not configure Wayland HDR10 surface: {error}"));
            return false;
        }
        if let Some(meter) = meter {
            meter.configured();
        }
        let mid_layer_fmt = renderer.layer_format();
        rt.set_srgb_blend(false);
        renderer.set_srgb_blend(false);
        renderer.set_edr_headroom(HDR10_HEADROOM);
        if (mid_layer_fmt != old_layer_fmt || renderer.layer_format() != old_layer_fmt)
            && !rt.text.atlas.resident_caches.is_empty()
        {
            rt.text.atlas.resident_caches.clear();
            rt.invalidate();
        }
        renderer.attach_text(&mut rt.text.atlas);
        rt.set_outline_gliding(gpu.outline_gliding());
        if alpha.is_some() {
            *alpha = Some(crate::render::surface_alpha::AlphaSurface::new(
                &gpu.device,
                COMPOSE_FORMAT,
                (config.width, config.height),
            ));
        }
        let pass = Box::new(Hdr10Pass::new(&gpu.device, &gpu.queue, (config.width, config.height)));
        *self = Self::Active { saved_srgb_blend, pass };
        true
    }

    fn demote(
        &mut self,
        surface: &rune_gpu::Surface<'_>,
        gpu: &crate::render::Gpu,
        config: &mut rune_gpu::SurfaceConfiguration,
        renderer: &mut crate::render::Renderer,
        alpha: &mut Option<crate::render::surface_alpha::AlphaSurface>,
        rt: &mut crate::runtime::RuntimeCore,
        restore_srgb_blend: bool,
        meter: Option<&mut crate::frame::surface_stats::SurfaceMeter>,
    ) -> bool {
        let caps = surface.get_capabilities(&gpu.adapter);
        let saved_config = config.clone();
        config.color_space = rune_gpu::SurfaceColorSpace::Auto;
        if super::apply_sdr_reblend_format(config, &caps, restore_srgb_blend).is_none() {
            *config = saved_config;
            return false;
        }
        let old_layer_fmt = renderer.layer_format();
        let target = super::blend_target(config.format, restore_srgb_blend);
        if let Err(error) = renderer.try_set_format(&gpu.device, target) {
            *config = saved_config;
            emit_fallback(rt.window_key(), &format!("could not restore SDR renderer pipeline after HDR10: {error}"));
            return false;
        }
        if let Err(error) = super::configure(surface, gpu, config) {
            *config = saved_config;
            renderer.try_set_format(&gpu.device, COMPOSE_FORMAT).ok();
            renderer.set_srgb_blend(false);
            renderer.set_edr_headroom(HDR10_HEADROOM);
            emit_fallback(rt.window_key(), &format!("could not restore SDR surface after HDR10: {error}"));
            return false;
        }
        if let Some(meter) = meter {
            meter.configured();
        }
        let mid_layer_fmt = renderer.layer_format();
        rt.set_srgb_blend(restore_srgb_blend);
        renderer.set_srgb_blend(restore_srgb_blend);
        renderer.set_edr_headroom(rt.edr_headroom().current);
        if (mid_layer_fmt != old_layer_fmt || renderer.layer_format() != old_layer_fmt)
            && !rt.text.atlas.resident_caches.is_empty()
        {
            rt.text.atlas.resident_caches.clear();
            rt.invalidate();
        }
        renderer.attach_text(&mut rt.text.atlas);
        rt.set_outline_gliding(gpu.outline_gliding());
        if alpha.is_some() {
            *alpha = Some(crate::render::surface_alpha::AlphaSurface::new(
                &gpu.device,
                target,
                (config.width, config.height),
            ));
        }
        *self = Self::Sdr;
        true
    }
}

#[cfg(test)]
#[path = "wayland_hdr10_tests.rs"]
mod tests;
