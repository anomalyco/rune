//! Cross-backend tests verifying `crate::wgsl_hooks` wired against `rune-wgsl` (dev-dependency).

#![forbid(unsafe_code)]

use crate::wgsl_hooks::{
    HlslEmitRequest, HlslEmitResponse, HookShaderStage, MslEmitRequest, MslEmitResponse,
    ParsedWgsl, SpvEmitRequest, SpvEmitResponse, SpvStageEmitRequest, SpvStageEmitResponse,
    WgslHookTable, install_wgsl_hooks,
};
use rune_wgsl::{
    HlslOptions, MslBindTarget, MslOptions, SpvOptions, ValidatedModule, WgslCapabilities,
    WgslStage, hlsl, msl, parse_and_validate_with_caps, spv,
};

const SPIRV_MAGIC: u32 = 0x0723_0203;

const DOUBLE_COMPUTE_SHADER: &str = r#"
@group(0) @binding(0) var<storage, read_write> v: array<u32>;
@compute @workgroup_size(4)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    v[id.x] = v[id.x] * 2u + 1u;
}
"#;

fn parse_msl_hook(label: &str, source: &str) -> Result<ParsedWgsl, String> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())
        .map_err(|e| format!("{label}: {e}"))?;
    Ok(Box::new(module))
}

fn emit_msl_hook(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String> {
    let module = parsed
        .downcast_ref::<ValidatedModule>()
        .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())?;
    let stage = match req.stage {
        HookShaderStage::Vertex => WgslStage::Vertex,
        HookShaderStage::Fragment => WgslStage::Fragment,
        HookShaderStage::Compute => WgslStage::Compute,
    };
    let name = match req.entry_point {
        Some(name) => name.to_owned(),
        None => {
            let mut eps = module.entry_points().iter().filter(|e| e.stage == stage);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => ep.name.clone(),
                _ => return Err(format!("no single {:?} entry point", req.stage)),
            }
        }
    };
    let mut opts = MslOptions {
        immediates_buffer: req.immediates_buffer,
        sizes_buffer: req.sizes_buffer,
        entry_point: Some(name.clone()),
        ..Default::default()
    };
    for b in req.bindings {
        opts.binding_map.insert(
            (b.group, b.binding),
            MslBindTarget {
                buffer: b.buffer,
                texture: b.texture,
                sampler: b.sampler,
                external_texture: b.external_texture,
                mutable: b.mutable,
            },
        );
    }
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    let out = msl::emit_msl(module, &opts).map_err(|e| format!("{name}: {e}"))?;
    let (function, workgroup) = out
        .entry_points
        .first()
        .map(|(n, _, wg)| (n.clone(), *wg))
        .unwrap_or((name, [0; 3]));
    Ok(MslEmitResponse {
        source: out.source,
        function,
        sized_bindings: out.sized_bindings,
        workgroup,
        workgroup_memory: out.workgroup_memory,
    })
}

fn emit_hlsl_hook(req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String> {
    let parse = |s| parse_and_validate_with_caps(s, WgslCapabilities::all()).map_err(|e| e.to_string());
    let module = parse(req.source)?;
    let vertex_outputs = match req.paired_vertex {
        Some((vs, ep)) if vs == req.source => hlsl::vertex_output_signature(&module, ep),
        Some((vs, ep)) => hlsl::vertex_output_signature(&parse(vs)?, ep),
        None => None,
    };
    let opts = HlslOptions {
        entry_point: req.entry_point.map(str::to_owned),
        immediates_register: req.immediates_register,
        special_constants_register: req.special_constants_register,
        vertex_outputs,
        overrides: req.constants.iter().map(|&(k, v)| (k.to_owned(), v)).collect(),
        resource_map: req.resource_map.iter().copied().collect(),
        sampler_index_buffers: req.sampler_index_buffers.iter().copied().collect(),
    };
    hlsl::emit_hlsl(&module, &opts).map(|out| HlslEmitResponse { source: out.source }).map_err(|e| e.to_string())
}

fn emit_spv_hook(req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String> {
    let module = parse_and_validate_with_caps(req.source, WgslCapabilities::all())
        .map_err(|e| e.to_string())?;
    if !req.shader_f16 && module.enables_f16() {
        return Err(
            "shader uses `enable f16;`, which requires `Features::SHADER_F16` on the device"
                .to_owned(),
        );
    }
    let mut opts = SpvOptions {
        entry_point: req.entry_point.map(str::to_owned),
        shader_f16: req.shader_f16,
        ..Default::default()
    };
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    spv::emit_spv(&module, &opts)
        .map(|words| SpvEmitResponse { words })
        .map_err(|e| e.to_string())
}

fn parse_spv_hook(label: &str, source: &str, shader_f16: bool) -> Result<ParsedWgsl, String> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())
        .map_err(|e| if label.is_empty() { e.to_string() } else { format!("{label}: {e}") })?;
    if !shader_f16 && module.enables_f16() {
        return Err("shader uses `enable f16;`, which requires `Features::SHADER_F16` on the device".to_owned());
    }
    Ok(Box::new(module))
}

