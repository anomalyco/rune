//! Composable 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) vibrancy filter pass for
//! [`super::BackdropBlur`].
//!
//! Plain `BackdropBlur` records (identity `ColorMatrix`, `Instance::params[2] == 0.0`) stay on
//! the precompiled `backdrop_composite.wgsl` fast path with zero extra buffer writes, zero extra
//! bind groups, and unchanged Metal `.metallib` / DX12 `.dxbc` bytecode hashes. Filtered records
//! (`Instance::params[2] == BACKDROP_FILTER_PARAM`) lazily allocate [`BackdropFilterGpu`] and
//! evaluate the exact same straight-sRGB `ColorMatrix` math as `rune_core::ColorMatrix::apply_premul`
//! on the blurred backdrop sample before coverage/tint compositing.
use std::hash::{Hash, Hasher};
use std::mem::{align_of, offset_of, size_of};

use super::*;

/// Sentinel placed in `Instance::params[2]` on a `Kind::BackdropBlur` record carrying a
/// non-identity 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) vibrancy filter.
pub const BACKDROP_FILTER_PARAM: f32 = 1.0;

/// Per-record 5×4 sRGB colour-matrix filter emitted beside `Runtime::instances` for a
/// `Kind::BackdropBlur` record whose filter is non-identity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropFilterDraw {
    /// Index of the `Kind::BackdropBlur` record in the frame's `Instance` stream.
    pub instance: u32,
    /// Composed 5×4 sRGB colour matrix (always finite and non-identity).
    pub matrix: rune_core::ColorMatrix,
    /// Canonical bitwise hash of `matrix`, packed into `Instance::uv` so instance diffing
    /// detects any filter change automatically.
    pub state_hash: u64,
}

impl BackdropFilterDraw {
    /// Builds a normalized `BackdropFilterDraw` for `instance` and `matrix`.
    #[inline]
    pub fn new(instance: u32, matrix: rune_core::ColorMatrix) -> Self {
        let matrix = matrix.canonicalize();
        let mut h = rune_motion::Fx::default();
        matrix.hash(&mut h);
        Self { instance, matrix, state_hash: h.finish() }
    }
}

/// Uniform block bound at `@group(1) @binding(2)` by [`FILTER_COMPOSITE_WGSL`]:
/// pyramid placement plus the 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) packed as six
/// 16-byte std140/WGSL `vec4<f32>` fields (96 bytes total, fits inside one 256-byte [`SLOT`]).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BackdropCompositeUniform {
    /// Where the pyramid sits, in window device pixels: origin `xy`, extent `zw`.
    pub place: [f32; 4],
    /// Row 0 linear weights `[m00, m01, m02, m03]` (R output).
    pub r_row: [f32; 4],
    /// Row 1 linear weights `[m10, m11, m12, m13]` (G output).
    pub g_row: [f32; 4],
    /// Row 2 linear weights `[m20, m21, m22, m23]` (B output).
    pub b_row: [f32; 4],
    /// Row 3 linear weights `[m30, m31, m32, m33]` (A output).
    pub a_row: [f32; 4],
    /// Constant offsets `[m04, m14, m24, m34]`.
    pub bias: [f32; 4],
}

const _: () = {
    assert!(size_of::<BackdropCompositeUniform>() == 96);
    assert!(size_of::<BackdropCompositeUniform>() <= SLOT as usize);
    assert!(align_of::<BackdropCompositeUniform>() <= 16);
    assert!(offset_of!(BackdropCompositeUniform, place) == 0);
    assert!(offset_of!(BackdropCompositeUniform, r_row) == 16);
    assert!(offset_of!(BackdropCompositeUniform, g_row) == 32);
    assert!(offset_of!(BackdropCompositeUniform, b_row) == 48);
    assert!(offset_of!(BackdropCompositeUniform, a_row) == 64);
    assert!(offset_of!(BackdropCompositeUniform, bias) == 80);
};
crate::pod::impl_pod_zeroable!(BackdropCompositeUniform {
    place: [f32; 4], r_row: [f32; 4], g_row: [f32; 4], b_row: [f32; 4], a_row: [f32; 4], bias: [f32; 4],
});

