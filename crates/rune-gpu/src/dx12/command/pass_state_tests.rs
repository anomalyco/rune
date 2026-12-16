//! Deterministic state-machine tests and live WARP GPU pixel readback test for deferred DX12 pass
//! binding, root-signature switching, and vertex-buffer stride rebinding.

use std::sync::Arc;

use super::pass_state::{
    ComputePassState, Dx12GraphicsPipelineRef, Dx12GroupRef, Dx12PipelineRef, GraphicsCommandSink,
    GraphicsPassState, MAX_VERTEX_BUFFERS, RootCommandSink, SpecialConstantsOp,
};
use crate::dx12::pipeline::{BindGroupRootInfo, DynamicBufferEntry, MAX_BIND_GROUPS};

#[derive(Clone, Debug)]
struct MockGroup {
    id: usize,
    view_table: Option<u64>,
    dynamic_buffers: Vec<DynamicBufferEntry>,
}

impl Dx12GroupRef for MockGroup {
    fn identity(&self) -> usize {
        self.id
    }

    fn view_table_gpu(&self) -> Option<u64> {
        self.view_table
    }

    fn dynamic_buffers(&self) -> &[DynamicBufferEntry] {
        &self.dynamic_buffers
    }
}

#[derive(Clone, Debug)]
struct MockPipeline {
    sig: usize,
    pso: usize,
    bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
    immediates_root: Option<(u32, u32)>,
    sampler_heap_root: Option<u32>,
    special_constants_root: u32,
    topology: u32,
    vertex_strides: Vec<u32>,
}

impl Dx12PipelineRef for MockPipeline {
    fn signature_ptr(&self) -> usize {
        self.sig
    }

    fn pso_ptr(&self) -> usize {
        self.pso
    }

    fn bind_group_info(&self, slot: usize) -> Option<BindGroupRootInfo> {
        self.bind_groups.get(slot).copied().flatten()
    }

    fn immediates_root(&self) -> Option<(u32, u32)> {
        self.immediates_root
    }

    fn sampler_heap_root(&self) -> Option<u32> {
        self.sampler_heap_root
    }

    fn special_constants_root(&self) -> u32 {
        self.special_constants_root
    }
}

impl Dx12GraphicsPipelineRef for MockPipeline {
    type Topology = u32;

    fn topology(&self) -> u32 {
        self.topology
    }

