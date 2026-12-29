//! Uniform ABI, WGSL shader sources, custom-pass define composition, and `(shader_hash,
//! variant_hash, format)` render-pipeline cache (never keyed on uniform values).

use super::lut::{FNV1A_OFFSET_BASIS, fnv1a_update};
use super::params::CustomPass;
use super::config::GradeError;
// `PipelineKey` is an internal hash triple: Fx hashing on a trusted key.
use rune_core::HashMap;
use std::num::NonZeroU64;

include!("wgsl_gen.rs.inc");

const PASS_SINGLE_HASH: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_SINGLE_WGSL.as_bytes());
const PASS_LUT_HASH: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_LUT_WGSL.as_bytes());
const PASS_DUAL_HASH: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_DUAL_WGSL.as_bytes());
const PASS_EXTERNAL_HASH: u64 = fnv1a_update(FNV1A_OFFSET_BASIS, PASS_EXTERNAL_WGSL.as_bytes());

/// Default bounded capacity for compiled render pipelines inside [`PipelineCache`].
pub const DEFAULT_MAX_PIPELINES: usize = 128;

/// Shared 80-byte std140/WGSL uniform block used by every built-in and custom grading pass.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct PassUniforms {
    pub(crate) v0: [f32; 4],
    pub(crate) v1: [f32; 4],
    pub(crate) v2: [f32; 4],
    pub(crate) v3: [f32; 4],
    pub(crate) u0: [u32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<PassUniforms>() == 80);
    assert!(std::mem::offset_of!(PassUniforms, v0) == 0);
    assert!(std::mem::offset_of!(PassUniforms, v1) == 16);
    assert!(std::mem::offset_of!(PassUniforms, v2) == 32);
    assert!(std::mem::offset_of!(PassUniforms, v3) == 48);
    assert!(std::mem::offset_of!(PassUniforms, u0) == 64);
};

impl PassUniforms {
    #[inline]
    pub(crate) const fn to_words(&self) -> [u32; 20] {
        [
            self.v0[0].to_bits(), self.v0[1].to_bits(), self.v0[2].to_bits(), self.v0[3].to_bits(),
            self.v1[0].to_bits(), self.v1[1].to_bits(), self.v1[2].to_bits(), self.v1[3].to_bits(),
            self.v2[0].to_bits(), self.v2[1].to_bits(), self.v2[2].to_bits(), self.v2[3].to_bits(),
            self.v3[0].to_bits(), self.v3[1].to_bits(), self.v3[2].to_bits(), self.v3[3].to_bits(),
            self.u0[0], self.u0[1], self.u0[2], self.u0[3],
        ]
    }
}

pub(crate) const UNIFORM_SIZE_BYTES: u64 = std::mem::size_of::<PassUniforms>() as u64;

/// 32-byte std140/WGSL uniform block bound at `@binding(6)` only for temporal [`CustomPass`]
/// stages (`history_frames > 0`), leaving the 80-byte [`PassUniforms`] ABI and all precompiled
/// built-in shader archives untouched.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct TemporalUniforms {
    /// `[pts, prev_pts, frame_duration, phase]`.
    pub(crate) timing: [f32; 4],
    /// `[frame_index, history_count, 0, 0]`.
    pub(crate) temporal_meta: [u32; 4],
}

const _: () = {
    assert!(std::mem::size_of::<TemporalUniforms>() == 32);
    assert!(std::mem::size_of::<TemporalUniforms>() <= std::mem::size_of::<PassUniforms>());
    assert!(std::mem::offset_of!(TemporalUniforms, timing) == 0);
    assert!(std::mem::offset_of!(TemporalUniforms, temporal_meta) == 16);
};

impl TemporalUniforms {
    #[inline]
    pub(crate) const fn to_words(&self) -> [u32; 8] {
        [
            self.timing[0].to_bits(),
            self.timing[1].to_bits(),
            self.timing[2].to_bits(),
            self.timing[3].to_bits(),
            self.temporal_meta[0],
            self.temporal_meta[1],
            self.temporal_meta[2],
            self.temporal_meta[3],
        ]
    }
}

pub(crate) const TEMPORAL_UNIFORM_SIZE_BYTES: u64 = std::mem::size_of::<TemporalUniforms>() as u64;