fn emit_spv_stage_hook(parsed: &ParsedWgsl, req: &SpvStageEmitRequest<'_>) -> Result<SpvStageEmitResponse, String> {
    let m = parsed.downcast_ref::<ValidatedModule>().ok_or_else(|| "unexpected SPIR-V IR".to_owned())?;
    if !req.shader_f16 && m.enables_f16() { return Err("shader requires SHADER_F16".to_owned()); }
    let stage = match req.stage { HookShaderStage::Vertex => WgslStage::Vertex, HookShaderStage::Fragment => WgslStage::Fragment, HookShaderStage::Compute => WgslStage::Compute };
    let entry_point = match req.entry_point {
        Some(n) => match m.entry_points().iter().find(|e| e.name == n) {
            Some(ep) if ep.stage == stage => n.to_owned(),
            Some(ep) => return Err(format!("entry '{n}' is {:?}, expected {:?}", ep.stage, req.stage)),
            None => return Err(format!("SPIR-V: entry point '{n}' not found")),
        },
        None => {
            let mut eps = m.entry_points().iter().filter(|e| e.stage == stage);
            match (eps.next(), eps.next()) { (Some(ep), None) => ep.name.clone(), _ => return Err(format!("no single {:?} entry point", req.stage)) }
        }
    };
    let mut opts = SpvOptions { entry_point: Some(entry_point.clone()), shader_f16: req.shader_f16, ..Default::default() };
    opts.overrides.extend(req.constants.iter().map(|&(k, v)| (k.to_owned(), v)));
    Ok(SpvStageEmitResponse { words: spv::emit_spv(m, &opts).map_err(|e| format!("{entry_point}: {e}"))?, entry_point })
}

pub(crate) fn install_test_wgsl_hooks() -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let _bindings = crate::layout_check_tests::install_test_binding_hooks();
    install_wgsl_hooks(WgslHookTable {
        parse_msl: parse_msl_hook,
        emit_msl: emit_msl_hook,
        emit_hlsl: emit_hlsl_hook,
        emit_spv: emit_spv_hook,
        parse_spv: parse_spv_hook,
        emit_spv_stage: emit_spv_stage_hook,
    })
}

#[test]
fn runtime_hooks_register_idempotently() {
    let _installed = install_test_wgsl_hooks();
    let table = crate::wgsl_hooks::get().expect("pure-data wgsl hook table installed");
    assert!(!install_wgsl_hooks(table), "first hook install must win");

    let parsed = (table.parse_msl)("double", DOUBLE_COMPUTE_SHADER).expect("hook parse_msl");
    let msl_req = MslEmitRequest {
        stage: HookShaderStage::Compute,
        entry_point: None,
        constants: &[],
        bindings: &[],
        immediates_buffer: None,
        sizes_buffer: None,
    };
    let msl = (table.emit_msl)(&parsed, &msl_req).expect("hook emit_msl");
    assert!(!msl.source.is_empty() && !msl.function.is_empty() && msl.workgroup == [4, 1, 1]);
    let wrong_stage = MslEmitRequest { stage: HookShaderStage::Vertex, ..msl_req };
    assert!(
        (table.emit_msl)(&parsed, &wrong_stage)
            .expect_err("missing vertex stage")
            .contains("no single Vertex entry point")
    );
    let bogus: ParsedWgsl = Box::new(0u8);
    assert!((table.emit_msl)(&bogus, &msl_req).is_err());

    let hlsl_req = HlslEmitRequest {
        source: DOUBLE_COMPUTE_SHADER,
        entry_point: Some("main"),
        resource_map: &[],
        sampler_index_buffers: &[],
        immediates_register: None,
        special_constants_register: None,
        constants: &[],
        paired_vertex: None,
    };
    assert!(!(table.emit_hlsl)(&hlsl_req).expect("hook emit_hlsl").source.is_empty());

    let spv_req = SpvEmitRequest {
        source: DOUBLE_COMPUTE_SHADER,
        constants: &[],
        entry_point: None,
        shader_f16: false,
    };
    let hook_spv = (table.emit_spv)(&spv_req).expect("hook emit_spv");
    assert_eq!(hook_spv.words[0], SPIRV_MAGIC);
}