impl BackdropCompositeUniform {
    /// Packs `place` and a 5×4 row-major [`ColorMatrix`](rune_core::ColorMatrix) into the
    /// std140/WGSL uniform layout.
    #[inline]
    pub fn from_matrix(place: [f32; 4], matrix: rune_core::ColorMatrix) -> Self {
        let m = matrix.to_array();
        Self {
            place,
            r_row: [m[0], m[1], m[2], m[3]],
            g_row: [m[5], m[6], m[7], m[8]],
            b_row: [m[10], m[11], m[12], m[13]],
            a_row: [m[15], m[16], m[17], m[18]],
            bias: [m[4], m[9], m[14], m[19]],
        }
    }

    /// Returns `true` when row 3 leaves alpha unchanged (`a' == a`), so an opaque target can
    /// composite in a single `SourceOver` draw instead of `erase + add`.
    #[inline]
    pub fn preserves_alpha(&self) -> bool {
        self.a_row == [0.0, 0.0, 0.0, 1.0] && self.bias[3] == 0.0
    }
}

/// Filtered backdrop composite shader body appended to `clip.wgsl` (`CLIP_WGSL`).
///
/// Mirrors `backdrop_composite.wgsl` identically for vertex clipping, rounded-rect coverage, and
/// pyramid UV sampling, then evaluates the 5×4 straight-sRGB [`ColorMatrix`] in
/// [`BackdropCompositeUniform`] on the blurred backdrop sample (matching
/// `rune_core::ColorMatrix::apply_premul`) before multiplying by coverage.
pub const FILTER_COMPOSITE_WGSL: &str = r#"
struct Globals {
    viewport: vec2<f32>,
    pad: vec2<f32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(3) var<uniform> projection: vec4<f32>;
@group(1) @binding(0) var blurred: texture_2d<f32>;
@group(1) @binding(1) var smp: sampler;

struct BackdropCompositeUniform {
    place: vec4<f32>,
    r_row: vec4<f32>,
    g_row: vec4<f32>,
    b_row: vec4<f32>,
    a_row: vec4<f32>,
    bias: vec4<f32>,
};
@group(1) @binding(2) var<uniform> u: BackdropCompositeUniform;

struct In {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) radii: vec4<f32>,
    @location(2) fill: vec4<f32>,
    @location(6) clip: vec4<f32>,
    @location(7) fade: vec4<u32>,
};

struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) rect: vec4<f32>,
    @location(1) @interpolate(flat) radii: vec4<f32>,
    @location(2) @interpolate(flat) alpha: f32,
    @location(3) @interpolate(flat) clip: vec4<f32>,
    @location(4) @interpolate(flat) fade: vec4<u32>,
};

