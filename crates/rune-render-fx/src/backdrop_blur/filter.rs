//! Composable 5×4 sRGB [`ColorMatrix`](rune_core::ColorMatrix) vibrancy filter pass for
//! [`super::BackdropBlur`].
//!
//! Plain `BackdropBlur` records (identity `ColorMatrix`, `Instance::params[2] == 0.0`) stay on
//! the precompiled `backdrop_composite.wgsl` fast path with zero extra buffer writes, zero extra
//! bind groups, and unchanged Metal `.metallib` / DX12 `.dxbc` bytecode hashes. Filtered records
//! (`Instance::params[2] == BACKDROP_FILTER_PARAM`) lazily allocate [`BackdropFilterGpu`] and
//! evaluate the exact same straight-sRGB `ColorMatrix` math as `rune_core::ColorMatrix::apply_premul`
//! on the blurred backdrop sample before coverage/tint compositing.
use std::mem::size_of;

use rune_alloc::SmallBuf;

use super::*;

pub use rune_paint::backdrop_math::{
    BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw,
};

/// Filtered backdrop composite shader body appended to `clip.wgsl` (`CLIP_WGSL`).
///
/// Mirrors `backdrop_composite.wgsl` identically for vertex clipping, rounded-rect coverage, and
/// pyramid UV sampling, then evaluates the 5×4 straight-sRGB [`ColorMatrix`] in
/// [`BackdropCompositeUniform`] on the blurred backdrop sample (matching
/// `rune_core::ColorMatrix::apply_premul`) before multiplying by coverage.
#[cfg(all(not(target_arch = "wasm32"), not(all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks")))))]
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
/// Filtered backdrop composite shader body (pre-minified on `wasm32`, or `"b3:<64-hex>"` sentinel on lean native).
#[cfg(any(target_arch = "wasm32", all(any(all(target_vendor = "apple", feature = "metal-backend", not(feature = "metal-wgsl-compiler"), not(feature = "wgsl-compiler"), not(feature = "wgpu-metal-fallback")), all(target_os = "windows", not(feature = "wgsl-compiler")), all(any(target_os = "linux", target_os = "android"), not(feature = "wgsl-compiler"))), not(feature = "gles"), not(feature = "test-gpu-noop"), not(test), not(feature = "test-hooks"))))]
pub const FILTER_COMPOSITE_WGSL: &str = crate::fx_wgsl::BACKDROP_FILTER_COMPOSITE;

/// Full filtered composite shader: `clip.wgsl` followed by [`FILTER_COMPOSITE_WGSL`].
pub fn filter_composite_wgsl() -> String {
    crate::fx_wgsl::clip_with(FILTER_COMPOSITE_WGSL)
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
    let (_bind_layout, pipeline_layout) = BackdropFilterGpu::make_layouts(device, uber);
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
    pub(super) shrink_pending: bool,
}

