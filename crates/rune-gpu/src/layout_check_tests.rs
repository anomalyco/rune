//! Unit and live-device tests for explicit `PipelineLayout` binding validation against statically
//! reachable WGSL entry-point bindings (#14068).

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use rune_wgsl::ast::{AccessMode, AddressSpace};
use rune_wgsl::{
    Scalar, Type, ValidatedModule, WgslCapabilities, WgslStage, parse_and_validate_with_caps,
};

use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, SamplerBindingType, ShaderStages,
    StorageTextureAccess, TextureFormat, TextureSampleType, TextureViewDimension,
};
use crate::wgsl_hooks::{
    HookBinding, HookBindingKind, HookShaderStage, HookStorageAccess, HookTextureDimension,
    HookTextureSampleType, ParsedWgsl, WgslBindingHookTable, install_wgsl_binding_hooks,
    validate_parsed_stage_bindings, validate_source_stage_bindings,
};

const fn map_stage(stage: HookShaderStage) -> WgslStage {
    match stage {
        HookShaderStage::Vertex => WgslStage::Vertex,
        HookShaderStage::Fragment => WgslStage::Fragment,
        HookShaderStage::Compute => WgslStage::Compute,
    }
}

const fn map_sample_type(scalar: Scalar) -> Option<HookTextureSampleType> {
    match scalar {
        Scalar::F32 | Scalar::F16 => Some(HookTextureSampleType::Float),
        Scalar::I32 => Some(HookTextureSampleType::Sint),
        Scalar::U32 => Some(HookTextureSampleType::Uint),
        Scalar::Bool => None,
    }
}

fn map_binding_kind(
    space: AddressSpace,
    access: Option<AccessMode>,
    ty: &Type,
) -> Option<(HookBindingKind, Option<u32>)> {
    match space {
        AddressSpace::Uniform => Some((HookBindingKind::UniformBuffer, None)),
        AddressSpace::Storage => {
            let read_only = !matches!(access, Some(AccessMode::Write | AccessMode::ReadWrite));
            Some((HookBindingKind::StorageBuffer { read_only }, None))
        }
        AddressSpace::Handle => {
            let (inner, array_len) = match ty {
                Type::BindingArray { elem, len } => (elem.as_ref(), Some(*len)),
                other => (other, None),
            };
            let kind = match inner {
                Type::Sampler => HookBindingKind::Sampler,
                Type::SamplerComparison => HookBindingKind::ComparisonSampler,
                Type::Texture2d(s) => HookBindingKind::SampledTexture {
                    sample_type: map_sample_type(*s)?,
                    dimension: HookTextureDimension::D2,
                },
                Type::Texture2dArray(s) => HookBindingKind::SampledTexture {
                    sample_type: map_sample_type(*s)?,
                    dimension: HookTextureDimension::D2Array,
                },
                Type::Texture3d(s) => HookBindingKind::SampledTexture {
                    sample_type: map_sample_type(*s)?,
                    dimension: HookTextureDimension::D3,
                },
                Type::TextureCube(s) => HookBindingKind::SampledTexture {
                    sample_type: map_sample_type(*s)?,
                    dimension: HookTextureDimension::CubeOrArray,
                },
                Type::TextureDepth2d => HookBindingKind::SampledTexture {
                    sample_type: HookTextureSampleType::Depth,
                    dimension: HookTextureDimension::AnyDepth,
                },
                Type::TextureStorage2d { access, .. } => HookBindingKind::StorageTexture {
                    access: match access {
                        AccessMode::Read => HookStorageAccess::ReadOnly,
                        AccessMode::Write => HookStorageAccess::WriteOnly,
                        AccessMode::ReadWrite => HookStorageAccess::ReadWrite,
                    },
                },
                Type::TextureExternal => HookBindingKind::ExternalTexture,
                _ => return None,
            };
            Some((kind, array_len))
        }
        _ => None,
    }
}

fn reflect_module(
    module: &ValidatedModule,
    stage: HookShaderStage,
    entry_point: Option<&str>,
) -> Result<Vec<HookBinding>, String> {
    let wgsl_stage = map_stage(stage);
    let name = match entry_point {
        Some(name) => {
            let ep = module.entry_point(name).ok_or_else(|| format!("missing '{name}'"))?;
            if ep.stage != wgsl_stage {
                return Err(format!("stage mismatch for '{name}'"));
            }
            name
        }
        None => {
            let mut eps = module.entry_points().iter().filter(|e| e.stage == wgsl_stage);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => ep.name.as_str(),
                _ => return Err(format!("no single {stage:?} entry point")),
            }
        }
    };
    let globals = module.entry_point_bindings(name).ok_or_else(|| format!("missing '{name}'"))?;
    Ok(globals
        .into_iter()
        .filter_map(|g| {
            let (group, binding) = (g.group?, g.binding?);
            let (kind, array_len) = map_binding_kind(g.space, g.access, &g.ty)?;
            Some(HookBinding { group, binding, kind, array_len })
        })
        .collect())
}