@vertex
fn vs(i: In) -> Out {
    let corner = vec2<f32>(f32(i.vi & 1u), f32(i.vi >> 1u));
    var lo = i.rect.xy - vec2<f32>(1.0);
    var hi = lo + (i.rect.zw + vec2<f32>(2.0));
    let clip_finite = all((bitcast<vec4<u32>>(i.clip) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    let quad_finite = all((bitcast<vec4<u32>>(vec4<f32>(lo, hi)) & vec4<u32>(0x7F800000u)) < vec4<u32>(0x71000000u));
    if (clip_finite && quad_finite) {
        if (i.clip.z <= i.clip.x || i.clip.w <= i.clip.y) {
            hi = lo;
        } else {
            lo = max(lo, i.clip.xy - vec2<f32>(1.0));
            hi = min(hi, i.clip.zw + vec2<f32>(1.0));
            if (hi.x <= lo.x || hi.y <= lo.y) {
                hi = lo;
            }
        }
    }
    let p = select(lo, hi, corner > vec2<f32>(0.5));
    let size_px = select(g.viewport, projection.zw, projection.z > 0.0);
    let local = p - projection.xy;
    var o: Out;
    o.pos = vec4<f32>(local.x / size_px.x * 2.0 - 1.0, 1.0 - local.y / size_px.y * 2.0, 0.0, 1.0);
    o.rect = i.rect;
    o.radii = i.radii;
    o.alpha = i.fill.a;
    o.clip = i.clip;
    o.fade = i.fade;
    return o;
}

fn srgb_encode_pos(v: vec3<f32>) -> vec3<f32> {
    let a = max(v, vec3<f32>(0.0));
    return select(
        1.055 * pow(max(a, vec3<f32>(1e-6)), vec3<f32>(1.0 / 2.4)) - 0.055,
        a * 12.92,
        a <= vec3<f32>(0.0031308),
    );
}

fn extended_srgb_encode(x: vec3<f32>) -> vec3<f32> {
    let mag = srgb_encode_pos(abs(x));
    return select(mag, -mag, x < vec3<f32>(0.0));
}

fn srgb_decode(x: vec3<f32>) -> vec3<f32> {
    let v = max(x, vec3<f32>(0.0));
    return select(
        pow((v + 0.055) / 1.055, vec3<f32>(2.4)),
        v / 12.92,
        v <= vec3<f32>(0.04045),
    );
}

fn apply_color_matrix_premul(c: vec4<f32>, srgb: bool) -> vec4<f32> {
    let a = c.w;
    if (a <= 1e-6) {
        if (u.bias.w <= 0.0) {
            return vec4<f32>(0.0);
        }
        let res = clamp(u.bias, vec4<f32>(0.0), vec4<f32>(1.0));
        let oa = res.w;
        if (srgb) {
            return vec4<f32>(res.xyz * oa, oa);
        }
        return vec4<f32>(srgb_decode(res.xyz) * oa, oa);
    }
    let inv_a = 1.0 / a;
    let unpremul = c.xyz * inv_a;
    var straight: vec4<f32>;
    if (srgb) {
        straight = vec4<f32>(unpremul, clamp(a, 0.0, 1.0));
    } else {
        straight = vec4<f32>(extended_srgb_encode(unpremul), clamp(a, 0.0, 1.0));
    }
    let filtered = clamp(
        vec4<f32>(
            dot(u.r_row, straight),
            dot(u.g_row, straight),
            dot(u.b_row, straight),
            dot(u.a_row, straight),
        ) + u.bias,
        vec4<f32>(0.0),
        vec4<f32>(1.0),
    );
    let oa = filtered.w;
    if (srgb) {
        return vec4<f32>(filtered.xyz * oa, oa);
    }
    return vec4<f32>(srgb_decode(filtered.xyz) * oa, oa);
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let screen = i.pos.xy + projection.xy;
    let half = i.rect.zw * 0.5;
    let d = sd_rounded(screen - (i.rect.xy + half), half, i.radii);
    let cov = clamp(0.5 - d, 0.0, 1.0) * clip_alpha_stops(screen, i.clip, i.fade, g.flags.zw) * i.alpha;
    let raw = textureSampleLevel(blurred, smp, (screen - u.place.xy) / u.place.zw, 0.0);
    let col = apply_color_matrix_premul(raw, g.flags.x > 0.5);
    return col * cov;
}
"#;

/// Full filtered composite shader: `clip.wgsl` followed by [`FILTER_COMPOSITE_WGSL`].
pub fn filter_composite_wgsl() -> String {
    [CLIP_WGSL, "\n", FILTER_COMPOSITE_WGSL].concat()
}

/// Format-specialized `SourceOver` and `Add` pipelines for filtered backdrop compositing.
pub type FilterPipelines = crate::pipelines::cache::BackdropFilterPipelines;

/// Group 1 bind-group layout entries for filtered backdrop compositing (`blurred`, `smp`, and
/// dynamic `BackdropCompositeUniform`).
pub const fn filter_bind_entries() -> [rune_gpu::BindGroupLayoutEntry; 3] {
    [
        rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        rune_gpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            count: None,
        },
        rune_gpu::BindGroupLayoutEntry {
            binding: 2,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: rune_gpu::BufferSize::new(size_of::<BackdropCompositeUniform>() as u64),
            },
            count: None,
        },
    ]
}

