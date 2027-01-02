#![forbid(unsafe_code)]

use rune_gpu::wgsl_hooks::{
    HlslEmitRequest, HookShaderStage, MslEmitRequest, SpvEmitRequest, SpvStageEmitRequest,
};

const MINIMAL_COMPUTE_WGSL: &str = r#"
@group(0) @binding(0) var<storage, read_write> v: array<u32>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    v[id.x] = v[id.x] * 2u + 1u;
}
"#;

#[test]
fn install_wires_active_target_backend_and_rejects_inactive_hooks() {
    super::install();
    super::install();
    let table = rune_gpu::wgsl_hooks::get().expect("rune_wgsl_gpu::install must register hooks");

    #[cfg(target_os = "windows")]
    assert!(
        rune_gpu::dx12::shader::wgsl_compiler().is_some(),
        "rune_wgsl_gpu::install must wire DX12's WGSL compiler hook bridge"
    );

    let msl_req = MslEmitRequest {
        stage: HookShaderStage::Compute,
        entry_point: None,
        constants: &[],
        bindings: &[],
        immediates_buffer: None,
        sizes_buffer: None,
    };
    let hlsl_req = HlslEmitRequest {
        source: MINIMAL_COMPUTE_WGSL,
        entry_point: Some("main"),
        resource_map: &[],
        sampler_index_buffers: &[],
        immediates_register: None,
        special_constants_register: None,
        constants: &[],
        paired_vertex: None,
    };
    let spv_req = SpvEmitRequest {
        source: MINIMAL_COMPUTE_WGSL,
        constants: &[],
        entry_point: None,
        shader_f16: false,
    };
    let spv_stage_req = SpvStageEmitRequest {
        stage: HookShaderStage::Compute,
        entry_point: None,
        constants: &[],
        shader_f16: false,
    };

    #[cfg(target_vendor = "apple")]
    {
        let parsed = (table.parse_msl)("wgsl_bridge_test", MINIMAL_COMPUTE_WGSL)
            .expect("Apple bridge must parse WGSL for MSL");
        let msl = (table.emit_msl)(&parsed, &msl_req).expect("Apple bridge must emit MSL");
        assert!(!msl.source.is_empty());
        assert!(
            (table.emit_hlsl)(&hlsl_req).is_err(),
            "HLSL hook must be stubbed on Apple"
        );
        assert!(
            (table.emit_spv)(&spv_req).is_err(),
            "SPIR-V hook must be stubbed on Apple"
        );
        let dummy: rune_gpu::wgsl_hooks::ParsedWgsl = Box::new(0u8);
        assert!(
            (table.parse_spv)("wgsl_bridge_test", MINIMAL_COMPUTE_WGSL, false).is_err(),
            "SPIR-V parse hook must be stubbed on Apple"
        );
        assert!(
            (table.emit_spv_stage)(&dummy, &spv_stage_req).is_err(),
            "SPIR-V stage emit hook must be stubbed on Apple"
        );
    }

    #[cfg(target_os = "windows")]
    {
        let hlsl = (table.emit_hlsl)(&hlsl_req).expect("Windows bridge must emit HLSL");
        assert!(!hlsl.source.is_empty());
        let vs_src = "struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32>, @location(1) @interpolate(flat) id: u32 }\n@vertex fn vs() -> V { return V(vec4<f32>(0.0), vec2<f32>(0.0), 1u); }";
        let fs_src = "@fragment fn fs(@location(1) @interpolate(flat) id: u32) -> @location(0) vec4<f32> { return vec4<f32>(f32(id), 0.0, 0.0, 1.0); }";
        let paired_req = HlslEmitRequest {
            source: fs_src,
            entry_point: Some("fs"),
            resource_map: &[],
            sampler_index_buffers: &[],
            immediates_register: None,
            special_constants_register: None,
            constants: &[],
            paired_vertex: Some((vs_src, "vs")),
        };
        let paired = (table.emit_hlsl)(&paired_req).expect("Windows bridge must emit paired HLSL");
        assert!(
            paired.source.contains(
                "float4 fs(float4 _rune_unused_0 : SV_Position, float2 _rune_unused_1 : TEXCOORD0, nointerpolation uint id : TEXCOORD1) : SV_Target0 {"
            ),
            "unexpected paired HLSL:\n{}",
            paired.source
        );
        assert!(
            (table.parse_msl)("wgsl_bridge_test", MINIMAL_COMPUTE_WGSL).is_err(),
            "MSL parse hook must be stubbed on Windows"
        );
        let dummy: rune_gpu::wgsl_hooks::ParsedWgsl = Box::new(0u8);
        assert!(
            (table.emit_msl)(&dummy, &msl_req).is_err(),
            "MSL emit hook must be stubbed on Windows"
        );
        assert!(
            (table.emit_spv)(&spv_req).is_err(),
            "SPIR-V hook must be stubbed on Windows"
        );
        assert!(
            (table.parse_spv)("wgsl_bridge_test", MINIMAL_COMPUTE_WGSL, false).is_err(),
            "SPIR-V parse hook must be stubbed on Windows"
        );
        assert!(
            (table.emit_spv_stage)(&dummy, &spv_stage_req).is_err(),
            "SPIR-V stage emit hook must be stubbed on Windows"
        );
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    {
        let spv = (table.emit_spv)(&spv_req).expect("Vulkan bridge must emit SPIR-V");
        assert_eq!(spv.words.first().copied(), Some(0x0723_0203));
        let f16_wgsl = "enable f16; @group(0) @binding(0) var<storage, read_write> b: array<f16>; @compute @workgroup_size(1) fn main() { b[0] = 1.0h; }";
        let f16_denied = (table.emit_spv)(&SpvEmitRequest {
            source: f16_wgsl,
            constants: &[],
            entry_point: None,
            shader_f16: false,
        })
        .expect_err("enable f16 must be rejected when shader_f16 is false");
        assert!(f16_denied.contains("SHADER_F16"), "unexpected error: {f16_denied}");
        let f16_ok = (table.emit_spv)(&SpvEmitRequest {
            source: f16_wgsl,
            constants: &[],
            entry_point: None,
            shader_f16: true,
        })
        .expect("enable f16 must compile when shader_f16 is true");
        assert_eq!(f16_ok.words.first().copied(), Some(0x0723_0203));
        let multi = "@vertex fn va() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); } @vertex fn vb() -> @builtin(position) vec4<f32> { return vec4<f32>(1.0); } @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }";
        let parsed_spv = (table.parse_spv)("multi", multi, false).expect("parse_spv valid WGSL");
        assert!((table.parse_spv)("bad", "not wgsl", false).err().expect("invalid WGSL").starts_with("bad:"));
        assert!((table.parse_spv)("f16", f16_wgsl, false).err().expect("f16 rejected").contains("SHADER_F16"));
        assert!((table.parse_spv)("f16", f16_wgsl, true).is_ok());
        let va = (table.emit_spv_stage)(&parsed_spv, &SpvStageEmitRequest {
            stage: HookShaderStage::Vertex, entry_point: Some("va"), constants: &[], shader_f16: false,
        }).expect("emit_spv_stage explicit match");
        assert_eq!((va.entry_point.as_str(), va.words.first().copied()), ("va", Some(0x0723_0203)));
        assert!((table.emit_spv_stage)(&parsed_spv, &SpvStageEmitRequest {
            stage: HookShaderStage::Fragment, entry_point: Some("va"), constants: &[], shader_f16: false,
        }).is_err());
        let fs = (table.emit_spv_stage)(&parsed_spv, &SpvStageEmitRequest {
            stage: HookShaderStage::Fragment, entry_point: None, constants: &[], shader_f16: false,
        }).expect("emit_spv_stage unique fragment");
        assert_eq!(fs.entry_point, "fs");
        assert!((table.emit_spv_stage)(&parsed_spv, &SpvStageEmitRequest {
            stage: HookShaderStage::Vertex, entry_point: None, constants: &[], shader_f16: false,
        }).is_err());
        assert!((table.emit_spv_stage)(&parsed_spv, &spv_stage_req).is_err());
        assert!(
            (table.parse_msl)("wgsl_bridge_test", MINIMAL_COMPUTE_WGSL).is_err(),
            "MSL parse hook must be stubbed on non-Apple native targets"
        );
        let dummy: rune_gpu::wgsl_hooks::ParsedWgsl = Box::new(0u8);
        assert!(
            (table.emit_msl)(&dummy, &msl_req).is_err(),
            "MSL emit hook must be stubbed on non-Apple native targets"
        );
        assert!(
            (table.emit_hlsl)(&hlsl_req).is_err(),
            "HLSL hook must be stubbed on non-Windows native targets"
        );
    }
}

#[test]
fn install_registers_binding_reflection_hooks() {
    use rune_gpu::wgsl_hooks::{HookBinding, HookBindingKind, HookTextureDimension, HookTextureSampleType};

    super::install();
    let hooks = rune_gpu::wgsl_hooks::binding_hooks()
        .expect("rune_wgsl_gpu::install must register binding reflection hooks");

    let wgsl = r#"
@group(0) @binding(0) var<uniform> u: vec4<f32>;
@group(0) @binding(1) var t: texture_2d<f32>;
@group(1) @binding(0) var<storage, read_write> unused: array<u32, 4>;

fn sample_dim() -> u32 { return textureDimensions(t).x; }

@fragment fn fs() -> @location(0) vec4<f32> {
    let unused = 1.0;
    return u + vec4<f32>(f32(sample_dim()) + unused);
}
"#;
    let expected = vec![
        HookBinding { group: 0, binding: 0, kind: HookBindingKind::UniformBuffer, array_len: None },
        HookBinding {
            group: 0,
            binding: 1,
            kind: HookBindingKind::SampledTexture {
                sample_type: HookTextureSampleType::Float,
                dimension: HookTextureDimension::D2,
            },
            array_len: None,
        },
    ];
    let reflected = (hooks.reflect_source)(wgsl, HookShaderStage::Fragment, Some("fs"))
        .expect("reflect_source");
    assert_eq!(reflected, expected);

    #[cfg(target_vendor = "apple")]
    {
        let table = rune_gpu::wgsl_hooks::get().expect("wgsl hooks");
        let parsed = (table.parse_msl)("reflect", wgsl).expect("parse_msl");
        assert_eq!(
            (hooks.reflect_parsed)(&parsed, HookShaderStage::Fragment, None).expect("reflect_parsed"),
            expected,
        );
    }
    #[cfg(not(any(target_vendor = "apple", target_os = "windows")))]
    {
        let table = rune_gpu::wgsl_hooks::get().expect("wgsl hooks");
        let parsed = (table.parse_spv)("reflect", wgsl, false).expect("parse_spv");
        assert_eq!(
            (hooks.reflect_parsed)(&parsed, HookShaderStage::Fragment, None).expect("reflect_parsed"),
            expected,
        );
    }
}

#[cfg(any(not(target_vendor = "apple"), feature = "metal-wgsl-compiler"))]
#[test]
fn install_enables_standalone_create_shader_module_without_render_core() {
    use std::borrow::Cow;

    use rune_gpu::{
        DeviceDescriptor, ErrorFilter, Instance, InstanceDescriptor, RequestAdapterOptions,
        ShaderModuleDescriptor, ShaderSource,
    };

    super::install();

    let mut desc = InstanceDescriptor::new_without_display_handle();
    desc.backend_options.noop.enable = true;
    let instance = Instance::new(desc);
    let adapter = match instance
        .request_adapter(&RequestAdapterOptions::default())
        .into_inner()
    {
        Ok(adapter) => adapter,
        Err(err) => {
            let msg = format!("no GPU adapter: {err}");
            if rune_gpu::skip_test_without_gpu(&msg) {
                return;
            }
            unreachable!();
        }
    };
    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor::default())
        .into_inner()
        .expect("standalone compute device");
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let _module = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("wgsl_bridge_standalone_compute"),
        source: ShaderSource::Wgsl(Cow::Borrowed(MINIMAL_COMPUTE_WGSL)),
    });
    let err = scope.pop().into_inner();
    assert!(
        err.is_none(),
        "create_shader_module reported unexpected validation error: {err:?}"
    );
}