fn reflect_parsed_hook(
    parsed: &ParsedWgsl,
    stage: HookShaderStage,
    entry_point: Option<&str>,
) -> Result<Vec<HookBinding>, String> {
    let module = parsed.downcast_ref::<ValidatedModule>().ok_or_else(|| "unexpected IR".to_owned())?;
    reflect_module(module, stage, entry_point)
}

fn reflect_source_hook(
    source: &str,
    stage: HookShaderStage,
    entry_point: Option<&str>,
) -> Result<Vec<HookBinding>, String> {
    let module =
        parse_and_validate_with_caps(source, WgslCapabilities::all()).map_err(|e| e.to_string())?;
    reflect_module(&module, stage, entry_point)
}

pub(crate) fn install_test_binding_hooks() -> bool {
    install_wgsl_binding_hooks(WgslBindingHookTable {
        reflect_parsed: reflect_parsed_hook,
        reflect_source: reflect_source_hook,
    })
}

fn uniform(binding: u32, visibility: ShaderStages) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn storage(binding: u32, visibility: ShaderStages, read_only: bool) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Storage { read_only },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn tex(
    binding: u32,
    visibility: ShaderStages,
    sample_type: TextureSampleType,
    view_dimension: TextureViewDimension,
    multisampled: bool,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::Texture { sample_type, view_dimension, multisampled },
        count: None,
    }
}

fn sampler(binding: u32, visibility: ShaderStages, ty: SamplerBindingType) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry { binding, visibility, ty: BindingType::Sampler(ty), count: None }
}

fn storage_tex(
    binding: u32,
    visibility: ShaderStages,
    access: StorageTextureAccess,
) -> BindGroupLayoutEntry {
    BindGroupLayoutEntry {
        binding,
        visibility,
        ty: BindingType::StorageTexture {
            access,
            format: TextureFormat::Rgba8Unorm,
            view_dimension: TextureViewDimension::D2,
        },
        count: None,
    }
}

fn check(
    wgsl: &str,
    stage: HookShaderStage,
    entry_point: Option<&str>,
    groups: &[Option<&[BindGroupLayoutEntry]>],
) -> Result<(), String> {
    let _installed = install_test_binding_hooks();
    let parsed: ParsedWgsl = Box::new(
        parse_and_validate_with_caps(wgsl, WgslCapabilities::all()).expect("valid test WGSL"),
    );
    let from_parsed = validate_parsed_stage_bindings(&parsed, stage, entry_point, |g| {
        groups.get(g as usize).copied().flatten()
    });
    let from_source = validate_source_stage_bindings(wgsl, stage, entry_point, |g| {
        groups.get(g as usize).copied().flatten()
    });
    assert_eq!(from_parsed, from_source, "parsed and source validation must agree");
    from_parsed
}

#[test]
fn validates_single_global_missing_group_sparse_hole_and_missing_binding() {
    let single = "@group(0) @binding(0) var<uniform> u: vec4<f32>;\n\
                  @fragment fn fs() -> @location(0) vec4<f32> { return u; }";
    let err = check(single, HookShaderStage::Fragment, None, &[]).expect_err("empty layout");
    assert!(err.contains("fragment") && err.contains("@group(0) @binding(0)"), "{err}");

    let err = check(single, HookShaderStage::Fragment, Some("fs"), &[Some(&[])])
        .expect_err("missing binding");
    assert!(err.contains("fragment") && err.contains("@group(0) @binding(0)"), "{err}");

    let g0 = [uniform(0, ShaderStages::FRAGMENT)];
    assert!(check(single, HookShaderStage::Fragment, None, &[Some(&g0)]).is_ok());

    let sparse = "@group(1) @binding(2) var<uniform> u: vec4<f32>;\n\
                  @vertex fn vs() -> @builtin(position) vec4<f32> { return u; }";
    let err = check(sparse, HookShaderStage::Vertex, Some("vs"), &[Some(&g0), None])
        .expect_err("sparse None group hole");
    assert!(err.contains("vertex") && err.contains("@group(1) @binding(2)"), "{err}");
    assert!(err.contains("bind group 1 is missing"), "{err}");

    let g1 = [uniform(2, ShaderStages::VERTEX)];
    assert!(check(sparse, HookShaderStage::Vertex, Some("vs"), &[None, Some(&g1)]).is_ok());
}