/// Pipeline ABI hash for the 5x4 color-matrix filtered backdrop composite pass under Windfoil
/// (group 0 Windfoil bindings + group 1 `filter_bind_entries` + `uber_vertex_layout` +
/// `uber_primitive`).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub const fn backdrop_filter_composite_abi_hash() -> u64 {
    let group0 = crate::variant::windfoil_bind_entries();
    let group1 = filter_bind_entries();
    crate::metallib::multi_group_descriptor_hash(
        &[group0.as_slice(), group1.as_slice()],
        &crate::metallib::uber_vertex_layout(),
        crate::metallib::uber_primitive(),
        0,
    )
}

fn filter_from_wgsl(device: &rune_gpu::Device, wgsl: &str) -> crate::dxbc::Shaders {
    crate::dxbc::Shaders::from_effect_wgsl(device, Some("backdrop blur filter composite"), wgsl)
}

fn make_filter_shaders(
    device: &rune_gpu::Device,
    uber_key: crate::pipelines::cache::UberKey,
) -> (crate::dxbc::Shaders, bool) {
    let wgsl = filter_composite_wgsl();
    #[cfg(target_os = "windows")]
    let precompiled = if matches!(uber_key, crate::pipelines::cache::UberKey::Windfoil { precompiled: true }) {
        crate::dxbc::backdrop_filter_composite(device, &wgsl)
    } else {
        None
    };
    #[cfg(not(target_os = "windows"))]
    let (precompiled, _) = (None::<crate::dxbc::Shaders>, uber_key);
    let is_precompiled = precompiled.is_some();
    #[allow(clippy::unnecessary_literal_unwrap, reason = "off Windows there is no precompiled bytecode, so the option is a literal None")]
    let shaders = precompiled.unwrap_or_else(|| filter_from_wgsl(device, &wgsl));
    (shaders, is_precompiled)
}

/// Compiles filtered backdrop composite directly from WGSL bypassing DXBC and
/// `DevicePipelineCache`, for `regen_dxbc` and `pass_dxbc_is_fresh`.
pub(crate) fn compile_wgsl_now(
    device: &rune_gpu::Device,
    uber: &rune_gpu::BindGroupLayout,
    format: rune_gpu::TextureFormat,
) {
    let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("backdrop blur filter"),
        entries: &filter_bind_entries(),
    });
    let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
        label: Some("backdrop blur filter composite"),
        bind_group_layouts: &[Some(uber), Some(&bind_layout)],
        immediate_size: 0,
    });
    let wgsl = filter_composite_wgsl();
    let shaders = filter_from_wgsl(device, &wgsl);
    let _ = crate::pipelines::fullscreen::fullscreen_pipeline(
        device,
        crate::pipelines::fullscreen::FullscreenPipeline::shaders(
            "backdrop blur filter composite",
            &pipeline_layout,
            &shaders,
            format,
        )
        .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
        .blend(crate::blend_state(Blend::SourceOver)),
    );
}

/// Lazily allocated GPU state for filtered `BackdropBlur` records (never allocated on frames that
/// use only plain identity `BackdropBlur`).
pub struct BackdropFilterGpu {
    uber_key: crate::pipelines::cache::UberKey,
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub shaders: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    pub composites: Vec<(rune_gpu::TextureFormat, FilterPipelines)>,
    pub uniforms: rune_staging::OwnedBuffer,
    pub capacity: usize,
    pub result: Option<rune_gpu::BindGroup>,
    pub result_pyramid_gen: u64,
    pub scratch: Vec<u8>,
    pub(super) pending_records: Vec<(usize, BackdropCompositeUniform)>,
    pub(super) rotate_pending: bool,
}

