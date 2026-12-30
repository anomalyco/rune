//! Real-GPU integration tests for WGSL `enable subgroups;` on Rune's native Metal backend.

#![cfg(all(
    target_vendor = "apple",
    feature = "metal-backend",
    feature = "metal-wgsl-compiler",
    not(feature = "test-gpu-noop")
))]

use rune_gpu::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindGroupLayoutEntry,
    BindingType, BufferBindingType, BufferDescriptor, BufferUsages, ColorTargetState, ColorWrites,
    CommandEncoderDescriptor, ComputePassDescriptor, ComputePipelineDescriptor, DeviceDescriptor,
    ErrorFilter, Features, FragmentState, Instance, InstanceDescriptor, MapMode,
    PipelineCompilationOptions, PipelineLayoutDescriptor, PollType, PrimitiveState,
    PrimitiveTopology, RenderPipelineDescriptor, RequestAdapterOptions, ShaderModuleDescriptor,
    ShaderSource, ShaderStages, TextureFormat, VertexState,
};

const STRIDE: usize = 16;
const LANES: usize = 64;

const COMPUTE_WGSL: &str = r#"
enable subgroups;

@group(0) @binding(0) var<storage, read_write> dst: array<u32>;

@compute @workgroup_size(64)
fn main(
    @builtin(global_invocation_id) gid: vec3<u32>,
    @builtin(subgroup_invocation_id) lane: u32,
    @builtin(subgroup_size) sg_size: u32,
) {
    let base = gid.x * 16u;
    let ballot = subgroupBallot((lane & 1u) == 0u);
    let mul_in = select(1u, 2u, lane < 3u);
    dst[base + 0u] = lane;
    dst[base + 1u] = sg_size;
    dst[base + 2u] = subgroupAdd(1u);
    dst[base + 3u] = subgroupExclusiveAdd(1u);
    dst[base + 4u] = subgroupInclusiveAdd(1u);
    dst[base + 5u] = subgroupMin(lane + 10u);
    dst[base + 6u] = subgroupMax(lane + 10u);
    dst[base + 7u] = subgroupOr(1u << (lane & 7u));
    dst[base + 8u] = subgroupAnd(0xFFu);
    dst[base + 9u] = subgroupBroadcast(lane + 100u, 2u);
    dst[base + 10u] = subgroupBroadcastFirst(lane + 200u);
    dst[base + 11u] = subgroupShuffleXor(lane, 1u);
    dst[base + 12u] = select(0u, 1u, subgroupElect())
        | select(0u, 2u, subgroupAll(lane < sg_size))
        | select(0u, 4u, subgroupAny(lane == 3u));
    dst[base + 13u] = ballot.x;
    dst[base + 14u] = subgroupMul(mul_in)
        + subgroupExclusiveMul(mul_in) * 16u
        + subgroupInclusiveMul(mul_in) * 256u;
    dst[base + 15u] = quadBroadcast(lane, 1u)
        + quadSwapX(lane) * 64u
        + quadSwapY(lane) * 4096u
        + quadSwapDiagonal(lane) * 262144u;
}
"#;

const FRAGMENT_WGSL: &str = r#"
enable subgroups;

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(f32((vi & 1u) * 2u) - 1.0, 1.0 - f32(((vi >> 1u) & 1u) * 2u), 0.0, 1.0);
}

struct FsIn {
    @builtin(subgroup_invocation_id) lane: u32,
    @builtin(subgroup_size) sg_size: u32,
}

@fragment
fn fs(inp: FsIn) -> @location(0) vec4<f32> {
    let merged = subgroupOr(1u << (inp.lane & 3u));
    let shifted = subgroupShuffleDown(inp.lane, 1u) + subgroupShuffleUp(inp.lane, 1u);
    let xored = subgroupXor(inp.lane);
    let sh = subgroupShuffle(inp.lane, 0u);
    return vec4<f32>(f32(merged + sh), f32(shifted), f32(xored), f32(inp.sg_size));
}
"#;

fn install_metal_wgsl_hooks() {
    use rune_gpu::wgsl_hooks::{
        HookShaderStage, MslEmitRequest, MslEmitResponse, ParsedWgsl, WgslHookTable,
    };
    use rune_wgsl::{MslBindTarget, MslOptions, ValidatedModule, WgslCapabilities, WgslStage};

    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        fn parse_msl(label: &str, source: &str) -> Result<ParsedWgsl, String> {
            let module = rune_wgsl::parse_and_validate_with_caps(source, WgslCapabilities::all())
                .map_err(|e| format!("{label}: {e}"))?;
            Ok(Box::new(module))
        }
        fn emit_msl(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String> {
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
            opts.overrides.extend(req.constants.iter().map(|&(k, v)| (k.to_owned(), v)));
            let out = rune_wgsl::msl::emit_msl(module, &opts).map_err(|e| format!("{name}: {e}"))?;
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
        let _installed = rune_gpu::wgsl_hooks::install_wgsl_hooks(WgslHookTable {
            parse_msl,
            emit_msl,
            emit_hlsl: |_| Err("HLSL hook unused in metal_subgroups".to_owned()),
            emit_spv: |_| Err("SPIR-V hook unused in metal_subgroups".to_owned()),
            parse_spv: |_, _, _| Err("SPIR-V hook unused in metal_subgroups".to_owned()),
            emit_spv_stage: |_, _| Err("SPIR-V hook unused in metal_subgroups".to_owned()),
        });
        rune_gpu::register_metal_wgsl_compiler();
    });
}

