//! Deterministic state-machine tests and live WARP GPU readback tests for deferred DX12 pass
//! binding, root-signature switching, vertex-buffer stride rebinding, indirect special-constant
//! clearing, layout compatibility, and dynamic CBV validation.

use std::sync::Arc;

use super::pass_state::{
    ComputePassState, DYNAMIC_CBV_ALIGNMENT, Dx12GraphicsPipelineRef, Dx12GroupRef,
    Dx12PipelineRef, GraphicsCommandSink, GraphicsPassState, MAX_VERTEX_BUFFERS, RootCommandSink,
};
use crate::dx12::device::CommandSignatures;
use crate::dx12::pipeline::{BindGroupRootInfo, DynamicBufferEntry, MAX_BIND_GROUPS};

#[derive(Clone, Debug)]
struct MockGroup {
    id: usize,
    layout_tag: u32,
    view_table: Option<u64>,
    dynamic_buffers: Vec<DynamicBufferEntry>,
}

impl Dx12GroupRef for MockGroup {
    fn identity(&self) -> usize { self.id }
    fn view_table_gpu(&self) -> Option<u64> { self.view_table }
    fn dynamic_buffers(&self) -> &[DynamicBufferEntry] { &self.dynamic_buffers }
}

#[derive(Clone, Debug)]
struct MockPipeline {
    sig: usize,
    pso: usize,
    bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
    layout_tags: [Option<u32>; MAX_BIND_GROUPS],
    immediates_root: Option<(u32, u32)>,
    sampler_heap_root: Option<u32>,
    special_constants_root: u32,
    topology: u32,
    vertex_strides: Vec<u32>,
}

impl Dx12PipelineRef for MockPipeline {
    type Group = MockGroup;
    fn signature_ptr(&self) -> usize { self.sig }
    fn pso_ptr(&self) -> usize { self.pso }
    fn bind_group_info(&self, slot: usize) -> Option<BindGroupRootInfo> {
        self.bind_groups.get(slot).copied().flatten()
    }
    fn is_group_compatible(&self, slot: usize, group: &MockGroup) -> bool {
        self.layout_tags.get(slot).copied().flatten() == Some(group.layout_tag)
    }
    fn immediates_root(&self) -> Option<(u32, u32)> { self.immediates_root }
    fn sampler_heap_root(&self) -> Option<u32> { self.sampler_heap_root }
    fn special_constants_root(&self) -> u32 { self.special_constants_root }
    fn same_layout(&self, other: &Self) -> bool { self.sig == other.sig }
}

impl Dx12GraphicsPipelineRef for MockPipeline {
    type Topology = u32;
    fn topology(&self) -> u32 { self.topology }
    fn vertex_strides(&self) -> &[u32] { &self.vertex_strides }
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
    fn take(&mut self) -> Vec<Cmd> { core::mem::take(&mut self.cmds) }
}

impl RootCommandSink<MockPipeline, MockGroup> for RecordingSink {
    fn set_root_signature(&mut self, pipeline: &MockPipeline) { self.cmds.push(Cmd::RootSig(pipeline.sig)); }
    fn set_pipeline_state(&mut self, pipeline: &MockPipeline) { self.cmds.push(Cmd::Pso(pipeline.pso)); }
    fn set_sampler_heap(&mut self, root_index: u32) { self.cmds.push(Cmd::SamplerHeap(root_index)); }
    fn prepare_bind_group(&mut self, group: &MockGroup) -> Result<(), crate::dx12::Dx12Error> {
        self.cmds.push(Cmd::Prepare(group.id));
        Ok(())
    }
    fn flush_barriers(&mut self) { self.cmds.push(Cmd::FlushBarriers); }
    fn set_descriptor_table(&mut self, root_index: u32, gpu_ptr: u64) { self.cmds.push(Cmd::Table(root_index, gpu_ptr)); }
    fn set_root_cbv(&mut self, root_index: u32, gpu_va: u64) { self.cmds.push(Cmd::Cbv(root_index, gpu_va)); }
    fn set_root_constants(&mut self, root_index: u32, dest_offset_dwords: u32, values: &[u32]) {
        self.cmds.push(Cmd::Constants(root_index, dest_offset_dwords, values.to_vec()));
    }
}