#[test]
fn validates_only_statically_reachable_bindings_including_transitive_helpers() {
    let wgsl = r#"
@group(0) @binding(0) var<uniform> used_u: vec4<f32>;
@group(0) @binding(1) var<uniform> helper_u: vec4<f32>;
@group(0) @binding(2) var<uniform> dead_u: vec4<f32>;
@group(1) @binding(0) var<storage, read_write> other_ep_buf: array<u32, 4>;
var<immediate> imm: vec4<f32>;

fn leaf() -> vec4<f32> { return helper_u; }
fn mid() -> vec4<f32> { return leaf(); }
fn unused_helper() -> vec4<f32> { return dead_u; }

@fragment fn fs_only_u() -> @location(0) vec4<f32> {
    let dead_u = vec4<f32>(1.0);
    return used_u + dead_u + imm;
}

@fragment fn fs_transitive() -> @location(0) vec4<f32> {
    return used_u + mid();
}

@compute @workgroup_size(1) fn cs_other() {
    other_ep_buf[0] = 7u;
}
"#;
    let only_0 = [uniform(0, ShaderStages::FRAGMENT)];
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_only_u"), &[Some(&only_0)]).is_ok());

    let err = check(wgsl, HookShaderStage::Fragment, Some("fs_transitive"), &[Some(&only_0)])
        .expect_err("transitive helper binding must be required");
    assert!(err.contains("fragment") && err.contains("@group(0) @binding(1)"), "{err}");

    let both = [uniform(0, ShaderStages::FRAGMENT), uniform(1, ShaderStages::FRAGMENT)];
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_transitive"), &[Some(&both)]).is_ok());

    let err = check(wgsl, HookShaderStage::Compute, Some("cs_other"), &[Some(&both)])
        .expect_err("compute entry point missing group 1");
    assert!(err.contains("compute") && err.contains("@group(1) @binding(0)"), "{err}");

    let cs_g1 = [storage(0, ShaderStages::COMPUTE, false)];
    assert!(check(wgsl, HookShaderStage::Compute, Some("cs_other"), &[None, Some(&cs_g1)]).is_ok());
}

#[test]
fn disjoint_entry_points_sharing_slot_validate_against_own_type() {
    let wgsl = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(0) var<storage, read> s: array<f32, 4>;

@fragment fn fs_u() -> @location(0) vec4<f32> { return u; }
@fragment fn fs_s() -> @location(0) vec4<f32> { return vec4<f32>(s[0]); }
"#;
    let lu = [uniform(0, ShaderStages::FRAGMENT)];
    let ls = [storage(0, ShaderStages::FRAGMENT, true)];
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_u"), &[Some(&lu)]).is_ok());
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_s"), &[Some(&ls)]).is_ok());
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_u"), &[Some(&ls)]).is_err());
    assert!(check(wgsl, HookShaderStage::Fragment, Some("fs_s"), &[Some(&lu)]).is_err());
}

#[test]
fn rejects_wrong_visibility_incompatible_types_and_binding_array_mismatches() {
    let vis = ShaderStages::FRAGMENT;
    let u_wgsl = "@group(0) @binding(0) var<uniform> u: vec4<f32>;\n\
                  @fragment fn fs() -> @location(0) vec4<f32> { return u; }";
    let err = check(u_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&[uniform(0, ShaderStages::VERTEX)])])
        .expect_err("wrong visibility");
    assert!(err.contains("fragment") && err.contains("@group(0) @binding(0)") && err.contains("not visible"), "{err}");

    let rw_wgsl = "@group(0) @binding(0) var<storage, read_write> b: array<u32, 4>;\n\
                   @compute @workgroup_size(1) fn cs() { b[0] = 1u; }";
    assert!(check(rw_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[storage(0, ShaderStages::COMPUTE, true)])]).is_err());
    assert!(check(rw_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[uniform(0, ShaderStages::COMPUTE)])]).is_err());
    assert!(check(rw_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[storage(0, ShaderStages::COMPUTE, false)])]).is_ok());

    let res_wgsl = r#"