impl BackdropFilterGpu {
    /// Initializes or loads the cached bind-group/pipeline layout and optional shader pair for
    /// `uber_key` without allocating any GPU buffer.
    fn init_base(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
    ) -> (rune_gpu::BindGroupLayout, rune_gpu::PipelineLayout, Option<crate::dxbc::Shaders>, bool) {
        super::hooks::register_backdrop_blur();
        use crate::pipelines::cache;
        let device_cache = cache::for_device(device);
        let precompiled_flag = cache::pass_precompiled();
        if let Some(c) = &device_cache
            && let Some(base) = c.get_backdrop_filter_base(uber_key, precompiled_flag)
        {
            return (base.bind_layout, base.pipeline_layout, base.shaders, base.shaders_precompiled);
        }
        let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blur filter"),
            entries: &filter_bind_entries(),
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("backdrop blur filter composite"),
            bind_group_layouts: &[Some(uber), Some(&bind_layout)],
            immediate_size: 0,
        });
        if let Some(c) = &device_cache {
            c.put_backdrop_filter_base(
                uber_key,
                precompiled_flag,
                cache::BackdropFilterBase {
                    bind_layout: bind_layout.clone(),
                    pipeline_layout: pipeline_layout.clone(),
                    shaders: None,
                    shaders_precompiled: false,
                },
            );
        }
        (bind_layout, pipeline_layout, None, false)
    }

    /// Compiles and caches filtered backdrop-blur composite pipelines for `formats` into
    /// `DevicePipelineCache` without allocating any GPU buffer or texture, then drops shader
    /// modules immediately.
    pub fn warm_pipelines(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
        formats: &[rune_gpu::TextureFormat],
    ) {
        let (bind_layout, pipeline_layout, mut shaders, mut shaders_precompiled) =
            Self::init_base(device, uber, uber_key);
        let mut seen: Vec<rune_gpu::TextureFormat> = Vec::with_capacity(formats.len());
        for &format in formats {
            if seen.contains(&format) {
                continue;
            }
            seen.push(format);
            let _ = Self::build_or_fetch_composite(
                device,
                uber_key,
                &bind_layout,
                &pipeline_layout,
                &mut shaders,
                &mut shaders_precompiled,
                format,
            );
        }
        drop(shaders);
    }

    pub fn new(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
    ) -> Self {
        let (bind_layout, pipeline_layout, shaders, shaders_precompiled) =
            Self::init_base(device, uber, uber_key);
        #[cfg(not(target_os = "windows"))]
        let _ = shaders_precompiled;
        let capacity = MAX_BACKDROP_BLURS;
        let uniforms = rune_staging::OwnedBuffer::from(device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("backdrop blur filter uniforms"),
            size: capacity as u64 * SLOT,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }));
        Self {
            uber_key,
            bind_layout,
            pipeline_layout,
            shaders,
            #[cfg(target_os = "windows")]
            shaders_precompiled,
            composites: Vec::new(),
            uniforms,
            capacity,
            result: None,
            result_pyramid_gen: 0,
            scratch: Vec::new(),
            pending_records: Vec::new(),
            rotate_pending: false,
        }
    }

    pub fn drop_shader_module(&mut self) {
        self.shaders = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_shaders_into(
        device: &rune_gpu::Device,
        uber_key: crate::pipelines::cache::UberKey,
        bind_layout: &rune_gpu::BindGroupLayout,
        pipeline_layout: &rune_gpu::PipelineLayout,
        shaders_slot: &mut Option<crate::dxbc::Shaders>,
        shaders_precompiled: &mut bool,
        device_cache: Option<&crate::pipelines::cache::CacheHandle>,
        precompiled_flag: bool,
    ) {
        if shaders_slot.is_some() {
            return;
        }
        if let Some(c) = device_cache
            && let Some(mut base) = c.get_backdrop_filter_base(uber_key, precompiled_flag)
            && let Some(shaders) = base.shaders.take()
        {
            *shaders_slot = Some(shaders);
            *shaders_precompiled = base.shaders_precompiled;
            return;
        }
        let (shaders, precompiled) = make_filter_shaders(device, uber_key);
        if let Some(c) = device_cache {
            c.put_backdrop_filter_base(
                uber_key,
                precompiled_flag,
                crate::pipelines::cache::BackdropFilterBase {
                    bind_layout: bind_layout.clone(),
                    pipeline_layout: pipeline_layout.clone(),
                    shaders: Some(shaders.clone()),
                    shaders_precompiled: precompiled,
                },
            );
        }
        *shaders_slot = Some(shaders);
        *shaders_precompiled = precompiled;
    }

    #[allow(clippy::too_many_arguments)]
    fn build_or_fetch_composite(
        device: &rune_gpu::Device,
        uber_key: crate::pipelines::cache::UberKey,
        bind_layout: &rune_gpu::BindGroupLayout,
        pipeline_layout: &rune_gpu::PipelineLayout,
        shaders_slot: &mut Option<crate::dxbc::Shaders>,
        shaders_precompiled: &mut bool,
        format: rune_gpu::TextureFormat,
    ) -> FilterPipelines {
        let device_cache = crate::pipelines::cache::for_device(device);
        let precompiled_flag = crate::pipelines::cache::pass_precompiled();
        if let Some(c) = &device_cache
            && let Some(cached) = c.get_backdrop_filter_pipeline(uber_key, format, precompiled_flag)
        {
            return cached;
        }
        Self::ensure_shaders_into(
            device,
            uber_key,
            bind_layout,
            pipeline_layout,
            shaders_slot,
            shaders_precompiled,
            device_cache.as_ref(),
            precompiled_flag,
        );
        let make_one = |shaders: &crate::dxbc::Shaders, label: &'static str, blend: rune_gpu::BlendState| {
            crate::pipelines::fullscreen::fullscreen_pipeline(
                device,
                crate::pipelines::fullscreen::FullscreenPipeline::shaders(
                    label,
                    pipeline_layout,
                    shaders,
                    format,
                )
                .uber(&[Some(metallib::uber_vertex_layout())], metallib::uber_primitive())
                .blend(blend),
            )
        };
        let make = |shaders: &crate::dxbc::Shaders| FilterPipelines {
            source_over: make_one(shaders, "backdrop blur filter composite", crate::blend_state(Blend::SourceOver)),
            add: make_one(shaders, "backdrop blur filter composite add", super::pipelines::ADD_BLEND),
        };
        #[cfg(target_os = "windows")]
        if *shaders_precompiled {
            let shaders = shaders_slot.as_ref().expect("filter shaders ensured");
            if let Some(pipelines) = crate::dxbc::checked(
                device,
                "backdrop blur filter composite",
                "compiling WGSL",
                || make(shaders),
            ) {
                if let Some(c) = &device_cache {
                    c.put_backdrop_filter_pipeline(uber_key, format, precompiled_flag, pipelines.clone());
                }
                return pipelines;
            }
            let wgsl = filter_from_wgsl(device, &filter_composite_wgsl());
            if let Some(c) = &device_cache {
                c.put_backdrop_filter_base(
                    uber_key,
                    precompiled_flag,
                    crate::pipelines::cache::BackdropFilterBase {
                        bind_layout: bind_layout.clone(),
                        pipeline_layout: pipeline_layout.clone(),
                        shaders: Some(wgsl.clone()),
                        shaders_precompiled: false,
                    },
                );
            }
            *shaders_slot = Some(wgsl);
            *shaders_precompiled = false;
        }
        let pipelines = make(shaders_slot.as_ref().expect("filter shaders ensured"));
        if let Some(c) = &device_cache {
            c.put_backdrop_filter_pipeline(uber_key, format, precompiled_flag, pipelines.clone());
        }
        pipelines
    }

    pub fn ensure_composite(&mut self, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
        if self.composites.iter().any(|(f, _)| *f == format) {
            return;
        }
        #[cfg(target_os = "windows")]
        let precompiled = &mut self.shaders_precompiled;
        #[cfg(not(target_os = "windows"))]
        let mut precompiled_unused = false;
        #[cfg(not(target_os = "windows"))]
        let precompiled = &mut precompiled_unused;
        let pipelines = Self::build_or_fetch_composite(
            device,
            self.uber_key,
            &self.bind_layout,
            &self.pipeline_layout,
            &mut self.shaders,
            precompiled,
            format,
        );
        self.composites.push((format, pipelines));
    }

    pub fn ensure_capacity(&mut self, device: &rune_gpu::Device, count: usize) -> usize {
        self.ensure_capacity_or_recreate(device, count, false)
    }

    pub(super) fn ensure_capacity_or_recreate(
        &mut self,
        device: &rune_gpu::Device,
        count: usize,
        force_recreate: bool,
    ) -> usize {
        if !force_recreate && count <= self.capacity {
            return self.capacity;
        }
        let target = if count <= self.capacity {
            self.capacity
        } else {
            let max_cap = (device.limits().max_buffer_size.min(u32::MAX as u64) / SLOT) as usize;
            count
                .checked_next_power_of_two()
                .unwrap_or(usize::MAX)
                .max(MAX_BACKDROP_BLURS)
                .min(max_cap)
                .max(self.capacity)
        };
        if (!force_recreate && target <= self.capacity) || target == 0 {
            return self.capacity;
        }
        self.uniforms = device.create_buffer(&rune_gpu::BufferDescriptor {
            label: Some("backdrop blur filter uniforms"),
            size: target as u64 * SLOT,
            usage: rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        }).into();
        self.capacity = target;
        self.result = None;
        self.result_pyramid_gen = 0;
        self.rotate_pending = false;
        self.capacity
    }

    pub fn ensure_result(
        &mut self,
        device: &rune_gpu::Device,
        pyramid_gen: u64,
        up0: &rune_gpu::TextureView,
        sampler: &rune_gpu::Sampler,
    ) {
        if self.result.is_some() && self.result_pyramid_gen == pyramid_gen {
            return;
        }
        self.result = Some(device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("backdrop blur filter result"),
            layout: &self.bind_layout,
            entries: &[
                rune_gpu::BindGroupEntry { binding: 0, resource: rune_gpu::BindingResource::TextureView(up0) },
                rune_gpu::BindGroupEntry { binding: 1, resource: rune_gpu::BindingResource::Sampler(sampler) },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: rune_gpu::BindingResource::Buffer(rune_gpu::BufferBinding {
                        buffer: &self.uniforms,
                        offset: 0,
                        size: rune_gpu::BufferSize::new(size_of::<BackdropCompositeUniform>() as u64),
                    }),
                },
            ],
        }));
        self.result_pyramid_gen = pyramid_gen;
    }

    /// Estimated retained Rust-heap capacity of CPU-side vectors on this [`BackdropFilterGpu`].
    #[inline]
    pub fn cpu_heap_bytes(&self) -> usize {
        self.composites.capacity() * size_of::<(rune_gpu::TextureFormat, FilterPipelines)>()
            + self.scratch.capacity()
            + self.pending_records.capacity() * size_of::<(usize, BackdropCompositeUniform)>()
    }

    pub fn drop_result(&mut self) {
        self.result = None;
        self.result_pyramid_gen = 0;
        self.scratch = Vec::new();
        self.pending_records = Vec::new();
    }
}