#[test]
fn metal_subgroups_gate_compute_and_fragment() {
    install_metal_wgsl_hooks();
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
    else {
        return;
    };

    // 1. Without Features::SUBGROUP, `enable subgroups;` must fail cleanly with a Validation error.
    let (plain_dev, _) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open default Metal device");
    let val_scope = plain_dev.push_error_scope(ErrorFilter::Validation);
    let _bad = plain_dev.create_shader_module(ShaderModuleDescriptor {
        label: Some("sg_disabled"),
        source: ShaderSource::Wgsl(COMPUTE_WGSL.into()),
    });
    let err = rune_core::task::block_on(val_scope.pop())
        .expect("`enable subgroups;` without Features::SUBGROUP must emit a validation error");
    assert!(err.to_string().contains("SUBGROUP"), "unexpected error: {err}");

    if !adapter.features().contains(Features::SUBGROUP) {
        return;
    }
    let info = adapter.get_info();
    assert!(info.subgroup_min_size >= 4 && info.subgroup_max_size <= 64, "{info:?}");
    assert!(info.subgroup_min_size <= info.subgroup_max_size, "{info:?}");

    // 2. With Features::SUBGROUP, run the compute kernel and verify every lane's results.
    let (device, queue) = rune_core::task::block_on(adapter.request_device(&DeviceDescriptor {
        required_features: Features::SUBGROUP,
        ..Default::default()
    }))
    .expect("open Metal device with Features::SUBGROUP");

    let val_scope = device.push_error_scope(ErrorFilter::Validation);
    let int_scope = device.push_error_scope(ErrorFilter::Internal);

    let module = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("sg_compute"),
        source: ShaderSource::Wgsl(COMPUTE_WGSL.into()),
    });
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::COMPUTE,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Storage { read_only: false },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let cp = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: Some("sg_cp"),
        layout: Some(&pl),
        module: &module,
        entry_point: Some("main"),
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });

    let byte_len = (LANES * STRIDE * 4) as u64;
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("sg_out"),
        size: byte_len,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("sg_rb"),
        size: byte_len,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
    });
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut pass = enc.begin_compute_pass(&ComputePassDescriptor::default());
        pass.set_pipeline(&cp);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(1, 1, 1);
    }
    enc.copy_buffer_to_buffer(&buf, 0, &rb, 0, Some(byte_len));
    queue.submit([enc.finish()]);

    let slice = rb.slice(..);
    slice.map_async(MapMode::Read, |r| assert!(r.is_ok()));
    device.poll(PollType::wait_indefinitely()).expect("poll compute");
    let mapped = slice.get_mapped_range().expect("mapped");
    let words: Vec<u32> = mapped
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    drop(mapped);
    rb.unmap();

    for i in 0..LANES {
        let row = &words[i * STRIDE..(i + 1) * STRIDE];
        let lane = row[0];
        let sg = row[1];
        assert!(sg >= info.subgroup_min_size && sg <= info.subgroup_max_size, "sg={sg}");
        assert_eq!(row[2], sg, "subgroupAdd lane {lane}");
        assert_eq!(row[3], lane, "subgroupExclusiveAdd lane {lane}");
        assert_eq!(row[4], lane + 1, "subgroupInclusiveAdd lane {lane}");
        assert_eq!(row[5], 10, "subgroupMin lane {lane}");
        assert_eq!(row[6], 10 + sg - 1, "subgroupMax lane {lane}");
        if sg >= 8 {
            assert_eq!(row[7], 0xFF, "subgroupOr lane {lane}");
        }
        assert_eq!(row[8], 0xFF, "subgroupAnd lane {lane}");
        assert_eq!(row[9], 102, "subgroupBroadcast lane {lane}");
        assert_eq!(row[10], 200, "subgroupBroadcastFirst lane {lane}");
        assert_eq!(row[11], lane ^ 1, "subgroupShuffleXor lane {lane}");
        let want_flags = u32::from(lane == 0) | 2 | 4;
        assert_eq!(row[12], want_flags, "elect/all/any lane {lane}");
        let want_ballot = if sg >= 32 { 0x5555_5555 } else { 0x5555_5555 & ((1u32 << sg) - 1) };
        assert_eq!(row[13], want_ballot, "subgroupBallot lane {lane}");
        let ex_mul = 1u32 << lane.min(3);
        let in_mul = 1u32 << (lane + 1).min(3);
        assert_eq!(row[14], 8 + ex_mul * 16 + in_mul * 256, "mul/scan lane {lane}");
        let q_base = lane & !3;
        let want_quad = (q_base + 1)
            + (lane ^ 1) * 64
            + (lane ^ 2) * 4096
            + (lane ^ 3) * 262144;
        assert_eq!(row[15], want_quad, "quad ops lane {lane}");
    }

    // 3. Fragment shader with subgroupOr + hoisted subgroup builtins compiles cleanly.
    let fs_mod = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("sg_frag"),
        source: ShaderSource::Wgsl(FRAGMENT_WGSL.into()),
    });
    let empty_pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let _rp = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("sg_rp"),
        layout: Some(&empty_pl),
        vertex: VertexState {
            module: &fs_mod,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(FragmentState {
            module: &fs_mod,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(ColorTargetState {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: ColorWrites::ALL,
            })],
        }),
        primitive: PrimitiveState {
            topology: PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    });

    if let Some(err) = rune_core::task::block_on(int_scope.pop()) {
        panic!("unexpected internal Metal error: {err}");
    }
    if let Some(err) = rune_core::task::block_on(val_scope.pop()) {
        panic!("unexpected validation Metal error: {err}");
    }
    println!("verified Metal subgroups on {} (subgroup size {}..={})", info.name, info.subgroup_min_size, info.subgroup_max_size);
}