/// Pipeline cache key derived solely from `(shader_hash, variant_hash, format)` — never from
/// runtime uniform values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PipelineKey {
    /// Content hash of the WGSL shader module source.
    pub shader_hash: u64,
    /// Hash of the structural pass entry point / compile-time defines.
    pub variant_hash: u64,
    /// Color attachment format of the target pass (`Rgba16Float`, surface format, etc.).
    pub format: rune_gpu::TextureFormat,
}

impl PipelineKey {
    /// Builds the cache key for a built-in grading pass in `O(1)` from precomputed hashes.
    #[must_use]
    pub fn for_builtin(pass: BuiltInPass, format: rune_gpu::TextureFormat) -> Self {
        Self { shader_hash: pass.shader_hash(), variant_hash: pass.variant_hash(), format }
    }

    /// Builds the cache key for a [`CustomPass`], hashing only WGSL source, canonical sorted
    /// defines, and target format (never [`CustomPass::params`]).
    #[must_use]
    pub fn for_custom(custom: &CustomPass, format: rune_gpu::TextureFormat) -> Self {
        Self {
            shader_hash: custom.shader_hash(),
            variant_hash: custom.variant_hash(),
            format,
        }
    }
}

/// Statistics for compiled pipeline caching and reuse.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineCacheStats {
    /// Pipelines currently resident in cache.
    pub cached_pipelines: usize,
    /// Total shader/pipeline compilations performed.
    pub compiles: u64,
    /// Total pass executions served from cache without recompilation.
    pub hits: u64,
    /// Total cached pipelines evicted when exceeding the cache cap.
    pub evictions: u64,
}

/// Built-in fragment pass variants mapped onto fixed bind-group layouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BuiltInPass {
    Blit,
    Primary,
    Cdl,
    LutTrilinear,
    LutTetrahedral,
    Grain,
    Blur,
    Wipe,
    Ingest,
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LayoutKind {
    Single,
    Lut,
    Dual,
    External,
}

impl BuiltInPass {
    const fn shader_hash(self) -> u64 {
        match self {
            Self::Blit | Self::Primary | Self::Cdl | Self::Grain | Self::Blur => PASS_SINGLE_HASH,
            Self::LutTrilinear | Self::LutTetrahedral => PASS_LUT_HASH,
            Self::Wipe | Self::Ingest => PASS_DUAL_HASH,
            Self::External => PASS_EXTERNAL_HASH,
        }
    }

    const fn variant_hash(self) -> u64 {
        const fn hash(pass: BuiltInPass) -> u64 {
            fnv1a_update(FNV1A_OFFSET_BASIS, pass.entry_point().as_bytes())
        }
        match self {
            Self::Blit => const { hash(Self::Blit) },
            Self::Primary => const { hash(Self::Primary) },
            Self::Cdl => const { hash(Self::Cdl) },
            Self::LutTrilinear => const { hash(Self::LutTrilinear) },
            Self::LutTetrahedral => const { hash(Self::LutTetrahedral) },
            Self::Grain => const { hash(Self::Grain) },
            Self::Blur => const { hash(Self::Blur) },
            Self::Wipe => const { hash(Self::Wipe) },
            Self::Ingest => const { hash(Self::Ingest) },
            Self::External => const { hash(Self::External) },
        }
    }

    const fn entry_point(self) -> &'static str {
        match self {
            Self::Blit => "fs_blit",
            Self::Primary => "fs_primary",
            Self::Cdl => "fs_cdl",
            Self::LutTrilinear => "fs_lut_trilinear",
            Self::LutTetrahedral => "fs_lut_tetrahedral",
            Self::Grain => "fs_grain",
            Self::Blur => "fs_blur",
            Self::Wipe => "fs_wipe",
            Self::Ingest => "fs_ingest",
            Self::External => "fs_external",
        }
    }

    const fn layout_kind(self) -> LayoutKind {
        match self {
            Self::Blit | Self::Primary | Self::Cdl | Self::Grain | Self::Blur => LayoutKind::Single,
            Self::LutTrilinear | Self::LutTetrahedral => LayoutKind::Lut,
            Self::Wipe | Self::Ingest => LayoutKind::Dual,
            Self::External => LayoutKind::External,
        }
    }
}