#[test]
fn vulkan_custom_hook_compiles_non_builtin_wgsl_with_overrides() {
    let _installed = install_test_wgsl_hooks();
    let table = crate::wgsl_hooks::get().expect("runtime hook must be registered");
    let custom = r#"
        override SCALE: f32 = 1.0;
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(f32(i & 1u) * SCALE, f32(i >> 1u), 0.0, 1.0);
        }
        @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(SCALE, 0.0, 0.0, 1.0); }
    "#;
    assert!(crate::builtin_spv::lookup_builtin_spv(custom).is_none());
    let resp = (table.emit_spv)(&SpvEmitRequest {
        source: custom,
        constants: &[("SCALE", 2.0)],
        entry_point: None,
        shader_f16: false,
    })
    .expect("custom WGSL must compile to SPIR-V");
    assert_eq!(resp.words.first().copied(), Some(SPIRV_MAGIC));
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[test]
fn compile_to_hlsl_with_bindings_seeds_options() {
    use crate::dx12::shader::RootSignatureBindings;

    let _installed = install_test_wgsl_hooks();
    let table = crate::wgsl_hooks::get().expect("runtime hook must be registered");
    let src = r#"
override GAIN: f32 = 1.0;
struct U { v: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@fragment
fn fs() -> @location(0) vec4<f32> {
    return u.v * GAIN;
}
"#;
    let bindings = RootSignatureBindings {
        resource_map: vec![((0, 0), (2, 3))],
        immediates: Some((0, 0, 4)),
        ..Default::default()
    };
    let req = HlslEmitRequest {
        source: src,
        entry_point: Some("fs"),
        resource_map: &bindings.resource_map,
        sampler_index_buffers: &bindings.sampler_index_buffers,
        immediates_register: bindings.immediates.map(|(sp, reg, _)| (sp, reg)),
        special_constants_register: bindings.special_constants,
        constants: &[("GAIN", 2.5)],
        paired_vertex: None,
    };
    let out = (table.emit_hlsl)(&req).expect("emit_hlsl");
    assert!(out.source.contains("register(b3, space2)"), "HLSL:\n{}", out.source);
    assert!(out.source.contains("static const float GAIN = 2.5;"), "HLSL:\n{}", out.source);
    let bytes = crate::dx12::shader::compile_hlsl_fxc(&out.source, "fs", "ps_5_1")
        .unwrap_or_else(|e| panic!("compile_with_bindings::fs (ps_5_1) FXC failed: {e}\n--- HLSL ---\n{}", out.source));
    assert_eq!(&bytes[..4], b"DXBC");
}

#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[test]
fn dx12_warp_matrix_execution_matches_cpu_reference() {
    use crate::dx12::{
        Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindingResource, Dx12BufferBinding,
        Dx12ComputePassDescriptor, Dx12ComputePipelineDescriptor, Dx12Instance,
        Dx12PipelineLayoutDescriptor,
    };
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
        CommandEncoderDescriptor, DeviceDescriptor, InstanceFlags, MapMode, PollType, ShaderStages,
    };

    const WARP_WGSL: &str = r#"
const ROT = mat2x2f(0.0, 1.0, -1.0, 0.0);

struct UMain {
    m44: mat4x4<f32>,
    m34: mat3x4<f32>,
    v4: vec4<f32>,
    v3: vec3<f32>,
    _pad0: f32,
    p2: vec2<f32>,
    _pad1: vec2<f32>,
}

struct U43 {
    m43: mat4x3<f32>,
    canary43: f32,
}

struct U32 {
    m32: mat3x2<f32>,
    canary32: vec2<f32>,
}

@group(0) @binding(0) var<uniform> um: UMain;
@group(0) @binding(1) var<uniform> u43: U43;
@group(0) @binding(2) var<uniform> u32b: U32;
@group(0) @binding(3) var<storage, read_write> mats: array<mat4x4<f32>>;
@group(0) @binding(4) var<storage, read_write> results: array<f32>;

@compute @workgroup_size(1)
fn cs_main() {
    let p44 = um.m44 * um.v4;
    results[0u] = p44.x; results[1u] = p44.y; results[2u] = p44.z; results[3u] = p44.w;

    let p34 = um.m34 * um.v3;
    results[4u] = p34.x; results[5u] = p34.y; results[6u] = p34.z; results[7u] = p34.w;

    let p43 = u43.m43 * um.v4;
    results[8u] = p43.x; results[9u] = p43.y; results[10u] = p43.z;
    results[11u] = u43.canary43;

    let p32 = u32b.m32 * um.v3;
    results[12u] = p32.x; results[13u] = p32.y;
    results[14u] = u32b.canary32.x; results[15u] = u32b.canary32.y;

    let r2 = ROT * um.p2;
    results[16u] = r2.x; results[17u] = r2.y;

    let c3 = um.m44[3u];
    results[18u] = c3.x; results[19u] = c3.y; results[20u] = c3.z; results[21u] = c3.w;

    var rv = um.v4;
    rv *= um.m44;
    results[22u] = rv.x; results[23u] = rv.y; results[24u] = rv.z; results[25u] = rv.w;

    mats[0u] *= um.m44;
    let m0 = mats[0u];
    for (var c = 0u; c < 4u; c += 1u) {
        let col = m0[c];
        let base = 26u + c * 4u;
        results[base + 0u] = col.x;
        results[base + 1u] = col.y;
        results[base + 2u] = col.z;
        results[base + 3u] = col.w;
    }
}
"#;

    let validated = rune_wgsl::parse_and_validate(WARP_WGSL).expect("validate WARP matrix shader");
    assert_eq!(validated.struct_layout("U43").unwrap().fields[1].offset, 64);
    assert_eq!(validated.struct_layout("U32").unwrap().fields[1].offset, 24);

    fn write_f32s(dst: &mut [u8], byte_off: usize, vals: &[f32]) {
        for (i, &v) in vals.iter().enumerate() {
            dst[byte_off + i * 4..byte_off + (i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
    }
    fn mat_vec(m: &[f32], cols: usize, rows: usize, v: &[f32]) -> Vec<f32> {
        (0..rows).map(|r| (0..cols).map(|c| m[c * rows + r] * v[c]).sum()).collect()
    }
    fn vec_mat(v: &[f32], m: &[f32], cols: usize, rows: usize) -> Vec<f32> {
        (0..cols).map(|c| (0..rows).map(|r| v[r] * m[c * rows + r]).sum()).collect()
    }
    fn mat_mat(a: &[f32], k: usize, r: usize, b: &[f32], c: usize) -> Vec<f32> {
        let mut out = vec![0.0f32; c * r];
        for col in 0..c {
            for row in 0..r {
                out[col * r + row] = (0..k).map(|i| a[i * r + row] * b[col * k + i]).sum();
            }
        }
        out
    }
    fn mk_buf(
        device: &crate::dx12::Dx12Device,
        label: &str,
        usage: BufferUsages,
        fill: impl FnOnce(&mut [u8]),
    ) -> crate::dx12::Dx12Buffer {
        let buf = device
            .create_buffer(&BufferDescriptor { label: Some(label), size: 256, usage, mapped_at_creation: true })
            .expect("create buffer");
        fill(&mut buf.get_mapped_range_mut(0..256).expect("map init"));
        buf.unmap().expect("unmap init");
        buf
    }
    fn bgl_entry(binding: u32, ty: BufferBindingType) -> BindGroupLayoutEntry {
        BindGroupLayoutEntry {
            binding,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }
    }
    fn bg_buf<'a>(binding: u32, buffer: &'a crate::dx12::Dx12Buffer) -> Dx12BindGroupEntry<'a> {
        Dx12BindGroupEntry {
            binding,
            resource: Dx12BindingResource::Buffer(Dx12BufferBinding { buffer, offset: 0, size: None }),
        }
    }

    // Asymmetric column-major mat4x4 with translation (10, 20, 30, 1) in column 3.
    let m44: [f32; 16] = [
        2.0, 0.5, -1.0, 0.0,
        -0.25, 3.0, 0.75, 0.0,
        1.5, -2.0, 4.0, 0.0,
        10.0, 20.0, 30.0, 1.0,
    ];
    let m34: [f32; 12] = [1.0, 2.0, 3.0, 4.0, -1.0, 0.5, 2.5, -3.0, 0.25, -4.0, 1.5, 5.0];
    let m43: [f32; 12] = [1.0, -2.0, 3.0, 4.0, 0.5, -1.5, -3.0, 2.0, 0.25, 5.0, 6.0, -7.0];
    let m32: [f32; 6] = [2.0, -1.0, 0.5, 3.0, -4.0, 1.25];
    let s0: [f32; 16] = [
        0.5, 1.0, 0.0, 2.0,
        -1.0, 2.0, 0.5, 0.0,
        0.25, 0.0, -1.5, 1.0,
        3.0, -2.0, 4.0, 0.5,
    ];
    let v4 = [1.5f32, -2.0, 0.5, 1.0];
    let v3 = [2.0f32, -1.0, 4.0];
    let p2 = [3.0f32, 5.0];
    let rot = [0.0f32, 1.0, -1.0, 0.0];
    let canary43 = 42.75f32;
    let canary32 = [77.25f32, -19.5];

    let _installed = install_test_wgsl_hooks();
    crate::register_wgsl_compiler();
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance.request_warp_adapter().expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor { label: Some("wgsl_matrix_warp"), ..Default::default() })
        .expect("create WARP D3D12 device");

    let u_main = mk_buf(&device, "u_main", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &m44);
        write_f32s(d, 64, &m34);
        write_f32s(d, 112, &v4);
        write_f32s(d, 128, &v3);
        write_f32s(d, 144, &p2);
    });
    let u_43 = mk_buf(&device, "u_43", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        for c in 0..4 {
            write_f32s(d, c * 16, &[m43[c * 3], m43[c * 3 + 1], m43[c * 3 + 2], 999.0]);
        }
        write_f32s(d, 64, &[canary43]);
    });
    let u_32 = mk_buf(&device, "u_32", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &m32);
        write_f32s(d, 24, &canary32);
    });
    let s_mats = mk_buf(&device, "s_mats", BufferUsages::STORAGE | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &s0);
    });
    let s_results = mk_buf(&device, "s_results", BufferUsages::STORAGE | BufferUsages::COPY_SRC | BufferUsages::COPY_DST, |_| {});
    let readback = device
        .create_buffer(&BufferDescriptor {
            label: Some("matrix_rb"),
            size: 256,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback");

    let bgl = device.create_bind_group_layout(
        Some("wgsl_matrix_bgl"),
        &[
            bgl_entry(0, BufferBindingType::Uniform),
            bgl_entry(1, BufferBindingType::Uniform),
            bgl_entry(2, BufferBindingType::Uniform),
            bgl_entry(3, BufferBindingType::Storage { read_only: false }),
            bgl_entry(4, BufferBindingType::Storage { read_only: false }),
        ],
    );
    let bg = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("wgsl_matrix_bg"),
            layout: &bgl,
            entries: &[
                bg_buf(0, &u_main),
                bg_buf(1, &u_43),
                bg_buf(2, &u_32),
                bg_buf(3, &s_mats),
                bg_buf(4, &s_results),
            ],
        })
        .expect("create bind group");
    let pl = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("wgsl_matrix_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        })
        .expect("create pipeline layout");
    let shader = device.create_shader_wgsl(Some("wgsl_matrix_cs"), WARP_WGSL);
    let cp = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("wgsl_matrix_cp"),
            layout: &pl,
            module: &shader,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("create compute pipeline");

    let mut enc = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("wgsl_matrix_enc") })
        .expect("create encoder");
    {
        let mut pass = enc
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("wgsl_matrix_pass") })
            .expect("begin compute pass");
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]).expect("set bind group");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&s_results, 0, &readback, 0, 256).expect("copy readback");
    queue.submit([enc.finish().expect("finish encoder")]).expect("submit");
    device.poll(PollType::wait_indefinitely()).expect("wait GPU");

    readback.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok(), "map readback failed"));
    device.poll(PollType::Poll).expect("poll map");
    let raw = readback.get_mapped_range(0..256).expect("get mapped range").to_vec();
    readback.unmap().expect("unmap readback");
    let got: Vec<f32> = raw
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
        .collect();

    let mut expected = Vec::new();
    expected.extend(mat_vec(&m44, 4, 4, &v4));
    expected.extend(mat_vec(&m34, 3, 4, &v3));
    expected.extend(mat_vec(&m43, 4, 3, &v4));
    expected.push(canary43);
    expected.extend(mat_vec(&m32, 3, 2, &v3));
    expected.extend(canary32);
    expected.extend(mat_vec(&rot, 2, 2, &p2));
    expected.extend(&m44[12..16]);
    expected.extend(vec_mat(&v4, &m44, 4, 4));
    expected.extend(mat_mat(&s0, 4, 4, &m44, 4));

    for (idx, (&g, &e)) in got.iter().zip(&expected).enumerate() {
        assert!((g - e).abs() < 1e-5, "slot {idx}: got {g}, expected {e}");
    }

    const ARR_WGSL: &str = r#"