impl GraphicsCommandSink<MockPipeline, MockGroup> for RecordingSink {
    fn set_primitive_topology(&mut self, topology: u32) { self.cmds.push(Cmd::Topology(topology)); }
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

fn dyn_ubo(base_va: u64, base_offset: u64, bound_size: u64, buffer_size: u64) -> DynamicBufferEntry {
    DynamicBufferEntry::Uniform { base_va, base_offset, bound_size, buffer_size }
}

fn dyn_storage(base_offset: u64, bound_size: u64, buffer_size: u64) -> DynamicBufferEntry {
    DynamicBufferEntry::Storage { base_offset, bound_size, buffer_size }
}

fn uber_1group(pso: usize) -> MockPipeline {
    MockPipeline {
        sig: 0x1000,
        pso,
        bind_groups: [Some(info_table(0)), None, None, None],
        layout_tags: [Some(1), None, None, None],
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
        layout_tags: [Some(1), Some(2), None, None],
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

    let g0 = MockGroup { id: 10, layout_tag: 1, view_table: Some(0xA000), dynamic_buffers: Vec::new() };
    let style = MockGroup {
        id: 20,
        layout_tag: 2,
        view_table: None,
        dynamic_buffers: vec![dyn_ubo(0xB000, 0, 256, 1024)],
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
    state.flush_before_draw([0, 0, 0], &mut sink).expect("draw 1");
    assert_eq!(
        sink.take(),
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

    // 2. Same-root-signature fast path: uber -> pinned must NOT emit RootSig, SamplerHeap, or g0.
    state.set_pipeline(&pinned);
    state.flush_before_draw([0, 0, 0], &mut sink).expect("draw uber->pinned");
    assert_eq!(sink.take(), vec![Cmd::Pso(2), Cmd::FlushBarriers]);

    // 3. Switch 1-group -> 2-group (compact_2group).
    state.set_pipeline(&compact);
    state.set_vertex_buffer(0, compact_va, 48).expect("set_vertex_buffer(0, compact)");
    state.set_bind_group(1, &style, &[0]).expect("set_bind_group(1, style, &[0])");
    state.flush_before_draw([0, 0, 0], &mut sink).expect("draw 2");
    assert_eq!(
        sink.take(),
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

    // 4. set_vertex_buffer(0, wide) BEFORE set_pipeline(pinned_1group) -> stride must be 128.
    state.set_vertex_buffer(0, wide_va, 256).expect("set_vertex_buffer(0, wide)");
    state.set_pipeline(&pinned);
    state.flush_before_draw([0, 1, 0], &mut sink).expect("draw 3");
    assert_eq!(
        sink.take(),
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

    // 5. pinned_1group -> compact_2group with NO second set_bind_group(0) or set_bind_group(1).
    state.set_pipeline(&compact);
    state.set_vertex_buffer(0, compact_va, 48).expect("set_vertex_buffer(0, compact)");
    state.flush_before_draw([0, 1, 0], &mut sink).expect("draw 4");
    assert_eq!(
        sink.take(),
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
    let g0 = MockGroup { id: 1, layout_tag: 1, view_table: Some(0x10), dynamic_buffers: Vec::new() };
    let style = MockGroup {
        id: 2,
        layout_tag: 2,
        view_table: None,
        dynamic_buffers: vec![dyn_ubo(0x2000, 0, 256, 512)],
    };
    state.set_bind_group(0, &g0, &[]).unwrap();
    state.set_bind_group(1, &style, &[256]).unwrap();
    state.set_vertex_buffer(0, 0x9000, 512).unwrap();

    state.set_pipeline(&uber_1group(1));
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Vbo(0, 0x9000, 512, 128)));

    // Same stride, same buffer -> no redundant IASetVertexBuffers.
    state.set_pipeline(&uber_1group(2));
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(!sink.take().iter().any(|c| matches!(c, Cmd::Vbo(..))));

    // Stride changes 128 -> 24 without calling set_vertex_buffer -> must re-emit with 24.
    state.set_pipeline(&compact_2group());
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    let cmds = sink.take();
    assert!(cmds.contains(&Cmd::Vbo(0, 0x9000, 512, 24)));
    assert!(cmds.contains(&Cmd::Cbv(1, 0x2000 + 256)));
}

#[test]
fn indirect_draw_resets_nonzero_direct_special_constants_and_immediates_restore() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();

    // Draw before pipeline fails cleanly without emitting commands.
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());
    assert!(sink.take().is_empty());

    let mut with_imm = uber_1group(1);
    with_imm.sig = 0x3000;
    with_imm.immediates_root = Some((0, 4));
    with_imm.bind_groups = [None, None, None, None];
    with_imm.layout_tags = [None, None, None, None];
    with_imm.sampler_heap_root = None;
    with_imm.special_constants_root = 1;
    with_imm.vertex_strides.clear();

    let mut no_imm = with_imm.clone();
    no_imm.sig = 0x4000;
    no_imm.pso = 2;
    no_imm.immediates_root = None;
    no_imm.special_constants_root = 0;

    // Direct draw with nonzero first_vertex=7, first_instance=3 + staged immediates.
    state.set_immediates(0, bytemuck::cast_slice(&[11u32, 22u32]));
    state.set_pipeline(&with_imm);
    state.flush_before_draw([7, 3, 0], &mut sink).unwrap();
    let cmds = sink.take();
    assert!(cmds.contains(&Cmd::Constants(0, 0, vec![11, 22])));
    assert!(cmds.contains(&Cmd::Constants(1, 0, vec![7, 3, 0])));

    // Preceding direct draw's [7, 3, 0] MUST be reset to [0, 0, 0] before draw_indirect!
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Constants(1, 0, vec![0, 0, 0])));

    // Second consecutive indirect draw with unchanged root signature skips redundant [0, 0, 0].
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(!sink.take().iter().any(|c| matches!(c, Cmd::Constants(..))));

    // Root-signature round-trip restores staged immediates.
    state.set_pipeline(&no_imm);
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    sink.take();
    state.set_pipeline(&with_imm);
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Constants(0, 0, vec![11, 22])));

    // Out-of-range vertex buffer / bind group slots, non-empty unbind offsets, and poisoned slot.
    assert!(state.set_vertex_buffer(MAX_VERTEX_BUFFERS as u32, 0, 0).is_err());
    assert!(state.clear_bind_group(MAX_BIND_GROUPS as u32, &[]).is_err());
    assert!(state.clear_bind_group(0, &[0]).is_err());
    state.set_pipeline(&uber_1group(9));
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());
    assert!(sink.take().is_empty());
    state.poison_bind_group(0).unwrap();
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());
    assert!(sink.take().is_empty());
}