struct CachedPipeline {
    pipeline: rune_gpu::RenderPipeline,
    last_used: u64,
}

/// Device-scoped bind-group layouts, lazy WGSL shader modules, and LRU render-pipeline cache
/// keyed strictly by [`PipelineKey`].
pub(crate) struct PipelineCache {
    pub(crate) single_bgl: rune_gpu::BindGroupLayout,
    pub(crate) lut_bgl: rune_gpu::BindGroupLayout,
    pub(crate) dual_bgl: rune_gpu::BindGroupLayout,
    external_bgl: Option<rune_gpu::BindGroupLayout>,
    temporal_bgl: Option<rune_gpu::BindGroupLayout>,
    single_pl: rune_gpu::PipelineLayout,
    lut_pl: rune_gpu::PipelineLayout,
    dual_pl: rune_gpu::PipelineLayout,
    external_pl: Option<rune_gpu::PipelineLayout>,
    temporal_pl: Option<rune_gpu::PipelineLayout>,
    single_shader: Option<rune_gpu::ShaderModule>,
    lut_shader: Option<rune_gpu::ShaderModule>,
    dual_shader: Option<rune_gpu::ShaderModule>,
    external_shader: Option<rune_gpu::ShaderModule>,
    entries: HashMap<PipelineKey, CachedPipeline>,
    max_entries: usize,
    stamp: u64,
    compiles: u64,
    hits: u64,
    evictions: u64,
}