impl BackdropFilterGpu {
    fn make_layouts(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
    ) -> (rune_gpu::BindGroupLayout, rune_gpu::PipelineLayout) {
        let bind_layout = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("backdrop blur filter"),
            entries: &filter_bind_entries(),
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("backdrop blur filter composite"),
            bind_group_layouts: &[Some(uber), Some(&bind_layout)],
            immediate_size: 0,
        });
        (bind_layout, pipeline_layout)
    }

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
        let (bind_layout, pipeline_layout) = Self::make_layouts(device, uber);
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
        let device_cache = crate::pipelines::cache::for_device(device);
        let mut seen: SmallBuf<rune_gpu::TextureFormat, 4> = SmallBuf::new();
        for &format in formats {
            if seen.iter().any(|f| *f == format) {
                continue;
            }
            seen.push(format);
            let _ = Self::build_composite_with_cache(
                device,
                uber_key,
                &bind_layout,
                &pipeline_layout,
                &mut shaders,
                &mut shaders_precompiled,
                format,
                device_cache.as_ref(),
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
            shrink_pending: false,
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
    fn build_composite_with_cache(
        device: &rune_gpu::Device,
        uber_key: crate::pipelines::cache::UberKey,
        bind_layout: &rune_gpu::BindGroupLayout,
        pipeline_layout: &rune_gpu::PipelineLayout,
        shaders_slot: &mut Option<crate::dxbc::Shaders>,
        shaders_precompiled: &mut bool,
        format: rune_gpu::TextureFormat,
        device_cache: Option<&crate::pipelines::cache::CacheHandle>,
    ) -> FilterPipelines {
        let precompiled_flag = crate::pipelines::cache::pass_precompiled();
        if let Some(c) = device_cache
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
            device_cache,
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
                if let Some(c) = device_cache {
                    c.put_backdrop_filter_pipeline(uber_key, format, precompiled_flag, pipelines.clone());
                }
                return pipelines;
            }
            let wgsl = filter_from_wgsl(device, &filter_composite_wgsl());
            if let Some(c) = device_cache {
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
        if let Some(c) = device_cache {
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
        let device_cache = crate::pipelines::cache::for_device(device);
        let pipelines = Self::build_composite_with_cache(
            device,
            self.uber_key,
            &self.bind_layout,
            &self.pipeline_layout,
            &mut self.shaders,
            precompiled,
            format,
            device_cache.as_ref(),
        );
        self.composites.push((format, pipelines));
    }

    pub fn ensure_capacity(&mut self, device: &rune_gpu::Device, count: usize) -> usize {
        self.ensure_capacity_or_recreate(device, count, false)
    }

    #[inline]
    pub(super) fn is_oversized(&self) -> bool {
        self.capacity > MAX_BACKDROP_BLURS
    }

    #[inline]
    pub(super) fn mark_shrink_pending(&mut self) {
        if self.capacity > MAX_BACKDROP_BLURS {
            self.shrink_pending = true;
        }
    }

    fn replace_uniforms(&mut self, device: &rune_gpu::Device, target: usize) {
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
        self.shrink_pending = false;
    }

    pub(super) fn shrink_to_initial(&mut self, device: &rune_gpu::Device) {
        if self.capacity <= MAX_BACKDROP_BLURS {
            self.shrink_pending = false;
            return;
        }
        if self.rotate_pending {
            self.shrink_pending = true;
            return;
        }
        self.replace_uniforms(device, MAX_BACKDROP_BLURS);
    }

    pub(super) fn ensure_capacity_or_recreate(
        &mut self,
        device: &rune_gpu::Device,
        count: usize,
        force_recreate: bool,
    ) -> usize {
        let target = if count > self.capacity {
            let max_cap = (device.limits().max_buffer_size.min(u32::MAX as u64) / SLOT) as usize;
            count
                .checked_next_power_of_two()
                .unwrap_or(usize::MAX)
                .max(MAX_BACKDROP_BLURS)
                .min(max_cap)
                .max(self.capacity)
        } else if self.shrink_pending {
            super::plan::pending_uniform_slab_capacity(count, self.capacity, MAX_BACKDROP_BLURS)
        } else {
            super::plan::shrink_uniform_slab_capacity(count, self.capacity, MAX_BACKDROP_BLURS)
        };
        if target == 0 || (!force_recreate && target == self.capacity) {
            if target == self.capacity {
                self.shrink_pending = false;
            }
            return self.capacity;
        }
        self.replace_uniforms(device, target);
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

/// Uncached [`BackdropFilterGpu`] composite pipelines built inside an effect-warm error scope and
/// published into `DevicePipelineCache` only after validation succeeds, with temporary shader
/// modules dropped and zero GPU buffers or textures allocated.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct WarmedBackdropFilter {
    uber_key: crate::pipelines::cache::UberKey,
    precompiled_flag: bool,
    base: Option<crate::pipelines::cache::BackdropFilterBase>,
    pipelines: SmallBuf<(rune_gpu::TextureFormat, FilterPipelines), 2>,
}

#[cfg(not(target_arch = "wasm32"))]
impl WarmedBackdropFilter {
    /// Builds missing filtered backdrop-blur composite pipelines for `format` (and `layer_format`
    /// when distinct) without mutating `DevicePipelineCache`, stopping between steps if cancelled.
    pub(crate) fn build_uncached(
        device: &rune_gpu::Device,
        uber: &rune_gpu::BindGroupLayout,
        uber_key: crate::pipelines::cache::UberKey,
        format: rune_gpu::TextureFormat,
        layer_format: rune_gpu::TextureFormat,
        cancelled: &dyn Fn() -> bool,
    ) -> Self {
        use crate::pipelines::cache;
        let precompiled_flag = cache::pass_precompiled();
        let empty = || Self { uber_key, precompiled_flag, base: None, pipelines: SmallBuf::new() };
        let Some(device_cache) = cache::for_device(device) else {
            return empty();
        };
        let mut formats: SmallBuf<rune_gpu::TextureFormat, 2> = SmallBuf::new();
        if !cancelled()
            && device_cache.get_backdrop_filter_pipeline(uber_key, format, precompiled_flag).is_none()
        {
            formats.push(format);
        }
        if layer_format != format
            && !cancelled()
            && device_cache.get_backdrop_filter_pipeline(uber_key, layer_format, precompiled_flag).is_none()
        {
            formats.push(layer_format);
        }
        if formats.is_empty() {
            return empty();
        }
        let cached_base = device_cache.get_backdrop_filter_base(uber_key, precompiled_flag);
        let base_missing = cached_base.is_none();
        let (bind_layout, pipeline_layout, mut shaders, mut shaders_precompiled) = match cached_base {
            Some(b) => (b.bind_layout, b.pipeline_layout, b.shaders, b.shaders_precompiled),
            None => {
                let (bind_layout, pipeline_layout) = BackdropFilterGpu::make_layouts(device, uber);
                (bind_layout, pipeline_layout, None, false)
            }
        };
        let mut pipelines = SmallBuf::new();
        for fmt in formats {
            if cancelled() {
                return empty();
            }
            let pair = BackdropFilterGpu::build_composite_with_cache(
                device,
                uber_key,
                &bind_layout,
                &pipeline_layout,
                &mut shaders,
                &mut shaders_precompiled,
                fmt,
                None,
            );
            pipelines.push((fmt, pair));
        }
        drop(shaders);
        let base = base_missing.then_some(cache::BackdropFilterBase {
            bind_layout,
            pipeline_layout,
            shaders: None,
            shaders_precompiled: false,
        });
        Self { uber_key, precompiled_flag, base, pipelines }
    }

    /// Publishes validated layouts (`shaders: None`) and composite pipelines into
    /// `DevicePipelineCache` without overwriting entries an earlier frame already stored.
    pub(crate) fn publish(self, device: &rune_gpu::Device) {
        let Some(device_cache) = crate::pipelines::cache::for_device(device) else {
            return;
        };
        if let Some(base) = self.base
            && device_cache.get_backdrop_filter_base(self.uber_key, self.precompiled_flag).is_none()
        {
            device_cache.put_backdrop_filter_base(self.uber_key, self.precompiled_flag, base);
        }
        for (fmt, pair) in self.pipelines {
            if device_cache.get_backdrop_filter_pipeline(self.uber_key, fmt, self.precompiled_flag).is_none() {
                device_cache.put_backdrop_filter_pipeline(self.uber_key, fmt, self.precompiled_flag, pair);
            }
        }
    }
}