#[test]
fn incompatible_bind_group_rejected_after_pipeline_switch() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();

    let group_tex = MockGroup { id: 1, layout_tag: 100, view_table: Some(0xA000), dynamic_buffers: Vec::new() };
    let group_ubo = MockGroup { id: 2, layout_tag: 200, view_table: Some(0xB000), dynamic_buffers: Vec::new() };

    let mut pipe_tex = uber_1group(1);
    pipe_tex.sig = 0x6000;
    pipe_tex.layout_tags = [Some(100), None, None, None];
    pipe_tex.vertex_strides.clear();

    // Same root shape (1 static descriptor table, 0 dynamic buffers), DIFFERENT bind-group layout!
    let mut pipe_ubo = uber_1group(2);
    pipe_ubo.sig = 0x7000;
    pipe_ubo.layout_tags = [Some(200), None, None, None];
    pipe_ubo.vertex_strides.clear();

    state.set_bind_group(0, &group_tex, &[]).unwrap();
    state.set_pipeline(&pipe_tex);
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Table(0, 0xA000)));

    // Reusing `group_tex` with `pipe_ubo` must fail cleanly without emitting any commands.
    state.set_pipeline(&pipe_ubo);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());
    assert!(sink.take().is_empty());

    // Binding the compatible group recovers cleanly.
    state.set_bind_group(0, &group_ubo, &[]).unwrap();
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    let cmds = sink.take();
    assert!(cmds.contains(&Cmd::RootSig(0x7000)));
    assert!(cmds.contains(&Cmd::Table(0, 0xB000)));
}

