//! GPU BT.2020 PQ (SMPTE ST 2084) and HLG (ARIB STD-B67 / ITU-R BT.2100) encode pass for
//! [`crate::tooling::GpuFrameSink`].
//!
//! Converts Rune's extended-range linear sRGB `Rgba16Float` render target (`1.0 == sdr_white_nits`,
//! default `203 cd/m²` per ITU-R BT.2408) into ITU-R BT.2020 primaries and applies the requested
//! HDR transfer curve directly into the sink's `Rgb10a2Unorm` or `Rgba16Float` texture.

use std::mem::{offset_of, size_of};
use std::num::NonZeroU64;

use bytemuck::{Pod, Zeroable};

use crate::native_surface::{DEFAULT_HDR_PEAK_NITS, PQ_PEAK_NITS, SDR_REFERENCE_WHITE_NITS};
use crate::tooling::CaptureEncode;

/// Scale factor matching `rune_media::native_surface::hdr::HLG_PEAK_SCALE` and `video.wgsl`:
/// maps BT.2100 1000 `cd/m²` nominal display HLG OOTF (`γ = 1.2`) so 75% HLG equals linear `1.0`
/// (`203 cd/m²`) and 100% HLG equals `~4.922419` (`~999.25 cd/m²`).
pub(super) const HLG_PEAK_SCALE: f32 = 4.922_419;

const MODE_PQ: u32 = 0;
const MODE_HLG: u32 = 1;

/// Sanitizes PQ `(sdr_white_nits, peak_nits)` into finite physical bounds:
/// `sdr_white_nits` in `[1.0, 10_000.0]` (default `203.0`), and `peak_nits` in
/// `[sdr_white_nits, 10_000.0]` (default `1000.0.max(sdr_white_nits)`).
#[inline]
pub(super) fn sanitize_pq_params(sdr_white_nits: f32, peak_nits: f32) -> (f32, f32) {
    let white = if sdr_white_nits.is_finite() && sdr_white_nits > 0.0 {
        sdr_white_nits.clamp(1.0, PQ_PEAK_NITS)
    } else {
        SDR_REFERENCE_WHITE_NITS
    };
    let peak = if peak_nits.is_finite() && peak_nits > 0.0 {
        peak_nits.clamp(white, PQ_PEAK_NITS)
    } else {
        DEFAULT_HDR_PEAK_NITS.max(white)
    };
    (white, peak)
}

/// 32-byte uniform block matching `struct HdrEncodeUniforms` in [`WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub(super) struct HdrEncodeUniforms {
    /// `[sdr_white_nits / 10_000, peak_nits / 10_000, 1.0 / HLG_PEAK_SCALE, 0.0]`.
    pub(super) params: [f32; 4],
    /// `[mode, 0, 0, 0]` (`0` = BT.2020 PQ, `1` = BT.2020 HLG).
    pub(super) flags: [u32; 4],
}

const _: () = {
    assert!(size_of::<HdrEncodeUniforms>() == 32);
    assert!(offset_of!(HdrEncodeUniforms, params) == 0);
    assert!(offset_of!(HdrEncodeUniforms, flags) == 16);
};

impl HdrEncodeUniforms {
    #[inline]
    pub(super) fn from_encode(encode: CaptureEncode) -> Self {
        match encode {
            CaptureEncode::Pq { sdr_white_nits, peak_nits } => {
                let (white, peak) = sanitize_pq_params(sdr_white_nits, peak_nits);
                Self {
                    params: [white / PQ_PEAK_NITS, peak / PQ_PEAK_NITS, 1.0 / HLG_PEAK_SCALE, 0.0],
                    flags: [MODE_PQ, 0, 0, 0],
                }
            }
            CaptureEncode::Hlg => Self {
                params: [
                    SDR_REFERENCE_WHITE_NITS / PQ_PEAK_NITS,
                    1.0,
                    1.0 / HLG_PEAK_SCALE,
                    0.0,
                ],
                flags: [MODE_HLG, 0, 0, 0],
            },
            CaptureEncode::Native => Self {
                params: [0.0; 4],
                flags: [MODE_PQ, 0, 0, 0],
            },
        }
    }
}

/// Self-contained WGSL fullscreen pass converting extended linear sRGB (`Rgba16Float`) to
/// ITU-R BT.2020 PQ (SMPTE ST 2084) or HLG (ARIB STD-B67 / ITU-R BT.2100).
pub(super) const WGSL: &str = r#"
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