    fn vertex_strides(&self) -> &[u32] {
        &self.vertex_strides
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Cmd {
    RootSig(usize),
    Pso(usize),
    SamplerHeap(u32),
    Prepare(usize),
    FlushBarriers,
    Table(u32, u64),
    Cbv(u32, u64),
    Constants(u32, u32, Vec<u32>),
    Topology(u32),
    Vbo(u32, u64, u32, u32),
}

#[derive(Default)]
struct RecordingSink {
    cmds: Vec<Cmd>,
}

impl RecordingSink {
    fn take(&mut self) -> Vec<Cmd> {
        core::mem::take(&mut self.cmds)
    }
}

impl RootCommandSink<MockPipeline, MockGroup> for RecordingSink {
    fn set_root_signature(&mut self, pipeline: &MockPipeline) {
        self.cmds.push(Cmd::RootSig(pipeline.sig));
    }

    fn set_pipeline_state(&mut self, pipeline: &MockPipeline) {
        self.cmds.push(Cmd::Pso(pipeline.pso));
    }

    fn set_sampler_heap(&mut self, root_index: u32) {
        self.cmds.push(Cmd::SamplerHeap(root_index));
    }

    fn prepare_bind_group(&mut self, group: &MockGroup) {
        self.cmds.push(Cmd::Prepare(group.id));
    }

    fn flush_barriers(&mut self) {
        self.cmds.push(Cmd::FlushBarriers);
    }

    fn set_descriptor_table(&mut self, root_index: u32, gpu_ptr: u64) {
        self.cmds.push(Cmd::Table(root_index, gpu_ptr));
    }

    fn set_root_cbv(&mut self, root_index: u32, gpu_va: u64) {
        self.cmds.push(Cmd::Cbv(root_index, gpu_va));
    }

    fn set_root_constants(&mut self, root_index: u32, dest_offset_dwords: u32, values: &[u32]) {
        self.cmds.push(Cmd::Constants(root_index, dest_offset_dwords, values.to_vec()));
    }
}

impl GraphicsCommandSink<MockPipeline, MockGroup> for RecordingSink {
    fn set_primitive_topology(&mut self, topology: u32) {
        self.cmds.push(Cmd::Topology(topology));
    }

    fn set_vertex_buffer(&mut self, slot: u32, gpu_va: u64, size: u32, stride: u32) {
        self.cmds.push(Cmd::Vbo(slot, gpu_va, size, stride));
    }
}

fn info_table(root_idx: u32) -> BindGroupRootInfo {
    BindGroupRootInfo {
        view_table_root_index: Some(root_idx),
        dynamic_uniform_base_root: 0,
        dynamic_uniform_count: 0,
        dynamic_storage_offsets_root: None,
    }
}

fn info_dyn_ubo(root_idx: u32) -> BindGroupRootInfo {
    BindGroupRootInfo {
        view_table_root_index: None,
        dynamic_uniform_base_root: root_idx,
        dynamic_uniform_count: 1,
        dynamic_storage_offsets_root: None,
    }
}

fn uber_1group(pso: usize) -> MockPipeline {
    MockPipeline {
        sig: 0x1000,
        pso,
        bind_groups: [Some(info_table(0)), None, None, None],
        immediates_root: None,
        sampler_heap_root: Some(1),
        special_constants_root: 2,
        topology: 5,
        vertex_strides: vec![128],
    }
}

fn compact_2group() -> MockPipeline {
    MockPipeline {
        sig: 0x2000,
        pso: 3,
        bind_groups: [Some(info_table(0)), Some(info_dyn_ubo(1)), None, None],
        immediates_root: None,
        sampler_heap_root: Some(2),
        special_constants_root: 3,
        topology: 5,
        vertex_strides: vec![24],
    }
}

#[test]
fn draw_rs_interleaved_wide_compact_sequence_and_restoration() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();

    let g0 = MockGroup { id: 10, view_table: Some(0xA000), dynamic_buffers: Vec::new() };
    let style = MockGroup {
        id: 20,
        view_table: None,
        dynamic_buffers: vec![DynamicBufferEntry::Uniform(0xB000)],
    };
    let uber = uber_1group(1);
    let pinned = uber_1group(2);
    let compact = compact_2group();

    let wide_va = 0x1_0000;
    let compact_va = 0x2_0000;

    // 1. set_bind_group(0) & set_vertex_buffer(0, wide) BEFORE set_pipeline(uber_1group).
    state.set_bind_group(0, &g0, &[]).expect("set_bind_group(0) before set_pipeline succeeds");
    state.set_vertex_buffer(0, wide_va, 256).expect("set_vertex_buffer(0, wide)");
    state.set_pipeline(&uber);
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).expect("draw 1");
    let d1 = sink.take();
    assert_eq!(
        d1,
        vec![
            Cmd::RootSig(0x1000),
            Cmd::SamplerHeap(1),
            Cmd::Pso(1),
            Cmd::Prepare(10),
            Cmd::FlushBarriers,
            Cmd::Table(0, 0xA000),
            Cmd::Constants(2, 0, vec![0, 0, 0]),
            Cmd::Topology(5),
            Cmd::Vbo(0, wide_va, 256, 128),
        ]
    );