#[test]
fn dynamic_cbv_and_storage_offsets_enforce_alignment_and_buffer_bounds() {
    assert_eq!(DYNAMIC_CBV_ALIGNMENT, 256);
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();

    let g0 = MockGroup { id: 1, layout_tag: 1, view_table: Some(0xA000), dynamic_buffers: Vec::new() };
    // 512-byte buffer, base_offset = 0, bound_size = 256 -> valid offsets are 0 and 256 only.
    let style = MockGroup {
        id: 2,
        layout_tag: 2,
        view_table: None,
        dynamic_buffers: vec![dyn_ubo(0xB000, 0, 256, 512)],
    };
    let mut pipe = compact_2group();
    pipe.vertex_strides.clear();
    state.set_bind_group(0, &g0, &[]).unwrap();
    state.set_pipeline(&pipe);

    // Unaligned dynamic CBV offsets rejected immediately.
    for bad_align in [1u32, 4, 64, 128, 255, 260] {
        assert!(state.set_bind_group(1, &style, &[bad_align]).is_err(), "expected unaligned {bad_align} to fail");
    }
    // Out-of-bounds dynamic CBV offsets rejected immediately.
    assert!(state.set_bind_group(1, &style, &[512]).is_err(), "512 + 256 > 512 must fail");
    assert!(state.set_bind_group(1, &style, &[!255u32]).is_err(), "huge offset must fail");

    // Non-zero base_offset + bound_size exceeding buffer_size rejected.
    let tail_style = MockGroup {
        id: 3,
        layout_tag: 2,
        view_table: None,
        dynamic_buffers: vec![dyn_ubo(0xB100, 256, 64, 512)],
    };
    assert!(state.set_bind_group(1, &tail_style, &[256]).is_err(), "256 + 256 + 64 > 512 must fail");
    assert!(state.set_bind_group(1, &tail_style, &[0]).is_ok(), "256 + 0 + 64 <= 512 succeeds");

    // Valid aligned in-bounds offset (256) binds cleanly.
    state.set_bind_group(1, &style, &[256]).unwrap();
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Cbv(1, 0xB000 + 256)));

    // Dynamic storage alignment (4B) and buffer bounds checks.
    let storage_group = MockGroup {
        id: 4,
        layout_tag: 1,
        view_table: Some(0xC000),
        dynamic_buffers: vec![dyn_storage(0, 64, 128)],
    };
    let mut cstate = ComputePassState::<MockPipeline, MockGroup>::new();
    assert!(cstate.set_bind_group(0, &storage_group, &[2]).is_err(), "unaligned storage offset");
    assert!(cstate.set_bind_group(0, &storage_group, &[68]).is_err(), "68 + 64 > 128 out of bounds");
    assert!(cstate.set_bind_group(0, &storage_group, &[64]).is_ok(), "64 + 64 == 128 in bounds");
}