/// Lazily initialized fullscreen render pipeline encoding `Rgba16Float` linear extended sRGB into
/// BT.2020 PQ or HLG `Rgb10a2Unorm` / `Rgba16Float` sink targets.
pub(super) struct HdrEncodePass {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
}

impl HdrEncodePass {
    pub(super) fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        encode: CaptureEncode,
    ) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("hdr capture encode"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<HdrEncodeUniforms>() as u64),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("hdr capture encode"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("hdr capture encode"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("hdr capture encode"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let data = HdrEncodeUniforms::from_encode(encode);
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hdr capture encode uniforms"),
            size: size_of::<HdrEncodeUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&uniforms, 0, bytemuck::bytes_of(&data));
        Self { layout, pipeline, uniforms }
    }

    pub(super) fn encode(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        source_view: &wgpu::TextureView,
        target_view: &wgpu::TextureView,
    ) {
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hdr capture encode"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(source_view),
                },
            ],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("hdr capture encode"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: target_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind_group, &[]);
        pass.draw(0..3, 0..1);
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
const HLG_A: f32 = 0.178_832_77;
#[cfg(all(test, not(target_arch = "wasm32")))]
const HLG_B: f32 = 0.284_668_92;
#[cfg(all(test, not(target_arch = "wasm32")))]
const HLG_C: f32 = 0.559_910_73;

/// CPU reference ARIB STD-B67 / ITU-R BT.2100 Table 5 HLG OETF: scene-referred linear light
/// `[0, 1]` → non-linear HLG signal `[0, 1]`.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn hlg_oetf(e: f32) -> f32 {
    if e <= 0.0 || e.is_nan() {
        return 0.0;
    }
    let x = e.min(1.0);
    if x <= 1.0 / 12.0 {
        (3.0 * x).sqrt().clamp(0.0, 1.0)
    } else {
        (HLG_A * (12.0 * x - HLG_B).ln() + HLG_C).clamp(0.0, 1.0)
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn sanitize_finite_cpu(rgb: [f32; 3]) -> [f32; 3] {
    rgb.map(|v| {
        if v.is_nan() {
            0.0
        } else {
            v.clamp(-65_504.0, 65_504.0)
        }
    })
}

/// CPU reference mirror of [`WGSL`] `encode_pq` on extended linear sRGB input.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn encode_pq_bt2020_cpu(
    rgb_linear_srgb: [f32; 3],
    sdr_white_nits: f32,
    peak_nits: f32,
) -> [f32; 3] {
    let (white, peak) = sanitize_pq_params(sdr_white_nits, peak_nits);
    let bt2020 = crate::color::linear_srgb_to_bt2020(sanitize_finite_cpu(rgb_linear_srgb));
    let sdr_over_pq = white / PQ_PEAK_NITS;
    let peak_norm = peak / PQ_PEAK_NITS;
    bt2020.map(|c| crate::native_surface::pq_inv_eotf((c * sdr_over_pq).clamp(0.0, peak_norm)))
}

/// CPU reference mirror of [`WGSL`] `encode_hlg` on extended linear sRGB input.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn encode_hlg_bt2020_cpu(rgb_linear_srgb: [f32; 3]) -> [f32; 3] {
    let bt2020 = crate::color::linear_srgb_to_bt2020(sanitize_finite_cpu(rgb_linear_srgb));
    let d = bt2020.map(|c| (c / HLG_PEAK_SCALE).clamp(0.0, 1.0));
    let yd = 0.2627 * d[0] + 0.6780 * d[1] + 0.0593 * d[2];
    if yd <= 0.0 {
        return [0.0; 3];
    }
    let inv_gain = yd.powf(-1.0 / 6.0);
    d.map(|c| hlg_oetf((c * inv_gain).clamp(0.0, 1.0)))
}

/// CPU reference mirror of [`WGSL`] for any [`CaptureEncode`] HDR mode.
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(super) fn encode_hdr_bt2020_cpu(rgb_linear_srgb: [f32; 3], encode: CaptureEncode) -> [f32; 3] {
    match encode {
        CaptureEncode::Pq { sdr_white_nits, peak_nits } => {
            encode_pq_bt2020_cpu(rgb_linear_srgb, sdr_white_nits, peak_nits)
        }
        CaptureEncode::Hlg => encode_hlg_bt2020_cpu(rgb_linear_srgb),
        CaptureEncode::Native => rgb_linear_srgb,
    }
}