    // 2. Same-root-signature fast path: uber -> pinned must NOT emit RootSig, SamplerHeap, or g0!
    state.set_pipeline(&pinned);
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).expect("draw uber->pinned");
    let d_fast = sink.take();
    assert_eq!(d_fast, vec![Cmd::Pso(2), Cmd::FlushBarriers]);

    // 3. Switch back to uber, then to compact_2group (1-group -> 2-group).
    state.set_pipeline(&compact);
    state.set_vertex_buffer(0, compact_va, 48).expect("set_vertex_buffer(0, compact)");
    state.set_bind_group(1, &style, &[0]).expect("set_bind_group(1, style, &[0])");
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).expect("draw 2");
    let d2 = sink.take();
    assert_eq!(
        d2,
        vec![
            Cmd::RootSig(0x2000),
            Cmd::SamplerHeap(2),
            Cmd::Pso(3),
            Cmd::Prepare(10),
            Cmd::Prepare(20),
            Cmd::FlushBarriers,
            Cmd::Table(0, 0xA000),
            Cmd::Cbv(1, 0xB000),
            Cmd::Constants(3, 0, vec![0, 0, 0]),
            Cmd::Vbo(0, compact_va, 48, 24),
        ]
    );

    // 4. set_vertex_buffer(0, wide) BEFORE set_pipeline(pinned_1group) -> stride must be 128, not 24.
    state.set_vertex_buffer(0, wide_va, 256).expect("set_vertex_buffer(0, wide)");
    state.set_pipeline(&pinned);
    state.flush_before_draw(SpecialConstantsOp::Set([0, 1, 0]), &mut sink).expect("draw 3");
    let d3 = sink.take();
    assert_eq!(
        d3,
        vec![
            Cmd::RootSig(0x1000),
            Cmd::SamplerHeap(1),
            Cmd::Pso(2),
            Cmd::Prepare(10),
            Cmd::FlushBarriers,
            Cmd::Table(0, 0xA000),
            Cmd::Constants(2, 0, vec![0, 1, 0]),
            Cmd::Vbo(0, wide_va, 256, 128),
        ]
    );

    // 5. pinned_1group -> compact_2group with NO second set_bind_group(0) or set_bind_group(1)!
    //    Must restore Group 0, Group 1 (offset 0), SamplerHeap, _NagaConstants, and stride 24.
    state.set_pipeline(&compact);
    state.set_vertex_buffer(0, compact_va, 48).expect("set_vertex_buffer(0, compact)");
    state.flush_before_draw(SpecialConstantsOp::Set([0, 1, 0]), &mut sink).expect("draw 4");
    let d4 = sink.take();
    assert_eq!(
        d4,
        vec![
            Cmd::RootSig(0x2000),
            Cmd::SamplerHeap(2),
            Cmd::Pso(3),
            Cmd::Prepare(10),
            Cmd::Prepare(20),
            Cmd::FlushBarriers,
            Cmd::Table(0, 0xA000),
            Cmd::Cbv(1, 0xB000),
            Cmd::Constants(3, 0, vec![0, 1, 0]),
            Cmd::Vbo(0, compact_va, 48, 24),
        ]
    );
}

#[test]
fn same_vertex_buffer_rebinds_stride_on_pipeline_switch_without_reset_call() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();
    let g0 = MockGroup { id: 1, view_table: Some(0x10), dynamic_buffers: Vec::new() };
    let style = MockGroup {
        id: 2,
        view_table: None,
        dynamic_buffers: vec![DynamicBufferEntry::Uniform(0x20)],
    };
    state.set_bind_group(0, &g0, &[]).unwrap();
    state.set_bind_group(1, &style, &[256]).unwrap();
    state.set_vertex_buffer(0, 0x9000, 512).unwrap();

    state.set_pipeline(&uber_1group(1));
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Vbo(0, 0x9000, 512, 128)));

    // Same stride, same buffer -> no redundant IASetVertexBuffers.
    state.set_pipeline(&uber_1group(2));
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).unwrap();
    assert!(!sink.take().iter().any(|c| matches!(c, Cmd::Vbo(..))));

    // Stride changes 128 -> 24 without calling set_vertex_buffer -> must re-emit with 24.
    state.set_pipeline(&compact_2group());
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).unwrap();
    let cmds = sink.take();
    assert!(cmds.contains(&Cmd::Vbo(0, 0x9000, 512, 24)));
    assert!(cmds.contains(&Cmd::Cbv(1, 0x20 + 256)));
}

#[test]
fn immediates_and_validation_and_indirect_special_constants() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();

    // Draw before pipeline fails cleanly without emitting commands.
    assert!(state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).is_err());
    assert!(sink.take().is_empty());

    let mut with_imm = uber_1group(1);
    with_imm.sig = 0x3000;
    with_imm.immediates_root = Some((0, 4));
    with_imm.bind_groups = [None, None, None, None];
    with_imm.sampler_heap_root = None;
    with_imm.special_constants_root = 1;
    with_imm.vertex_strides.clear();

    let mut no_imm = with_imm.clone();
    no_imm.sig = 0x4000;
    no_imm.pso = 2;
    no_imm.immediates_root = None;
    no_imm.special_constants_root = 0;

    // Immediates staged before set_pipeline flush on draw.
    state.set_immediates(0, bytemuck::cast_slice(&[11u32, 22u32]));
    state.set_pipeline(&with_imm);
    state.flush_before_draw(SpecialConstantsOp::ZeroIfDirty, &mut sink).unwrap();
    let cmds = sink.take();
    assert!(cmds.contains(&Cmd::Constants(0, 0, vec![11, 22])));
    assert!(cmds.contains(&Cmd::Constants(1, 0, vec![0, 0, 0])));

    // Second indirect draw with unchanged root signature skips redundant ZeroIfDirty constants.
    state.flush_before_draw(SpecialConstantsOp::ZeroIfDirty, &mut sink).unwrap();
    assert!(!sink.take().iter().any(|c| matches!(c, Cmd::Constants(..))));

    // Root-signature round-trip restores staged immediates.
    state.set_pipeline(&no_imm);
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).unwrap();
    sink.take();
    state.set_pipeline(&with_imm);
    state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Constants(0, 0, vec![11, 22])));

    // Out-of-range vertex buffer / bind group slots, non-empty unbind offsets, and poisoned slot.
    assert!(state.set_vertex_buffer(MAX_VERTEX_BUFFERS as u32, 0, 0).is_err());
    assert!(state.clear_bind_group(MAX_BIND_GROUPS as u32, &[]).is_err());
    assert!(state.clear_bind_group(0, &[0]).is_err());
    state.set_pipeline(&uber_1group(9));
    assert!(state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).is_err());
    assert!(sink.take().is_empty());
    state.poison_bind_group(0).unwrap();
    assert!(state.flush_before_draw(SpecialConstantsOp::Set([0, 0, 0]), &mut sink).is_err());
    assert!(sink.take().is_empty());
}