#[test]
fn compute_pass_state_defers_binds_interleaves_offsets_and_clears_indirect_specials() {
    assert_eq!(CommandSignatures::DISPATCH_STRIDE, 12);
    assert_eq!(size_of::<crate::types::DispatchIndirectArgs>(), 12);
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
        layout_tags: [Some(5), None, None, None],
        immediates_root: None,
        sampler_heap_root: Some(3),
        special_constants_root: 4,
        topology: 0,
        vertex_strides: Vec::new(),
    };
    let group = MockGroup {
        id: 7,
        layout_tag: 5,
        view_table: Some(0xC000),
        dynamic_buffers: vec![dyn_storage(0, 64, 256), dyn_ubo(0xD000, 0, 256, 512)],
    };

    assert!(state.set_bind_group(0, &group, &[64]).is_err());
    state.set_bind_group(0, &group, &[64, 256]).unwrap();
    state.set_pipeline(&cp);
    state.validate_ready().unwrap();
    state.flush_before_dispatch([4, 2, 1], &mut sink).unwrap();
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

    // Indirect dispatch after direct dispatch(4, 2, 1) MUST clear stale specials to [0, 0, 0].
    state.flush_before_dispatch([0, 0, 0], &mut sink).unwrap();
    assert_eq!(sink.take(), vec![Cmd::FlushBarriers, Cmd::Constants(4, 0, vec![0, 0, 0])]);

    // Subsequent direct dispatch(4, 2, 1) re-emits [4, 2, 1].
    state.flush_before_dispatch([4, 2, 1], &mut sink).unwrap();
    assert_eq!(sink.take(), vec![Cmd::FlushBarriers, Cmd::Constants(4, 0, vec![4, 2, 1])]);

    state.reset();
    assert!(state.active_pipeline().is_none());
    assert!(state.validate_ready().is_err());
}

#[test]
fn dx12_warp_indirect_dispatch_12_byte_args_clears_special_constants() {
    use crate::dx12::exports::{self, util::DeviceExt as _};
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
        CommandEncoderDescriptor, DeviceDescriptor, DispatchIndirectArgs, ErrorFilter,
        InstanceDescriptor, MapMode, PipelineCompilationOptions, PollType, RequestAdapterOptions,
        ShaderStages,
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

    let cs_hlsl = "
RWByteAddressBuffer out_buf : register(u0, space0);
cbuffer NagaConstants : register(b0, space0) { uint3 num_workgroups; };
[numthreads(1, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x == 0 && tid.y == 0 && tid.z == 0) {
        out_buf.Store3(0, num_workgroups);
        out_buf.Store(12, 0xCAFEBABEu);
    }
}
";
    let cs = exports::ShaderModule {
        raw: Some(Arc::new(
            device.0.create_shader_hlsl(Some("cs"), cs_hlsl, "cs_main", "cs_5_1").expect("HLSL CS"),
        )),
    };
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("cs_bgl"),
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
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("cs_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pso = device.create_compute_pipeline(&exports::ComputePipelineDescriptor {
        label: Some("cs_pso"),
        layout: Some(&pl),
        module: &cs,
        entry_point: Some("cs_main"),
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });

    let out_buf = device.create_buffer(&BufferDescriptor {
        label: Some("cs_out"),
        size: 16,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let indirect_bytes = bytemuck::cast_slice(&[1u32, 1u32, 1u32]);
    assert_eq!(indirect_bytes.len(), size_of::<DispatchIndirectArgs>());
    let indirect_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("dispatch_indirect_12b"),
        contents: indirect_bytes,
        usage: BufferUsages::INDIRECT | BufferUsages::COPY_DST,
    });
    let readback = device.create_buffer(&BufferDescriptor {
        label: Some("cs_rb"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("cs_bg"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry { binding: 0, resource: out_buf.as_entire_binding() }],
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_bind_group(0, &bg, &[]);
        cp.set_pipeline(&pso);
        cp.dispatch_workgroups(4, 2, 1);
        cp.dispatch_workgroups_indirect(&indirect_buf, 0);
    }
    assert!(
        rune_core::task::block_on(scope.pop()).is_none(),
        "12-byte indirect dispatch must produce zero validation errors"
    );
    enc.copy_buffer_to_buffer(&out_buf, 0, &readback, 0, 16);
    enc.map_buffer_on_submit(&readback, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll submit");
    device.poll(PollType::Poll).expect("poll map");
    {
        let bytes = readback.slice(..).get_mapped_range().expect("mapped cs_out");
        let words: &[u32] = bytemuck::cast_slice(&bytes);
        assert_eq!(words, &[0, 0, 0, 0xCAFE_BABE], "indirect dispatch must clear [4,2,1] to [0,0,0]");
    }
    readback.unmap();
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
    let compile = |label: &str, src: &str, entry: &str, profile: &str| exports::ShaderModule {
        raw: Some(Arc::new(
            device.0.create_shader_hlsl(Some(label), src, entry, profile).expect("compile HLSL"),
        )),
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
    let compact_data: [f32; 12] = [-0.5, 0.0, 1.0, 0.0, 0.0, 0.0, 0.5, 1.0, 0.0, 1.0, 0.0, 0.0];
    let compact_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("compact_buf"),
        contents: bytemuck::cast_slice(&compact_data),
        usage: BufferUsages::VERTEX | BufferUsages::COPY_DST,
    });

    let g0_bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("g0_bg"),
        layout: &bgl0,
        entries: &[exports::BindGroupEntry { binding: 0, resource: g0_buf.as_entire_binding() }],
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
                    ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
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
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) },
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