impl PipelineCache {
    pub(crate) fn new(device: &rune_gpu::Device, max_entries: usize) -> Self {
        let min_uniform = NonZeroU64::new(UNIFORM_SIZE_BYTES);
        let uniform_entry = rune_gpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Buffer {
                ty: rune_gpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: min_uniform,
            },
            count: None,
        };
        let tex2d = |binding| rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                view_dimension: rune_gpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let tex3d = |binding| rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Texture {
                sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
                view_dimension: rune_gpu::TextureViewDimension::D3,
                multisampled: false,
            },
            count: None,
        };
        let smp = |binding| rune_gpu::BindGroupLayoutEntry {
            binding,
            visibility: rune_gpu::ShaderStages::FRAGMENT,
            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
            count: None,
        };

        let single_bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("grade single bgl"),
            entries: &[uniform_entry, tex2d(1), smp(2)],
        });
        let lut_bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("grade lut bgl"),
            entries: &[uniform_entry, tex2d(1), smp(2), tex3d(3), smp(4)],
        });
        let dual_bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("grade dual bgl"),
            entries: &[uniform_entry, tex2d(1), tex2d(2), smp(3)],
        });

        let make_pl = |label, bgl: &rune_gpu::BindGroupLayout| {
            device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(bgl)],
                immediate_size: 0,
            })
        };
        let single_pl = make_pl("grade single pl", &single_bgl);
        let lut_pl = make_pl("grade lut pl", &lut_bgl);
        let dual_pl = make_pl("grade dual pl", &dual_bgl);

        Self {
            single_bgl,
            lut_bgl,
            dual_bgl,
            external_bgl: None,
            temporal_bgl: None,
            single_pl,
            lut_pl,
            dual_pl,
            external_pl: None,
            temporal_pl: None,
            single_shader: None,
            lut_shader: None,
            dual_shader: None,
            external_shader: None,
            entries: HashMap::default(),
            max_entries: max_entries.max(1),
            stamp: 0,
            compiles: 0,
            hits: 0,
            evictions: 0,
        }
    }

    pub(crate) fn stats(&self) -> PipelineCacheStats {
        PipelineCacheStats {
            cached_pipelines: self.entries.len(),
            compiles: self.compiles,
            hits: self.hits,
            evictions: self.evictions,
        }
    }

    pub(crate) fn get_builtin(
        &mut self,
        device: &rune_gpu::Device,
        pass: BuiltInPass,
        format: rune_gpu::TextureFormat,
    ) -> Result<rune_gpu::RenderPipeline, GradeError> {
        if pass == BuiltInPass::External {
            return self.get_external(device, format).map(|(_, pipe)| pipe);
        }
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let key = PipelineKey::for_builtin(pass, format);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = stamp;
            self.hits = self.hits.saturating_add(1);
            return Ok(entry.pipeline.clone());
        }

        let module = match pass.layout_kind() {
            LayoutKind::Single => self.single_shader.get_or_insert_with(|| {
                compile_module(device, "grade single", PASS_SINGLE_WGSL)
            }),
            LayoutKind::Lut => {
                self.lut_shader.get_or_insert_with(|| compile_module(device, "grade lut", PASS_LUT_WGSL))
            }
            LayoutKind::Dual | LayoutKind::External => {
                self.dual_shader.get_or_insert_with(|| compile_module(device, "grade dual", PASS_DUAL_WGSL))
            }
        };
        let layout = match pass.layout_kind() {
            LayoutKind::Single => &self.single_pl,
            LayoutKind::Lut => &self.lut_pl,
            LayoutKind::Dual | LayoutKind::External => &self.dual_pl,
        };
        let pipeline = build_render_pipeline(
            device,
            layout,
            module,
            pass.entry_point(),
            format,
            pass.entry_point(),
        );
        self.insert(key, pipeline.clone(), stamp);
        Ok(pipeline)
    }

    pub(crate) fn get_external(
        &mut self,
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<(rune_gpu::BindGroupLayout, rune_gpu::RenderPipeline), GradeError> {
        if !device.features().contains(rune_gpu::Features::EXTERNAL_TEXTURE) {
            return Err(GradeError::ExternalTextureFailed(
                "rune_gpu::Features::EXTERNAL_TEXTURE is not enabled on this device".into(),
            ));
        }
        let bgl = self
            .external_bgl
            .get_or_insert_with(|| {
                device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
                    label: Some("grade external bgl"),
                    entries: &[
                        rune_gpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: rune_gpu::ShaderStages::FRAGMENT,
                            ty: rune_gpu::BindingType::Buffer {
                                ty: rune_gpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: NonZeroU64::new(UNIFORM_SIZE_BYTES),
                            },
                            count: None,
                        },
                        rune_gpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: rune_gpu::ShaderStages::FRAGMENT,
                            ty: rune_gpu::BindingType::ExternalTexture,
                            count: None,
                        },
                        rune_gpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: rune_gpu::ShaderStages::FRAGMENT,
                            ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                    ],
                })
            })
            .clone();
        let pl = self
            .external_pl
            .get_or_insert_with(|| {
                device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("grade external pl"),
                    bind_group_layouts: &[Some(&bgl)],
                    immediate_size: 0,
                })
            })
            .clone();

        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let key = PipelineKey::for_builtin(BuiltInPass::External, format);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = stamp;
            self.hits = self.hits.saturating_add(1);
            return Ok((bgl, entry.pipeline.clone()));
        }
        let module = self.external_shader.get_or_insert_with(|| {
            compile_module(device, "grade external", PASS_EXTERNAL_WGSL)
        });
        let pipeline = build_render_pipeline(
            device,
            &pl,
            module,
            BuiltInPass::External.entry_point(),
            format,
            BuiltInPass::External.entry_point(),
        );
        self.insert(key, pipeline.clone(), stamp);
        Ok((bgl, pipeline))
    }

    pub(crate) fn get_custom(
        &mut self,
        device: &rune_gpu::Device,
        custom: &CustomPass,
        format: rune_gpu::TextureFormat,
        defines_validated: bool,
    ) -> Result<rune_gpu::RenderPipeline, GradeError> {
        if !defines_validated {
            validate_custom_defines(&custom.defines)?;
        }
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let key = PipelineKey::for_custom(custom, format);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = stamp;
            self.hits = self.hits.saturating_add(1);
            return Ok(entry.pipeline.clone());
        }

        let source = compose_custom_wgsl(custom)?;
        let module = compile_module(device, "grade custom", &source);
        let pipeline = build_render_pipeline(
            device,
            &self.dual_pl,
            &module,
            "fs_custom",
            format,
            "grade custom",
        );
        self.insert(key, pipeline.clone(), stamp);
        Ok(pipeline)
    }

    pub(crate) fn get_custom_temporal(
        &mut self,
        device: &rune_gpu::Device,
        custom: &CustomPass,
        format: rune_gpu::TextureFormat,
        defines_validated: bool,
    ) -> Result<(rune_gpu::BindGroupLayout, rune_gpu::RenderPipeline), GradeError> {
        if !defines_validated {
            validate_custom_defines(&custom.defines)?;
        }
        let bgl = self
            .temporal_bgl
            .get_or_insert_with(|| create_temporal_bgl(device))
            .clone();
        let pl = self
            .temporal_pl
            .get_or_insert_with(|| {
                device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
                    label: Some("grade temporal pl"),
                    bind_group_layouts: &[Some(&bgl)],
                    immediate_size: 0,
                })
            })
            .clone();
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let key = PipelineKey::for_custom(custom, format);
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_used = stamp;
            self.hits = self.hits.saturating_add(1);
            return Ok((bgl, entry.pipeline.clone()));
        }

        let source = compose_custom_wgsl(custom)?;
        let module = compile_module(device, "grade custom temporal", &source);
        let pipeline = build_render_pipeline(
            device,
            &pl,
            &module,
            "fs_custom",
            format,
            "grade custom temporal",
        );
        self.insert(key, pipeline.clone(), stamp);
        Ok((bgl, pipeline))
    }

    fn insert(&mut self, key: PipelineKey, pipeline: rune_gpu::RenderPipeline, stamp: u64) {
        if self.entries.len() >= self.max_entries
            && !self.entries.contains_key(&key)
            && let Some(victim) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| *k)
        {
            self.entries.remove(&victim);
            self.evictions = self.evictions.saturating_add(1);
        }
        self.entries.insert(key, CachedPipeline { pipeline, last_used: stamp });
        self.compiles = self.compiles.saturating_add(1);
    }
}