#[test]
fn compute_pass_state_defers_binds_interleaves_dynamic_offsets_and_resets() {
    let mut state = ComputePassState::new();
    let mut sink = RecordingSink::default();

    let interleaved_info = BindGroupRootInfo {
        view_table_root_index: Some(0),
        dynamic_uniform_base_root: 1,
        dynamic_uniform_count: 1,
        dynamic_storage_offsets_root: Some((2, 1)),
    };
    let cp = MockPipeline {
        sig: 0x5000,
        pso: 10,
        bind_groups: [Some(interleaved_info), None, None, None],
        immediates_root: None,
        sampler_heap_root: Some(3),
        special_constants_root: 4,
        topology: 0,
        vertex_strides: Vec::new(),
    };
    let group = MockGroup {
        id: 7,
        view_table: Some(0xC000),
        dynamic_buffers: vec![DynamicBufferEntry::Storage, DynamicBufferEntry::Uniform(0xD000)],
    };

    // Wrong offset count fails immediately.
    assert!(state.set_bind_group(0, &group, &[64]).is_err());
    // Deferred bind before set_pipeline succeeds.
    state.set_bind_group(0, &group, &[64, 256]).unwrap();
    state.set_pipeline(&cp);
    state.validate_ready().unwrap();
    state.flush_before_dispatch(SpecialConstantsOp::Set([4, 2, 1]), &mut sink).unwrap();
    assert_eq!(
        sink.take(),
        vec![
            Cmd::RootSig(0x5000),
            Cmd::SamplerHeap(3),
            Cmd::Pso(10),
            Cmd::Prepare(7),
            Cmd::FlushBarriers,
            Cmd::Table(0, 0xC000),
            Cmd::Cbv(1, 0xD000 + 256),
            Cmd::Constants(2, 0, vec![64]),
            Cmd::Constants(4, 0, vec![4, 2, 1]),
        ]
    );

    // Indirect dispatch skips CPU special constants and invalidates cached [x, y, z].
    state.flush_before_dispatch(SpecialConstantsOp::Skip, &mut sink).unwrap();
    assert_eq!(sink.take(), vec![Cmd::FlushBarriers]);
    state.invalidate_special_constants();
    state.flush_before_dispatch(SpecialConstantsOp::Set([4, 2, 1]), &mut sink).unwrap();
    assert_eq!(sink.take(), vec![Cmd::FlushBarriers, Cmd::Constants(4, 0, vec![4, 2, 1])]);

    // Reset clears staged pipeline and groups across pass boundaries.
    state.reset();
    assert!(state.active_pipeline().is_none());
    assert!(state.validate_ready().is_err());
}

#[test]
fn dx12_warp_interleaved_wide_and_compact_single_pass() {
    use crate::dx12::exports::{self, util::DeviceExt as _};
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferSize,
        BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor,
        DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor, LoadOp, MapMode,
        MultisampleState, Operations, PipelineCompilationOptions, PollType, PrimitiveState,
        PrimitiveTopology, RequestAdapterOptions, ShaderStages, StoreOp, TexelCopyBufferInfo,
        TexelCopyBufferLayout, TextureDimension, TextureFormat, TextureUsages,
        TextureViewDescriptor, VertexAttribute, VertexBufferLayout, VertexFormat, VertexStepMode,
    };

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

    let wide_hlsl = "