#[test]
fn reset_clears_index_buffer_and_zeroes_stale_immediates() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();
    assert!(state.validate_index_buffer().is_err());
    state.set_index_buffer();
    assert!(state.validate_index_buffer().is_ok());
    state.clear_index_buffer();
    assert!(state.validate_index_buffer().is_err());
    state.set_index_buffer();

    let mut with_imm = uber_1group(1);
    with_imm.sig = 0x5000;
    with_imm.immediates_root = Some((0, 4));
    with_imm.bind_groups = [None; MAX_BIND_GROUPS];
    with_imm.layout_tags = [None; MAX_BIND_GROUPS];
    with_imm.sampler_heap_root = None;
    with_imm.special_constants_root = 1;
    with_imm.vertex_strides.clear();

    state.set_pipeline(&with_imm);
    state.set_immediates(0, bytemuck::cast_slice(&[7u32, 8u32]));
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    sink.take();

    state.reset();
    assert!(state.validate_index_buffer().is_err());
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());

    state.set_pipeline(&with_imm);
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Constants(0, 0, vec![0, 0, 0, 0])));
}

#[test]
fn reset_rejects_unrebound_required_vertex_slot() {
    let mut state = GraphicsPassState::new();
    let mut sink = RecordingSink::default();
    let mut pipe = uber_1group(1);
    pipe.bind_groups = [None; MAX_BIND_GROUPS];
    pipe.layout_tags = [None; MAX_BIND_GROUPS];
    pipe.vertex_strides = vec![24];

    state.set_pipeline(&pipe);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && sink.take().is_empty());
    state.set_vertex_buffer(0, 0x3000, 96).unwrap();
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Vbo(0, 0x3000, 96, 24)));
    state.reset();
    state.set_pipeline(&pipe);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && sink.take().is_empty());
    state.set_vertex_buffer(0, 0x3000, 96).unwrap();
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert!(sink.take().contains(&Cmd::Vbo(0, 0x3000, 96, 24)));
    state.clear_pipeline();
    state.set_pipeline(&pipe);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && sink.take().is_empty());
    state.set_vertex_buffer(0, 0x3000, 96).unwrap();
    state.clear_vertex_buffer(0);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && sink.take().is_empty());
}