struct UArr22 { a22: array<mat2x2<f32>, 2>, canary: vec4<f32> }
struct UArr32 { a32: array<mat3x2<f32>, 2> }
@group(0) @binding(0) var<uniform> u22: UArr22;
@group(0) @binding(1) var<uniform> u32a: UArr32;
@group(0) @binding(2) var<storage, read_write> results: array<f32>;
@compute @workgroup_size(1)
fn cs_main() {
    let p0 = u22.a22[0u] * vec2f(1.0, 2.0);
    let p1 = u22.a22[1u] * vec2f(1.0, 2.0);
    let q0 = u32a.a32[0u] * vec3f(2.0, -1.0, 3.0);
    let q1 = u32a.a32[1u] * vec3f(2.0, -1.0, 3.0);
    results[0u] = p0.x; results[1u] = p0.y;
    results[2u] = p1.x; results[3u] = p1.y;
    results[4u] = q0.x; results[5u] = q0.y;
    results[6u] = q1.x; results[7u] = q1.y;
    results[8u] = u22.canary.x; results[9u] = u22.canary.y;
}
"#;
    let a22_0 = [1.0f32, 2.0, 3.0, 4.0];
    let a22_1 = [-2.0f32, 0.5, 1.5, 3.0];
    let a32_0 = [1.0f32, -1.0, 2.0, 3.0, -0.5, 4.0];
    let a32_1 = [0.5f32, 2.5, -1.0, 1.0, 3.0, -2.0];
    let b_u22 = mk_buf(&device, "u22", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &a22_0);
        write_f32s(d, 16, &a22_1);
        write_f32s(d, 32, &[11.25, -22.5, 0.0, 0.0]);
    });
    let b_u32 = mk_buf(&device, "u32a", BufferUsages::UNIFORM | BufferUsages::COPY_DST, |d| {
        write_f32s(d, 0, &a32_0);
        write_f32s(d, 32, &a32_1);
    });
    let bgl2 = device.create_bind_group_layout(
        Some("arr_bgl"),
        &[
            bgl_entry(0, BufferBindingType::Uniform),
            bgl_entry(1, BufferBindingType::Uniform),
            bgl_entry(2, BufferBindingType::Storage { read_only: false }),
        ],
    );
    let bg2 = device
        .create_bind_group(&Dx12BindGroupDescriptor {
            label: Some("arr_bg"),
            layout: &bgl2,
            entries: &[bg_buf(0, &b_u22), bg_buf(1, &b_u32), bg_buf(2, &s_results)],
        })
        .expect("create arr bg");
    let pl2 = device
        .create_pipeline_layout(&Dx12PipelineLayoutDescriptor {
            label: Some("arr_pl"),
            bind_group_layouts: &[Some(&bgl2)],
            immediate_size: 0,
        })
        .expect("create arr pl");
    let sh2 = device.create_shader_wgsl(Some("arr_cs"), ARR_WGSL);
    let cp2 = device
        .create_compute_pipeline(&Dx12ComputePipelineDescriptor {
            label: Some("arr_cp"),
            layout: &pl2,
            module: &sh2,
            entry_point: "cs_main",
            constants: &[],
        })
        .expect("create arr cp");
    let mut enc2 = device
        .create_command_encoder(&CommandEncoderDescriptor { label: Some("arr_enc") })
        .expect("create arr enc");
    {
        let mut pass = enc2
            .begin_compute_pass(&Dx12ComputePassDescriptor { label: Some("arr_pass") })
            .expect("begin arr pass");
        pass.set_pipeline(&cp2);
        pass.set_bind_group(0, &bg2, &[]).expect("set arr bg");
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc2.copy_buffer_to_buffer(&s_results, 0, &readback, 0, 256).expect("copy arr rb");
    queue.submit([enc2.finish().expect("finish arr enc")]).expect("submit arr");
    device.poll(PollType::wait_indefinitely()).expect("wait arr GPU");
    readback.map_async(MapMode::Read, 0..256, |r| assert!(r.is_ok()));
    device.poll(PollType::Poll).expect("poll arr map");
    let raw2 = readback.get_mapped_range(0..256).expect("map arr").to_vec();
    readback.unmap().expect("unmap arr");
    let got2: Vec<f32> = raw2.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
    let mut exp2 = Vec::new();
    exp2.extend(mat_vec(&a22_0, 2, 2, &[1.0, 2.0]));
    exp2.extend(mat_vec(&a22_1, 2, 2, &[1.0, 2.0]));
    exp2.extend(mat_vec(&a32_0, 3, 2, &[2.0, -1.0, 3.0]));
    exp2.extend(mat_vec(&a32_1, 3, 2, &[2.0, -1.0, 3.0]));
    exp2.extend([11.25, -22.5]);
    for (idx, (&g, &e)) in got2.iter().zip(&exp2).enumerate() {
        assert!((g - e).abs() < 1e-5, "arr slot {idx}: got {g}, expected {e}");
    }
}
#[cfg(all(target_os = "windows", feature = "dx12-backend"))]
#[test]
fn dx12_warp_draw_first_vertex_and_first_instance_offsets() {
    use std::borrow::Cow;

    use crate::dx12::exports::{self, util::DeviceExt as _};
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
        Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor, DeviceDescriptor,
        ErrorFilter, Extent3d, IndexFormat, InstanceDescriptor, LoadOp, MapMode, MultisampleState,
        Operations, PipelineCompilationOptions, PollType, PrimitiveState, PrimitiveTopology,
        RequestAdapterOptions, ShaderModuleDescriptor, ShaderSource, ShaderStages, StoreOp,
        TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDimension, TextureFormat, TextureUsages,
        TextureViewDescriptor, VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode,
    };

    let _installed = install_test_wgsl_hooks();
    crate::register_wgsl_compiler();
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    })) else {
        return;
    };
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open dx12 WARP device");

    const STANDALONE_WGSL: &str = r#"