@group(0) @binding(0) var t2: texture_2d<f32>;
@group(0) @binding(1) var s: sampler;
@group(0) @binding(2) var td: texture_depth_cube_array;
@group(0) @binding(3) var sc: sampler_comparison;
@group(0) @binding(4) var tc: texture_cube_array<u32>;
@group(0) @binding(5) var tms: texture_multisampled_2d<i32>;
@group(0) @binding(6) var ext: texture_external;
@group(0) @binding(7) var arr: binding_array<texture_2d<f32>, 4>;
@fragment fn fs() -> @location(0) vec4<f32> {
    let a = textureSampleLevel(t2, s, vec2<f32>(0.5), 0.0);
    let b = textureDimensions(td).x + textureDimensions(tc).x + textureDimensions(tms).x;
    let c = textureDimensions(ext).x + textureDimensions(arr[0]).x;
    let _d = textureSampleCompareLevel(td, sc, vec3<f32>(0.0, 0.0, 1.0), 0, 0.5);
    return a + vec4<f32>(f32(b + c));
}
"#;
    let mut valid = [
        tex(0, vis, TextureSampleType::Float { filterable: false }, TextureViewDimension::D2, false),
        sampler(1, vis, SamplerBindingType::NonFiltering),
        tex(2, vis, TextureSampleType::Depth, TextureViewDimension::CubeArray, false),
        sampler(3, vis, SamplerBindingType::Comparison),
        tex(4, vis, TextureSampleType::Uint, TextureViewDimension::CubeArray, false),
        tex(5, vis, TextureSampleType::Sint, TextureViewDimension::D2, true),
        BindGroupLayoutEntry { binding: 6, visibility: vis, ty: BindingType::ExternalTexture, count: None },
        BindGroupLayoutEntry {
            binding: 7,
            visibility: vis,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: NonZeroU32::new(4),
        },
    ];
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_ok());

    // Larger layout binding_array count is allowed; smaller or non-array is rejected.
    valid[7].count = NonZeroU32::new(8);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_ok());
    valid[7].count = NonZeroU32::new(2);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[7].count = None;
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[7].count = NonZeroU32::new(4);

    // Single shader resource vs layout binding_array is rejected.
    valid[0].count = NonZeroU32::new(2);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[0].count = None;

    // Sample type, dimension, sampler kind, and external texture mismatches.
    valid[0] = tex(0, vis, TextureSampleType::Uint, TextureViewDimension::D2, false);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[0] = tex(0, vis, TextureSampleType::Float { filterable: true }, TextureViewDimension::D3, false);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[0] = tex(0, vis, TextureSampleType::Float { filterable: true }, TextureViewDimension::D2, false);

    valid[1] = sampler(1, vis, SamplerBindingType::Comparison);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[1] = sampler(1, vis, SamplerBindingType::Filtering);

    valid[3] = sampler(3, vis, SamplerBindingType::Filtering);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());
    valid[3] = sampler(3, vis, SamplerBindingType::Comparison);

    valid[6] = tex(6, vis, TextureSampleType::Float { filterable: true }, TextureViewDimension::D2, false);
    assert!(check(res_wgsl, HookShaderStage::Fragment, Some("fs"), &[Some(&valid)]).is_err());

    let st_wgsl = "@group(0) @binding(0) var out_t: texture_storage_2d<rgba8unorm, write>;\n\
                   @compute @workgroup_size(1) fn cs() { textureStore(out_t, vec2<i32>(0, 0), vec4<f32>(1.0)); }";
    assert!(check(st_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[storage_tex(0, ShaderStages::COMPUTE, StorageTextureAccess::WriteOnly)])]).is_ok());
    assert!(check(st_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[storage_tex(0, ShaderStages::COMPUTE, StorageTextureAccess::ReadOnly)])]).is_err());
    assert!(check(st_wgsl, HookShaderStage::Compute, Some("cs"), &[Some(&[tex(0, ShaderStages::COMPUTE, TextureSampleType::Float { filterable: false }, TextureViewDimension::D2, false)])]).is_err());
}

#[cfg(all(
    not(feature = "test-gpu-noop"),
    any(
        all(target_vendor = "apple", feature = "metal-backend", feature = "metal-wgsl-compiler"),
        all(target_os = "windows", feature = "dx12-backend"),
        target_os = "linux",
        target_os = "android",
    ),
))]
mod live_device {
    use std::borrow::Cow;

    use rune_core::task::block_on;