#[test]
fn validated_groups_cache_skips_steady_draws_and_invalidates_cleanly() {
    use std::cell::Cell;
    use std::rc::Rc;

    const FULL: u32 = (1u32 << MAX_BIND_GROUPS) - 1;
    struct TrackedLayout {
        sig: usize,
        bind_groups: [Option<BindGroupRootInfo>; MAX_BIND_GROUPS],
        layout_tags: [Option<u32>; MAX_BIND_GROUPS],
    }
    #[derive(Clone)]
    struct TrackedPipeline {
        layout: Arc<TrackedLayout>,
        pso: usize,
        strides: Vec<u32>,
        compat_checks: Rc<Cell<usize>>,
        info_checks: Rc<Cell<usize>>,
    }
    impl Dx12PipelineRef for TrackedPipeline {
        type Group = MockGroup;
        fn signature_ptr(&self) -> usize { self.layout.sig }
        fn pso_ptr(&self) -> usize { self.pso }
        fn bind_group_info(&self, slot: usize) -> Option<BindGroupRootInfo> {
            self.info_checks.set(self.info_checks.get() + 1);
            self.layout.bind_groups.get(slot).copied().flatten()
        }
        fn is_group_compatible(&self, slot: usize, group: &MockGroup) -> bool {
            self.compat_checks.set(self.compat_checks.get() + 1);
            self.layout.layout_tags.get(slot).copied().flatten() == Some(group.layout_tag)
        }
        fn immediates_root(&self) -> Option<(u32, u32)> { None }
        fn sampler_heap_root(&self) -> Option<u32> { Some(2) }
        fn special_constants_root(&self) -> u32 { 3 }
        fn same_layout(&self, other: &Self) -> bool { Arc::ptr_eq(&self.layout, &other.layout) }
    }
    impl Dx12GraphicsPipelineRef for TrackedPipeline {
        type Topology = u32;
        fn topology(&self) -> u32 { 5 }
        fn vertex_strides(&self) -> &[u32] { &self.strides }
    }
    struct NullSink;
    impl RootCommandSink<TrackedPipeline, MockGroup> for NullSink {
        fn set_root_signature(&mut self, _: &TrackedPipeline) {}
        fn set_pipeline_state(&mut self, _: &TrackedPipeline) {}
        fn set_sampler_heap(&mut self, _: u32) {}
        fn prepare_bind_group(&mut self, _: &MockGroup) -> Result<(), crate::dx12::Dx12Error> { Ok(()) }
        fn flush_barriers(&mut self) {}
        fn set_descriptor_table(&mut self, _: u32, _: u64) {}
        fn set_root_cbv(&mut self, _: u32, _: u64) {}
        fn set_root_constants(&mut self, _: u32, _: u32, _: &[u32]) {}
    }
    impl GraphicsCommandSink<TrackedPipeline, MockGroup> for NullSink {
        fn set_primitive_topology(&mut self, _: u32) {}
        fn set_vertex_buffer(&mut self, _: u32, _: u64, _: u32, _: u32) {}
    }

    let (compat, info) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let make_layout = |sig, t1| Arc::new(TrackedLayout {
        sig,
        bind_groups: [Some(info_table(0)), Some(info_dyn_ubo(1)), None, None],
        layout_tags: [Some(1), Some(t1), None, None],
    });
    let la = make_layout(0x1000, 2);
    let lb_same_sig = make_layout(0x1000, 2);
    let lc = make_layout(0x2000, 9);
    let mk_pipe = |layout, pso| TrackedPipeline {
        layout, pso, strides: vec![24], compat_checks: Rc::clone(&compat), info_checks: Rc::clone(&info),
    };
    let (p1, p2) = (mk_pipe(Arc::clone(&la), 1), mk_pipe(Arc::clone(&la), 2));
    let p_dup_sig = mk_pipe(lb_same_sig, 3);
    let p_other = mk_pipe(lc, 4);
    let g0 = MockGroup { id: 1, layout_tag: 1, view_table: Some(0xA000), dynamic_buffers: Vec::new() };
    let g1 = MockGroup { id: 2, layout_tag: 2, view_table: None, dynamic_buffers: vec![dyn_ubo(0xB000, 0, 256, 1024)] };
    let g_bad = MockGroup { id: 3, layout_tag: 99, view_table: None, dynamic_buffers: Vec::new() };

    let mut state = GraphicsPassState::new();
    let mut sink = NullSink;
    assert_eq!(state.validated_groups(), 0);
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err());
    state.set_pipeline(&p1);
    state.set_bind_group(0, &g0, &[]).unwrap();
    state.set_vertex_buffer(0, 0x1000, 96).unwrap();

    // Missing / incompatible / poisoned slot 1 must never set any validated bit on failure.
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && state.validated_groups() == 0);
    state.set_bind_group(1, &g_bad, &[]).unwrap();
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && state.validated_groups() == 0);
    state.poison_bind_group(1).unwrap();
    assert!(state.flush_before_draw([0, 0, 0], &mut sink).is_err() && state.validated_groups() == 0);

    // First valid draw validates each active slot once (no double validation across draw + dispatch).
    compat.set(0);
    state.set_bind_group(1, &g1, &[0]).unwrap();
    state.flush_before_draw([0, 0, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get()), (FULL, 2));

    // Steady draw and identical re-bind skip `validate_state` and `bind_group_info` completely.
    compat.set(0);
    info.set(0);
    state.flush_before_draw([0, 1, 0], &mut sink).unwrap();
    state.set_bind_group(0, &g0, &[]).unwrap();
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get(), info.get()), (FULL, 0, 0));

    // Same `Arc` layout with a new PSO keeps all validated bits; cleared VBO still fails without re-validating groups.
    state.set_pipeline(&p2);
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    state.clear_vertex_buffer(0);
    assert!(state.flush_before_draw([0, 2, 0], &mut sink).is_err());
    state.set_vertex_buffer(0, 0x1000, 96).unwrap();
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get(), info.get()), (FULL, 0, 0));

    // Changing only slot 1's dynamic offset clears only bit 1 and re-validates only slot 1.
    state.set_bind_group(1, &g1, &[256]).unwrap();
    assert_eq!(state.validated_groups(), FULL & !(1u32 << 1));
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get()), (FULL, 1));

    // Clear and poison invalidate only the targeted slot and stay clear across failed draws.
    compat.set(0);
    state.clear_bind_group(1, &[]).unwrap();
    assert_eq!(state.validated_groups(), FULL & !(1u32 << 1));
    assert!(state.flush_before_draw([0, 2, 0], &mut sink).is_err());
    assert_eq!(state.validated_groups(), FULL & !(1u32 << 1));
    state.poison_bind_group(1).unwrap();
    assert!(state.flush_before_draw([0, 2, 0], &mut sink).is_err());
    assert_eq!(state.validated_groups(), FULL & !(1u32 << 1));
    state.set_bind_group(1, &g1, &[256]).unwrap();
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get()), (FULL, 1));

    // Distinct `Arc` layout with identical `signature_ptr` clears all bits (zero ABA), and different layout rejects.
    compat.set(0);
    state.set_pipeline(&p_dup_sig);
    assert_eq!(state.validated_groups(), 0);
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    assert_eq!((state.validated_groups(), compat.get()), (FULL, 2));
    state.set_pipeline(&p_other);
    assert_eq!(state.validated_groups(), 0);
    assert!(state.flush_before_draw([0, 2, 0], &mut sink).is_err() && state.validated_groups() == 0);

    // `clear_pipeline` and `reset` clear all validated bits.
    state.set_pipeline(&p1);
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    state.clear_pipeline();
    assert_eq!(state.validated_groups(), 0);
    state.set_pipeline(&p1);
    state.set_vertex_buffer(0, 0x1000, 96).unwrap();
    state.flush_before_draw([0, 2, 0], &mut sink).unwrap();
    state.reset();
    assert_eq!(state.validated_groups(), 0);

    // Steady compute dispatch skips both `validate_ready` and `flush_before_dispatch` slot checks.
    let mut cs = ComputePassState::new();
    cs.set_pipeline(&p1);
    cs.set_bind_group(0, &g0, &[]).unwrap();
    cs.set_bind_group(1, &g1, &[0]).unwrap();
    cs.flush_before_dispatch([1, 1, 1], &mut sink).unwrap();
    compat.set(0);
    info.set(0);
    cs.validate_ready().unwrap();
    cs.flush_before_dispatch([2, 1, 1], &mut sink).unwrap();
    assert_eq!((cs.validated_groups(), compat.get(), info.get()), (FULL, 0, 0));
}