struct V {
    @builtin(position) pos: vec4f,
    @location(0) color: vec4f,
}

@vertex
fn vs(@builtin(vertex_index) id: u32, @builtin(instance_index) inst: u32) -> V {
    let p = array<vec2f, 3>(vec2f(-1.0, -1.0), vec2f(3.0, -1.0), vec2f(-1.0, 3.0));
    let r = f32(id / 3u + 1u) / 3.0;
    let g = f32(inst + 1u) / 3.0;
    return V(vec4f(p[id % 3u], 0.0, 1.0), vec4f(r, g, 0.0, 1.0));
}

@fragment
fn fs(v: V) -> @location(0) vec4f {
    return v.color;
}
"#;

    const BUFFERED_WGSL: &str = r#"
struct Gain {
    mask: vec4<f32>,
}

@group(0) @binding(0) var<uniform> gain: Gain;

struct RawIn {
    @builtin(vertex_index) vid: u32,
    @builtin(instance_index) iid: u32,
    @location(0) vdata: vec4<f32>,
    @location(1) idata: vec4<f32>,
}
alias VsIn = RawIn;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vs(inp: VsIn) -> VsOut {
    let p = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let v_ok = inp.vid == u32(inp.vdata.x + 0.5);
    let i_ok = inp.iid == u32(inp.idata.x + 0.5);
    var r: f32 = 0.0;
    var g: f32 = 0.0;
    var b: f32 = 0.0;
    if (v_ok) {
        r = f32(inp.vid / 3u + 1u) / 3.0;
    }
    if (i_ok) {
        g = f32(inp.iid + 1u) / 3.0;
    }
    if (v_ok && i_ok) {
        b = 1.0;
    }
    return VsOut(vec4<f32>(p[inp.vid % 3u], 0.0, 1.0), vec4<f32>(r, g, b, 1.0) * gain.mask);
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    return v.color;
}
"#;

    let targets = [Some(ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    })];
    let prim =
        PrimitiveState { topology: PrimitiveTopology::TriangleList, cull_mode: None, ..Default::default() };

    let empty_pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("offsets_empty_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let standalone_sm = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("offsets_standalone"),
        source: ShaderSource::Wgsl(Cow::Borrowed(STANDALONE_WGSL)),
    });
    let standalone_pso = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("offsets_standalone_pso"),
        layout: Some(&empty_pl),
        vertex: exports::VertexState {
            module: &standalone_sm,
            entry_point: Some("vs"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: prim,
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &standalone_sm,
            entry_point: Some("fs"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &targets,
        }),
        multiview_mask: None,
        cache: None,
    });

    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("offsets_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::VERTEX,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let buf_pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("offsets_buf_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let mut gain_data = [0.0f32; 64];
    gain_data[..4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let gain_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("offsets_gain"),
        contents: bytemuck::cast_slice(&gain_data),
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("offsets_bg"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry { binding: 0, resource: gain_buf.as_entire_binding() }],
    });

    let vdata: [[f32; 4]; 9] = core::array::from_fn(|i| [i as f32, 0.0, 0.0, 0.0]);
    let idata: [[f32; 4]; 3] = core::array::from_fn(|i| [i as f32, 0.0, 0.0, 0.0]);
    let vbuf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("offsets_vb"),
        contents: bytemuck::cast_slice(&vdata),
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
    });
    let ibuf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("offsets_ib_inst"),
        contents: bytemuck::cast_slice(&idata),
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
    });
    let indices: [u16; 6] = [3, 4, 5, 4, 5, 6];
    let idx_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("offsets_idx"),
        contents: bytemuck::cast_slice(&indices),
        usage: BufferUsages::INDEX | BufferUsages::COPY_DST,
    });

    let v_attr = [VertexAttribute { format: VertexFormat::Float32x4, offset: 0, shader_location: 0 }];
    let i_attr = [VertexAttribute { format: VertexFormat::Float32x4, offset: 0, shader_location: 1 }];
    let buffered_sm = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("offsets_buffered"),
        source: ShaderSource::Wgsl(Cow::Borrowed(BUFFERED_WGSL)),
    });
    let buffered_pso = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("offsets_buffered_pso"),
        layout: Some(&buf_pl),
        vertex: exports::VertexState {
            module: &buffered_sm,
            entry_point: Some("vs"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[
                Some(VertexBufferLayout {
                    array_stride: 16,
                    step_mode: VertexStepMode::Vertex,
                    attributes: &v_attr,
                }),
                Some(VertexBufferLayout {
                    array_stride: 16,
                    step_mode: VertexStepMode::Instance,
                    attributes: &i_attr,
                }),
            ],
        },
        primitive: prim,
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &buffered_sm,
            entry_point: Some("fs"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &targets,
        }),
        multiview_mask: None,
        cache: None,
    });

    // 16 contiguous 4x4 slots (64x4 RGBA8, 256-byte row pitch).
    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("offsets_rt"),
        size: Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&TextureViewDescriptor::default());
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("offsets_rb"),
        size: 64 * 4 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("offsets_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        let select_slot = |rp: &mut exports::RenderPass<'_>, slot: u32| {
            let x = slot * 4;
            rp.set_viewport(x as f32, 0.0, 4.0, 4.0, 0.0, 1.0);
            rp.set_scissor_rect(x, 0, 4, 4);
        };

        // Standalone vertex_index / instance_index on empty layout (special constants at b0, space0).
        rp.set_pipeline(&standalone_pso);
        for (slot, (verts, insts)) in [
            (0..3, 0..1),
            (3..6, 0..1),
            (6..9, 0..1),
            (0..3, 1..2),
            (0..3, 2..3),
            (3..6, 2..3),
            (0..3, 0..1),
        ]
        .into_iter()
        .enumerate()
        {
            select_slot(&mut rp, slot as u32);
            rp.draw(verts, insts);
        }

        // Struct input + vertex/instance buffers + uniform CBV (special constants at b1, space0).
        rp.set_pipeline(&buffered_pso);
        rp.set_bind_group(0, &bg, &[]);
        rp.set_vertex_buffer(0, vbuf.slice(..));
        rp.set_vertex_buffer(1, ibuf.slice(..));
        rp.set_index_buffer(idx_buf.slice(..), IndexFormat::Uint16);

        select_slot(&mut rp, 7);
        rp.draw(0..3, 0..1);
        select_slot(&mut rp, 8);
        rp.draw(3..6, 1..2);
        select_slot(&mut rp, 9);
        rp.draw(6..9, 2..3);
        select_slot(&mut rp, 10);
        rp.draw_indexed(0..3, 0, 2..3);
        select_slot(&mut rp, 11);
        rp.draw_indexed(0..3, 3, 1..2);
        select_slot(&mut rp, 12);
        rp.draw_indexed(3..6, -1, 0..1);
        select_slot(&mut rp, 13);
        rp.draw(0..3, 0..1);
    }
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "firstVertex/firstInstance draw pass must produce zero DX12 validation errors"
    );

    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &readback,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
        },
        Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll submit");
    device.poll(PollType::Poll).expect("poll map");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped pixels");
        let px = |slot: usize| &bytes[(2 * 64 + slot * 4 + 2) * 4..(2 * 64 + slot * 4 + 3) * 4];
        let expected: [(&str, [u8; 4]); 14] = [
            ("standalone draw(0..3, 0..1)", [85, 85, 0, 255]),
            ("standalone draw(3..6, 0..1)", [170, 85, 0, 255]),
            ("standalone draw(6..9, 0..1)", [255, 85, 0, 255]),
            ("standalone draw(0..3, 1..2)", [85, 170, 0, 255]),
            ("standalone draw(0..3, 2..3)", [85, 255, 0, 255]),
            ("standalone draw(3..6, 2..3)", [170, 255, 0, 255]),
            ("standalone reset draw(0..3, 0..1)", [85, 85, 0, 255]),
            ("buffered draw(0..3, 0..1)", [85, 85, 255, 255]),
            ("buffered draw(3..6, 1..2)", [170, 170, 255, 255]),
            ("buffered draw(6..9, 2..3)", [255, 255, 255, 255]),
            ("buffered draw_indexed(0..3, 0, 2..3)", [170, 255, 255, 255]),
            ("buffered draw_indexed(0..3, 3, 1..2)", [255, 170, 255, 255]),
            ("buffered draw_indexed(3..6, -1, 0..1)", [170, 85, 255, 255]),
            ("buffered reset draw(0..3, 0..1)", [85, 85, 255, 255]),
        ];
        for (slot, (label, exp)) in expected.into_iter().enumerate() {
            assert_eq!(px(slot), &exp, "{label} (slot {slot})");
        }
    }
    readback.unmap();
}