pub(crate) fn validate_custom_defines(defines: &[(String, String)]) -> Result<(), GradeError> {
    for (name, value) in defines {
        if name.is_empty() || name.len() > 64 {
            return Err(GradeError::InvalidCustomShader(format!(
                "invalid define identifier length: {name:?}"
            )));
        }
        let bytes = name.as_bytes();
        let valid_first = bytes[0].is_ascii_alphabetic() || bytes[0] == b'_';
        let valid_rest = bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_');
        if !valid_first || !valid_rest {
            return Err(GradeError::InvalidCustomShader(format!(
                "invalid WGSL define identifier: {name:?}"
            )));
        }
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.len() > 64
            || trimmed.contains(';')
            || trimmed.contains('{')
            || trimmed.contains('}')
            || trimmed.contains('\n')
            || trimmed.contains('\r')
            || trimmed.contains("//")
            || trimmed.contains("/*")
        {
            return Err(GradeError::InvalidCustomShader(format!(
                "invalid WGSL define value for {name}: {value:?}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn compose_custom_wgsl(custom: &CustomPass) -> Result<String, GradeError> {
    validate_custom_defines(&custom.defines)?;
    let mut sorted: Vec<(&str, &str)> =
        custom.defines.iter().map(|(k, v)| (k.as_str(), v.trim())).collect();
    rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| a < b);

    let mut out = String::with_capacity(custom.wgsl.len() + 768);
    for (name, value) in sorted {
        out.push_str("const ");
        out.push_str(name);
        out.push_str(" = ");
        out.push_str(value);
        out.push_str(";\n");
    }
    out.push_str(
        r#"
struct PassUniforms {
    v0: vec4<f32>,
    v1: vec4<f32>,
    v2: vec4<f32>,
    v3: vec4<f32>,
    u0: vec4<u32>,
};
@group(0) @binding(0) var<uniform> u: PassUniforms;
@group(0) @binding(1) var t_a: texture_2d<f32>;
@group(0) @binding(2) var t_b: texture_2d<f32>;
@group(0) @binding(3) var s_lin: sampler;
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};
@vertex fn vs_main(@builtin(vertex_index) vi: u32) -> VsOut {
    let x = f32((vi << 1u) & 2u);
    let y = f32(vi & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}
fn grade_sample(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t_a, s_lin, uv, 0.0);
}
fn grade_sample_secondary(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t_b, s_lin, uv, 0.0);
}
fn grade_source_size() -> vec2<f32> {
    return vec2<f32>(textureDimensions(t_a));
}
fn grade_texel_size() -> vec2<f32> {
    return vec2<f32>(1.0) / max(grade_source_size(), vec2<f32>(1.0));
}
fn grade_output_size() -> vec2<f32> {
    return vec2<f32>(f32(u.u0.x), f32(u.u0.y));
}
"#,
    );
    let depth = custom.clamped_history_frames();
    if depth > 0 {
        out.push_str(
            r#"
struct TemporalUniforms {
    timing: vec4<f32>,
    temporal_meta: vec4<u32>,
};
@group(0) @binding(4) var t_prev: texture_2d<f32>;
@group(0) @binding(5) var t_prev2: texture_2d<f32>;
@group(0) @binding(6) var<uniform> u_temporal: TemporalUniforms;
fn grade_sample_prev(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t_prev, s_lin, uv, 0.0);
}
fn grade_sample_prev2(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(t_prev2, s_lin, uv, 0.0);
}
fn grade_frame_index() -> u32 {
    return u_temporal.temporal_meta.x;
}
fn grade_pts() -> f32 {
    return u_temporal.timing.x;
}
fn grade_prev_pts() -> f32 {
    return u_temporal.timing.y;
}
fn grade_frame_duration() -> f32 {
    return u_temporal.timing.z;
}
fn grade_phase() -> f32 {
    return u_temporal.timing.w;
}
"#,
        );
        if depth == 1 {
            out.push_str("fn grade_history_count() -> u32 { return min(u_temporal.temporal_meta.y, 1u); }\n");
        } else {
            out.push_str("fn grade_history_count() -> u32 { return u_temporal.temporal_meta.y; }\n");
        }
    }
    out.push_str(&custom.wgsl);
    out.push_str(
        r#"
@fragment fn fs_custom(in: VsOut) -> @location(0) vec4<f32> {
    let primary = textureSampleLevel(t_a, s_lin, in.uv, 0.0);
    let secondary = textureSampleLevel(t_b, s_lin, in.uv, 0.0);
    let params = array<vec4<f32>, 4>(u.v0, u.v1, u.v2, u.v3);
    return grade_custom(primary, secondary, in.uv, params);
}
"#,
    );
    Ok(out)
}

fn create_temporal_bgl(device: &rune_gpu::Device) -> rune_gpu::BindGroupLayout {
    let uniform = |binding, size| rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Buffer {
            ty: rune_gpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: NonZeroU64::new(size),
        },
        count: None,
    };
    let tex2d = |binding| rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Texture {
            sample_type: rune_gpu::TextureSampleType::Float { filterable: true },
            view_dimension: rune_gpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let sampler = rune_gpu::BindGroupLayoutEntry {
        binding: 3,
        visibility: rune_gpu::ShaderStages::FRAGMENT,
        ty: rune_gpu::BindingType::Sampler(rune_gpu::SamplerBindingType::Filtering),
        count: None,
    };
    device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
        label: Some("grade temporal bgl"),
        entries: &[
            uniform(0, UNIFORM_SIZE_BYTES),
            tex2d(1),
            tex2d(2),
            sampler,
            tex2d(4),
            tex2d(5),
            uniform(6, TEMPORAL_UNIFORM_SIZE_BYTES),
        ],
    })
}

fn compile_module(device: &rune_gpu::Device, label: &str, wgsl: &str) -> rune_gpu::ShaderModule {
    super::dxbc_archive::register_builtin_library();
    super::spv_archive::register_builtin_library();
    crate::register_wgsl_compiler();
    device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
        label: Some(label),
        source: rune_gpu::ShaderSource::Wgsl(wgsl.into()),
    })
}

fn build_render_pipeline(
    device: &rune_gpu::Device,
    layout: &rune_gpu::PipelineLayout,
    module: &rune_gpu::ShaderModule,
    fragment_entry: &str,
    format: rune_gpu::TextureFormat,
    label: &str,
) -> rune_gpu::RenderPipeline {
    device.create_render_pipeline(&rune_gpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: rune_gpu::VertexState {
            module,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: rune_gpu::PrimitiveState {
            topology: rune_gpu::PrimitiveTopology::TriangleList,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(rune_gpu::FragmentState {
            module,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(rune_gpu::ColorTargetState {
                format,
                blend: None,
                write_mask: rune_gpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}