cbuffer Group0 : register(b0, space0) { float4 g0_mask; };
cbuffer NagaConstants : register(b1, space0) { uint first_vertex; uint first_instance; uint pad; };
struct VsIn { float4 bounds : LOC0; float4 color : LOC1; float4 tail : LOC2; };
struct VsOut { float4 pos : SV_Position; float4 color : COLOR0; };
VsOut vs_main(VsIn i, uint vid : SV_VertexID) {
    float2 c = float2((vid & 1u) != 0u ? 1.0 : 0.0, (vid & 2u) != 0u ? 1.0 : 0.0);
    uint expected_fi = (i.bounds.x > -0.1) ? 1u : 0u;
    float ok = (first_instance == expected_fi) ? 1.0 : 0.0;
    VsOut o;
    o.pos = float4(lerp(i.bounds.x, i.bounds.y, c.x), lerp(-1.0, 1.0, c.y), 0.0, 1.0);
    o.color = i.color * i.tail * ok;
    return o;
}
float4 ps_main(VsOut i) : SV_Target { return i.color * g0_mask; }
";
    let compact_hlsl = "
cbuffer Group0 : register(b0, space0) { float4 g0_mask; };
cbuffer Style : register(b1, space0) { float4 style_color; };
cbuffer NagaConstants : register(b2, space0) { uint first_vertex; uint first_instance; uint pad; };
struct VsIn { float2 bounds : LOC0; float4 color : LOC1; };
struct VsOut { float4 pos : SV_Position; float4 color : COLOR0; float ok : TEXCOORD0; };
VsOut vs_main(VsIn i, uint vid : SV_VertexID) {
    float2 c = float2((vid & 1u) != 0u ? 1.0 : 0.0, (vid & 2u) != 0u ? 1.0 : 0.0);
    uint expected_fi = (i.bounds.x > 0.0) ? 1u : 0u;
    VsOut o;
    o.pos = float4(lerp(i.bounds.x, i.bounds.y, c.x), lerp(-1.0, 1.0, c.y), 0.0, 1.0);
    o.color = i.color;
    o.ok = (first_instance == expected_fi) ? 1.0 : 0.0;
    return o;
}
float4 ps_main(VsOut i) : SV_Target { return (i.color + style_color) * g0_mask * i.ok; }
";
    let compile = |label: &str, src: &str, entry: &str, profile: &str| {
        exports::ShaderModule {
            raw: Some(Arc::new(
                device.0.create_shader_hlsl(Some(label), src, entry, profile).expect("compile HLSL"),
            )),
        }
    };
    let wide_vs = compile("wide_vs", wide_hlsl, "vs_main", "vs_5_1");
    let wide_ps = compile("wide_ps", wide_hlsl, "ps_main", "ps_5_1");
    let compact_vs = compile("compact_vs", compact_hlsl, "vs_main", "vs_5_1");
    let compact_ps = compile("compact_ps", compact_hlsl, "ps_main", "ps_5_1");

    let bgl0 = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("g0"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::VERTEX_FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let bgl1 = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("g1_style"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::VERTEX_FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: BufferSize::new(16),
            },
            count: None,
        }],
    });
    let layout_1g = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("layout_1g"),
        bind_group_layouts: &[Some(&bgl0)],
        immediate_size: 0,
    });
    let layout_2g = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("layout_2g"),
        bind_group_layouts: &[Some(&bgl0), Some(&bgl1)],
        immediate_size: 0,
    });

    let wide_attrs = [
        VertexAttribute { format: VertexFormat::Float32x4, offset: 0, shader_location: 0 },
        VertexAttribute { format: VertexFormat::Float32x4, offset: 16, shader_location: 1 },
        VertexAttribute { format: VertexFormat::Float32x4, offset: 112, shader_location: 2 },
    ];
    let compact_attrs = [
        VertexAttribute { format: VertexFormat::Float32x2, offset: 0, shader_location: 0 },
        VertexAttribute { format: VertexFormat::Float32x4, offset: 8, shader_location: 1 },
    ];
    let prim = PrimitiveState {
        topology: PrimitiveTopology::TriangleStrip,
        cull_mode: None,
        ..Default::default()
    };
    let targets = [Some(ColorTargetState {
        format: TextureFormat::Rgba8Unorm,
        blend: None,
        write_mask: ColorWrites::ALL,
    })];
    let make_wide = |label: &str| {
        device.create_render_pipeline(&exports::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(&layout_1g),
            vertex: exports::VertexState {
                module: &wide_vs,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers: &[Some(VertexBufferLayout {
                    array_stride: 128,
                    step_mode: VertexStepMode::Instance,
                    attributes: &wide_attrs,
                })],
            },
            primitive: prim,
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(exports::FragmentState {
                module: &wide_ps,
                entry_point: Some("ps_main"),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    };
    let uber_pso = make_wide("uber_1group");
    let pinned_pso = make_wide("pinned_1group");
    let compact_pso = device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some("compact_2group"),
        layout: Some(&layout_2g),
        vertex: exports::VertexState {
            module: &compact_vs,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[Some(VertexBufferLayout {
                array_stride: 24,
                step_mode: VertexStepMode::Instance,
                attributes: &compact_attrs,
            })],
        },
        primitive: prim,
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &compact_ps,
            entry_point: Some("ps_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &targets,
        }),
        multiview_mask: None,
        cache: None,
    });

    let mut g0_data = [0.0f32; 64];
    g0_data[..4].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let g0_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("g0_buf"),
        contents: bytemuck::cast_slice(&g0_data),
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
    });
    let mut style_data = [0.0f32; 128];
    style_data[..4].copy_from_slice(&[0.0, 0.0, 1.0, 1.0]);
    let style_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("style_buf"),
        contents: bytemuck::cast_slice(&style_data),
        usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
    });
    let mut wide_data = [0.0f32; 64];
    wide_data[0..4].copy_from_slice(&[-1.0, -0.5, 0.0, 0.0]);
    wide_data[4..8].copy_from_slice(&[1.0, 0.0, 0.0, 1.0]);
    wide_data[28..32].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    wide_data[32..36].copy_from_slice(&[0.0, 0.5, 0.0, 0.0]);
    wide_data[36..40].copy_from_slice(&[0.0, 1.0, 0.0, 1.0]);
    wide_data[60..64].copy_from_slice(&[1.0, 1.0, 1.0, 1.0]);
    let wide_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("wide_buf"),
        contents: bytemuck::cast_slice(&wide_data),
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
    });
    let compact_data: [f32; 12] = [
        -0.5, 0.0, 1.0, 0.0, 0.0, 0.0,
        0.5, 1.0, 0.0, 1.0, 0.0, 0.0,
    ];
    let compact_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("compact_buf"),
        contents: bytemuck::cast_slice(&compact_data),
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
    });

    let g0_bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("g0_bg"),
        layout: &bgl0,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: g0_buf.as_entire_binding(),
        }],
    });
    let style_bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("style_bg"),
        layout: &bgl1,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: exports::BindingResource::Buffer(exports::BufferBinding {
                buffer: &style_buf,
                offset: 0,
                size: BufferSize::new(256),
            }),
        }],
    });

    let target = device.create_texture(&exports::TextureDescriptor {
        label: Some("rt_interleaved"),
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
        label: Some("rb_interleaved"),
        size: 64 * 4 * 4,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc
            .begin_render_pass(&exports::RenderPassDescriptor {
                label: Some("interleaved_wide_compact"),
                color_attachments: &[Some(exports::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Clear(Color::TRANSPARENT),
                        store: StoreOp::Store,
                    },
                })],
                ..Default::default()
            })
            .forget_lifetime();
        rp.set_bind_group(0, &g0_bg, &[]);
        rp.set_vertex_buffer(0, wide_buf.slice(..));
        rp.set_pipeline(&uber_pso);
        rp.draw(0..4, 0..1);

        rp.set_pipeline(&compact_pso);
        rp.set_vertex_buffer(0, compact_buf.slice(..));
        rp.set_bind_group(1, &style_bg, &[0]);
        rp.draw(0..4, 0..1);

        rp.set_vertex_buffer(0, wide_buf.slice(..));
        rp.set_pipeline(&pinned_pso);
        rp.draw(0..4, 1..2);

        rp.set_pipeline(&compact_pso);
        rp.set_vertex_buffer(0, compact_buf.slice(..));
        rp.draw(0..4, 1..2);
    }
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "interleaved wide/compact pass must produce zero validation errors"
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
        let px = |x: usize| &bytes[(2 * 64 + x) * 4..(2 * 64 + x + 1) * 4];
        assert_eq!(px(8), &[255, 0, 0, 255], "draw 1 wide instance 0 (red)");
        assert_eq!(px(24), &[255, 0, 255, 255], "draw 2 compact instance 0 (magenta)");
        assert_eq!(px(40), &[0, 255, 0, 255], "draw 3 wide instance 1 (green)");
        assert_eq!(px(56), &[0, 255, 255, 255], "draw 4 compact instance 1 (cyan)");
    }
    readback.unmap();
}