    use super::{storage, uniform};
    use crate::{
        BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BufferDescriptor,
        BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor,
        ComputePassDescriptor, ComputePipelineDescriptor, Device, DeviceDescriptor, ErrorFilter,
        Extent3d, FragmentState, Instance, InstanceDescriptor, LoadOp, Operations,
        PipelineLayoutDescriptor, PollType, Queue, RenderPassColorAttachment, RenderPassDescriptor,
        RenderPipelineDescriptor, RequestAdapterOptions, ShaderModuleDescriptor, ShaderSource,
        ShaderStages, StoreOp, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
        TextureViewDescriptor, VertexState,
    };

    fn open_device() -> Option<(Device, Queue)> {
        crate::register_wgsl_compiler();
        let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter = block_on(instance.request_adapter(&RequestAdapterOptions::default())).ok()?;
        block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
    }

    const MULTI_RENDER_WGSL: &str = r#"
@group(0) @binding(0) var<uniform> color: vec4<f32>;
@group(0) @binding(1) var tex: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<storage, read_write> out_buf: array<u32, 4>;
@group(1) @binding(0) var<uniform> other: vec4<f32>;

fn read_other() -> vec4<f32> { return other; }

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    return vec4<f32>(p * 4.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_good() -> @location(0) vec4<f32> {
    return color;
}

@fragment
fn fs_missing_tex() -> @location(0) vec4<f32> {
    return color * textureSampleLevel(tex, samp, vec2<f32>(0.5), 0.0);
}

@fragment
fn fs_missing_storage() -> @location(0) vec4<f32> {
    out_buf[0] = 1u;
    return color;
}

@fragment
fn fs_missing_group_via_helper() -> @location(0) vec4<f32> {
    return color * read_other();
}
"#;

    #[test]
    fn render_pipeline_rejects_missing_or_incompatible_bindings_without_crashing() {
        let Some((device, queue)) = open_device() else { return };
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("layout_check_render"),
            source: ShaderSource::Wgsl(Cow::Borrowed(MULTI_RENDER_WGSL)),
        });
        let bgl_u = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[uniform(0, ShaderStages::FRAGMENT)],
        });
        let pl_u = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_u)],
            immediate_size: 0,
        });
        let bgl_vs_only = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[uniform(0, ShaderStages::VERTEX)],
        });
        let pl_vs_only = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_vs_only)],
            immediate_size: 0,
        });
        let bgl_storage_ro = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[storage(0, ShaderStages::FRAGMENT, true)],
        });
        let pl_storage_ro = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_storage_ro)],
            immediate_size: 0,
        });

        let target = [Some(ColorTargetState {
            format: TextureFormat::Rgba8Unorm,
            blend: None,
            write_mask: ColorWrites::ALL,
        })];
        let make = |layout: &crate::PipelineLayout, fs: &str| {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let pipe = device.create_render_pipeline(&RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(layout),
                vertex: VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(FragmentState {
                    module: &module,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &target,
                }),
                multiview_mask: None,
                cache: None,
            });
            (pipe, block_on(scope.pop()))
        };

        // Valid entry point succeeds even though sibling entry points use absent bindings.
        let (_good, err) = make(&pl_u, "fs_good");
        assert!(err.is_none(), "valid pipeline must succeed: {err:?}");

        // Same shader/entry point with incompatible type (even after caching `fs_good`) is rejected.
        let (bad_ty, err) = make(&pl_storage_ro, "fs_good");
        let msg = err.expect("uniform vs read-only storage must fail").to_string();
        assert!(msg.contains("fragment") && msg.contains("@group(0) @binding(0)"), "{msg}");

        let (bad_vis, err) = make(&pl_vs_only, "fs_good");
        let msg = err.expect("wrong stage visibility must fail").to_string();
        assert!(msg.contains("fragment") && msg.contains("@group(0) @binding(0)"), "{msg}");

        let (bad_tex, err) = make(&pl_u, "fs_missing_tex");
        let msg = err.expect("missing texture/sampler must fail").to_string();
        assert!(msg.contains("fragment") && msg.contains("@group(0) @binding(1)"), "{msg}");

        let (bad_storage, err) = make(&pl_u, "fs_missing_storage");
        let msg = err.expect("missing storage buffer must fail").to_string();
        assert!(msg.contains("fragment") && msg.contains("@group(0) @binding(3)"), "{msg}");

        let (bad_group, err) = make(&pl_u, "fs_missing_group_via_helper");
        let msg = err.expect("missing bind group 1 must fail").to_string();
        assert!(msg.contains("fragment") && msg.contains("@group(1) @binding(0)"), "{msg}");

        // Drawing with the rejected invalid pipelines must be skipped cleanly without crashing.
        let ubo = device.create_buffer(&BufferDescriptor {
            label: None,
            size: 16,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bg = device.create_bind_group(&BindGroupDescriptor {
            label: None,
            layout: &bgl_u,
            entries: &[BindGroupEntry { binding: 0, resource: ubo.as_entire_binding() }],
        });
        let rt = device.create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = rt.create_view(&TextureViewDescriptor::default());
        let draw_scope = device.push_error_scope(ErrorFilter::Validation);
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut pass = enc.begin_render_pass(&RenderPassDescriptor {
                color_attachments: &[Some(RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                })],
                ..Default::default()
            });
            for bad in [&bad_ty, &bad_vis, &bad_tex, &bad_storage, &bad_group] {
                pass.set_pipeline(bad);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        queue.submit([enc.finish()]);
        let _polled = device.poll(PollType::wait_indefinitely());
        let _err = block_on(draw_scope.pop());
    }

    const MULTI_COMPUTE_WGSL: &str = r#"
@group(0) @binding(0) var<storage, read_write> data: array<u32, 4>;
@group(0) @binding(1) var<uniform> extra: vec4<u32>;
@group(1) @binding(0) var<uniform> remote: vec4<u32>;

@compute @workgroup_size(1)
fn cs_good() {
    data[0] = 42u;
}

@compute @workgroup_size(1)
fn cs_missing_binding() {
    data[0] = extra.x;
}

@compute @workgroup_size(1)
fn cs_missing_group() {
    data[0] = remote.x;
}
"#;

    #[test]
    fn compute_pipeline_rejects_missing_or_incompatible_bindings_without_crashing() {
        let Some((device, queue)) = open_device() else { return };
        let module = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("layout_check_compute"),
            source: ShaderSource::Wgsl(Cow::Borrowed(MULTI_COMPUTE_WGSL)),
        });
        let bgl_rw = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[storage(0, ShaderStages::COMPUTE, false)],
        });
        let pl_rw = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_rw)],
            immediate_size: 0,
        });
        let bgl_ro = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[storage(0, ShaderStages::COMPUTE, true)],
        });
        let pl_ro = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_ro)],
            immediate_size: 0,
        });
        let bgl_frag = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: None,
            entries: &[storage(0, ShaderStages::FRAGMENT, false)],
        });
        let pl_frag = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl_frag)],
            immediate_size: 0,
        });

        let make = |layout: &crate::PipelineLayout, ep: &str| {
            let scope = device.push_error_scope(ErrorFilter::Validation);
            let pipe = device.create_compute_pipeline(&ComputePipelineDescriptor {
                label: Some(ep),
                layout: Some(layout),
                module: &module,
                entry_point: Some(ep),
                compilation_options: Default::default(),
                cache: None,
            });
            (pipe, block_on(scope.pop()))
        };

        let (_good, err) = make(&pl_rw, "cs_good");
        assert!(err.is_none(), "valid compute pipeline must succeed: {err:?}");

        let (bad_ro, err) = make(&pl_ro, "cs_good");
        let msg = err.expect("read-only layout for read_write storage must fail").to_string();
        assert!(msg.contains("compute") && msg.contains("@group(0) @binding(0)"), "{msg}");

        let (bad_vis, err) = make(&pl_frag, "cs_good");
        let msg = err.expect("fragment-only visibility must fail for compute").to_string();
        assert!(msg.contains("compute") && msg.contains("@group(0) @binding(0)"), "{msg}");

        let (bad_binding, err) = make(&pl_rw, "cs_missing_binding");
        let msg = err.expect("missing compute binding must fail").to_string();
        assert!(msg.contains("compute") && msg.contains("@group(0) @binding(1)"), "{msg}");

        let (bad_group, err) = make(&pl_rw, "cs_missing_group");
        let msg = err.expect("missing compute group must fail").to_string();
        assert!(msg.contains("compute") && msg.contains("@group(1) @binding(0)"), "{msg}");

        let scope = device.push_error_scope(ErrorFilter::Validation);
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut pass = enc.begin_compute_pass(&ComputePassDescriptor::default());
            for bad in [&bad_ro, &bad_vis, &bad_binding, &bad_group] {
                pass.set_pipeline(bad);
                pass.dispatch_workgroups(1, 1, 1);
            }
        }
        queue.submit([enc.finish()]);
        let _polled = device.poll(PollType::wait_indefinitely());
        let _err = block_on(scope.pop());
    }
}
