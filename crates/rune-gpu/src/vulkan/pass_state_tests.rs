#[cfg(feature = "wgsl-compiler")]
use std::borrow::Cow;

#[cfg_attr(not(feature = "wgsl-compiler"), allow(unused_imports))]
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferSize,
    BufferUsages, Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor, DeviceDescriptor,
    ErrorFilter, Extent3d, Face, FrontFace, InstanceDescriptor, LoadOp, MapMode, MultisampleState,
    Operations, PipelineCompilationOptions, PollType, PrimitiveState, RequestAdapterOptions,
    SamplerBindingType, SamplerDescriptor, ShaderModuleDescriptor, ShaderSource, ShaderStages,
    StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout, TextureDimension, TextureFormat,
    TextureSampleType, TextureUsages, TextureViewDescriptor, TextureViewDimension,
};

#[cfg(feature = "wgsl-compiler")]
use super::exports::{self, util::DeviceExt as _};
use super::pass_state::{
    BindGroupRef, DynamicBufferBinding, PassBindState, PipelineLayoutRef, flipped_viewport,
    validate_dynamic_buffer_offsets,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct MockLayout {
    sets: Vec<u32>,
    push_tag: u32,
}

#[derive(Clone, Debug)]
struct MockGroup {
    id: u64,
    layout_tag: u32,
    dyn_bindings: Vec<DynamicBufferBinding>,
}

impl MockGroup {
    fn static_only(id: u64, layout_tag: u32) -> Self {
        Self { id, layout_tag, dyn_bindings: Vec::new() }
    }

    fn with_dynamic_uniform(id: u64, layout_tag: u32, base_offset: u64, bound_size: u64, buffer_size: u64) -> Self {
        Self {
            id,
            layout_tag,
            dyn_bindings: vec![DynamicBufferBinding {
                binding: 0,
                is_storage: false,
                base_offset,
                bound_size,
                buffer_size,
            }],
        }
    }
}

impl BindGroupRef for MockGroup {
    type SetId = u64;
    type Layout = MockLayout;

    fn set_id(&self) -> u64 {
        self.id
    }

    fn validate_dynamic_offsets(&self, dynamic_offsets: &[u32]) -> Result<(), super::VulkanError> {
        validate_dynamic_buffer_offsets(&self.dyn_bindings, dynamic_offsets, 256, 32)
    }

    fn is_compatible_with_slot(&self, layout: &MockLayout, slot: usize) -> bool {
        layout.sets.get(slot).is_some_and(|&tag| tag == self.layout_tag)
    }
}

impl PipelineLayoutRef for MockLayout {
    type Group = MockGroup;

    fn set_count(&self) -> usize {
        self.sets.len()
    }

    fn compatible_through(&self, other: &Self, set_index: usize) -> bool {
        self.push_tag == other.push_tag
            && set_index < self.sets.len()
            && set_index < other.sets.len()
            && self.sets[..=set_index] == other.sets[..=set_index]
    }

    fn compatible_for_push_constants(&self, other: &Self) -> bool {
        self.push_tag == other.push_tag
    }
}

#[test]
fn pass_bind_state_pre_pipeline_overwrite_unbind_and_offset_validation() {
    let mut state = PassBindState::<MockLayout, MockGroup>::new();
    let g_a = MockGroup::with_dynamic_uniform(10, 1, 0, 64, 1024);
    let g_b = MockGroup::with_dynamic_uniform(20, 1, 0, 64, 1024);
    let g_wrong = MockGroup::static_only(30, 99);
    let layout = MockLayout { sets: vec![1], push_tag: 0 };

    // Stage and overwrite slot 0 BEFORE any pipeline is bound.
    state.set_bind_group(0, Some(&g_a), &[0]).expect("stage g_a before pipeline");
    state.set_bind_group(0, Some(&g_b), &[256]).expect("overwrite with g_b before pipeline");

    // Flushing without a bound pipeline fails.
    assert!(state.flush_with(|_, _, _, _| {}).is_err());

    // Index bounds, dynamic offset count, alignment, and range bounds validation.
    assert!(state.set_bind_group(8, Some(&g_b), &[256]).is_err());
    assert!(state.set_bind_group(0, Some(&g_b), &[]).is_err());
    assert!(state.set_bind_group(0, Some(&g_b), &[0, 256]).is_err());
    assert!(state.set_bind_group(0, Some(&g_b), &[128]).is_err(), "misaligned uniform offset");
    assert!(state.set_bind_group(0, Some(&g_b), &[1024]).is_err(), "out-of-bounds uniform offset");
    assert!(state.set_bind_group(0, None, &[0]).is_err());

    // Bind pipeline and flush: only the overwritten g_b (not g_a) is bound.
    state.set_pipeline_layout(layout.clone());
    let mut calls: Vec<(u32, u64, Vec<u32>)> = Vec::new();
    state
        .flush_with(|_, slot, g, offs| calls.push((slot, g.id, offs.to_vec())))
        .expect("flush g_b");
    assert_eq!(calls, vec![(0, 20, vec![256])]);

    // Redundant flush skips vkCmdBindDescriptorSets.
    calls.clear();
    state
        .flush_with(|_, slot, g, offs| calls.push((slot, g.id, offs.to_vec())))
        .expect("skip redundant bind");
    assert!(calls.is_empty());

    // Explicit None unbind clears slot so flush rejects missing set.
    state.set_bind_group(0, None, &[]).expect("unbind slot 0");
    assert!(state.flush_with(|_, _, _, _| {}).is_err());

    // Incompatible bind group layout is rejected.
    state.set_bind_group(0, Some(&g_wrong), &[]).expect("stage incompatible group");
    assert!(state.flush_with(|_, _, _, _| {}).is_err());

    // Poisoned invalid handle blocks flush until overwritten with a valid group.
    state.poison_bind_group(0).expect("poison slot 0");
    assert!(state.flush_with(|_, _, _, _| {}).is_err());
    state.set_bind_group(0, Some(&g_b), &[512]).expect("recover slot 0");
    state
        .flush_with(|_, slot, g, offs| calls.push((slot, g.id, offs.to_vec())))
        .expect("flush after recovery");
    assert_eq!(calls, vec![(0, 20, vec![512])]);

    // Reset clears active pipeline and all staged/hardware slots.
    state.reset();
    assert!(state.active_layout().is_none());
    assert!(state.flush_with(|_, _, _, _| {}).is_err());
}

#[test]
fn pass_bind_state_disturbance_1set_2set_and_push_constants() {
    let mut state = PassBindState::<MockLayout, MockGroup>::new();
    let l_2set = MockLayout { sets: vec![1, 2], push_tag: 10 };
    let l_1set = MockLayout { sets: vec![1], push_tag: 10 };
    let l_2set_alt0 = MockLayout { sets: vec![9, 2], push_tag: 10 };
    let l_diff_push = MockLayout { sets: vec![1, 2], push_tag: 20 };

    let g0 = MockGroup::with_dynamic_uniform(100, 1, 0, 64, 1024);
    let g0_alt = MockGroup::static_only(101, 9);
    let g1 = MockGroup::static_only(200, 2);

    // Draw 1: 2-set pipeline binds set 0 + set 1.
    state.set_bind_group(0, Some(&g0), &[0]).unwrap();
    state.set_bind_group(1, Some(&g1), &[]).unwrap();
    state.set_pipeline_layout(l_2set.clone());
    let mut calls = Vec::new();
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(0, 100, vec![0]), (1, 200, vec![])]);

    // Draw 2: same 2-set layout updating set 0 offset preserves compatible set 1.
    calls.clear();
    state.set_bind_group(0, Some(&g0), &[256]).unwrap();
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(0, 100, vec![256])]);

    // Draw 3: 1-set layout updating set 0 offset invalidates stale set 1 (`k >= set_count`).
    calls.clear();
    state.set_pipeline_layout(l_1set);
    state.set_bind_group(0, Some(&g0), &[512]).unwrap();
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(0, 100, vec![512])]);

    // Draw 4: switching back to 2-set without re-calling set_bind_group(1) skips set 0 and rebinds set 1!
    calls.clear();
    state.set_pipeline_layout(l_2set.clone());
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(1, 200, vec![])]);

    // Draw 5: incompatible set 0 disturbs set 1 per Vulkan 1.3 §14.2.2, forcing both sets to rebind.
    calls.clear();
    state.set_pipeline_layout(l_2set_alt0);
    state.set_bind_group(0, Some(&g0_alt), &[]).unwrap();
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(0, 101, vec![]), (1, 200, vec![])]);

    // Draw 6: incompatible push constants disturb all bound sets.
    calls.clear();
    state.set_pipeline_layout(l_2set.clone());
    state.set_bind_group(0, Some(&g0), &[0]).unwrap();
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    calls.clear();
    state.note_push_constants(&l_diff_push);
    state.flush_with(|_, s, g, o| calls.push((s, g.id, o.to_vec()))).unwrap();
    assert_eq!(calls, vec![(0, 100, vec![0]), (1, 200, vec![])]);
}

#[test]
fn flipped_viewport_valid_negative_origin_and_rejections() {
    let full = flipped_viewport(0.0, 0.0, 128.0, 64.0, 0.0, 1.0).expect("full viewport");
    assert_eq!(
        (full.x, full.y, full.width, full.height, full.min_depth, full.max_depth),
        (0.0, 64.0, 128.0, -64.0, 0.0, 1.0),
    );

    let sub = flipped_viewport(8.0, 14.0, 24.0, 16.0, 0.25, 0.75).expect("sub viewport");
    assert_eq!(
        (sub.x, sub.y, sub.width, sub.height, sub.min_depth, sub.max_depth),
        (8.0, 30.0, 24.0, -16.0, 0.25, 0.75),
    );

    // Negative x/y origins are used by offscreen damage/effect sub-passes and must be preserved.
    let neg = flipped_viewport(-12.0, -20.0, 48.0, 32.0, 0.0, 1.0).expect("negative origin");
    assert_eq!(
        (neg.x, neg.y, neg.width, neg.height, neg.min_depth, neg.max_depth),
        (-12.0, 12.0, 48.0, -32.0, 0.0, 1.0),
    );

    assert!(flipped_viewport(0.0, 0.0, 0.0, 16.0, 0.0, 1.0).is_err());
    assert!(flipped_viewport(0.0, 0.0, 16.0, -4.0, 0.0, 1.0).is_err());
    assert!(flipped_viewport(f32::NAN, 0.0, 16.0, 16.0, 0.0, 1.0).is_err());
    assert!(flipped_viewport(0.0, f32::INFINITY, 16.0, 16.0, 0.0, 1.0).is_err());
    assert!(flipped_viewport(0.0, 0.0, 16.0, 16.0, -0.1, 1.0).is_err());
    assert!(flipped_viewport(0.0, 0.0, 16.0, 16.0, 0.0, 1.1).is_err());
    assert!(flipped_viewport(0.0, 0.0, 16.0, 16.0, 0.8, 0.2).is_err());
}

#[test]
fn dynamic_buffer_offset_alignment_and_bounds_validation() {
    let bindings = [
        DynamicBufferBinding { binding: 0, is_storage: false, base_offset: 256, bound_size: 64, buffer_size: 832 },
        DynamicBufferBinding { binding: 1, is_storage: true, base_offset: 32, bound_size: 32, buffer_size: 128 },
    ];
    // Exact fit: uniform 256 + 512 + 64 == 832, storage 32 + 64 + 32 == 128.
    assert!(validate_dynamic_buffer_offsets(&bindings, &[512, 64], 256, 32).is_ok());
    // Misaligned uniform offset (128 not multiple of 256) and misaligned storage offset (16 not multiple of 32).
    assert!(validate_dynamic_buffer_offsets(&bindings, &[128, 64], 256, 32).is_err());
    assert!(validate_dynamic_buffer_offsets(&bindings, &[256, 16], 256, 32).is_err());
    // Misaligned base offset (64 with 256-byte uniform alignment) fails combined alignment check.
    let misaligned_base = [DynamicBufferBinding {
        binding: 0, is_storage: false, base_offset: 64, bound_size: 64, buffer_size: 640,
    }];
    assert!(validate_dynamic_buffer_offsets(&misaligned_base, &[0], 256, 32).is_err());
    assert!(validate_dynamic_buffer_offsets(&misaligned_base, &[256], 256, 32).is_err());
    // Out-of-bounds uniform (256 + 768 + 64 > 832) and out-of-bounds storage (32 + 96 + 32 > 128).
    assert!(validate_dynamic_buffer_offsets(&bindings, &[768, 64], 256, 32).is_err());
    assert!(validate_dynamic_buffer_offsets(&bindings, &[256, 96], 256, 32).is_err());
    // Overflowing base_offset + dyn_off + bound_size is rejected cleanly.
    let overflow_b = [DynamicBufferBinding {
        binding: 0, is_storage: false, base_offset: u64::MAX - 255, bound_size: 32, buffer_size: u64::MAX,
    }];
    assert!(validate_dynamic_buffer_offsets(&overflow_b, &[256], 256, 32).is_err());
}

#[cfg(feature = "wgsl-compiler")]
fn open_test_vulkan_device() -> Option<(exports::Device, exports::Queue)> {
    crate::register_wgsl_compiler();
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .ok()?;
    let (device, queue) =
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
            .expect("open vulkan device");
    Some((device, queue))
}

#[cfg(feature = "wgsl-compiler")]
fn make_rt(device: &exports::Device, label: &str, width: u32, height: u32) -> exports::Texture {
    device.create_texture(&exports::TextureDescriptor {
        label: Some(label),
        size: Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

#[cfg(feature = "wgsl-compiler")]
fn make_render_pipe(
    device: &exports::Device,
    label: &str,
    layout: &exports::PipelineLayout,
    wgsl: &str,
    primitive: PrimitiveState,
) -> exports::RenderPipeline {
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some(label),
        source: ShaderSource::Wgsl(Cow::Borrowed(wgsl)),
    });
    device.create_render_pipeline(&exports::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: exports::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive,
        depth_stencil: None,
        multisample: MultisampleState::default(),
        fragment: Some(exports::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            targets: &[Some(ColorTargetState {
                format: TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(feature = "wgsl-compiler")]
fn readback_texture(
    device: &exports::Device,
    queue: &exports::Queue,
    mut enc: exports::CommandEncoder,
    tex: &exports::Texture,
    width: u32,
    height: u32,
) -> Vec<u8> {
    let bpr = width * 4;
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("pass_state_rb"),
        size: u64::from(bpr * height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(bpr),
                rows_per_image: Some(height),
            },
        },
        Extent3d { width, height, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll wait");
    device.poll(PollType::Poll).expect("poll map");
    let out = rb.slice(..).get_mapped_range().expect("mapped bytes").to_vec();
    rb.unmap();
    out
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_pre_pipeline_bind_and_multipass_readback() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    let wgsl = r#"
struct ColorUniform { color: vec4<f32> };
@group(0) @binding(0) var<uniform> u: ColorUniform;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    return vec4<f32>(pos[vid], 0.0, 1.0);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    return u.color;
}
"#;
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("pre_pipe_bgl"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }],
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("pre_pipe_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipe = make_render_pipe(&device, "pre_pipe", &pl, wgsl, PrimitiveState::default());

    let red_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("red_u"),
        contents: bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 1.0]),
        usage: BufferUsages::UNIFORM,
    });
    let blue_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("blue_u"),
        contents: bytemuck::cast_slice(&[0.0f32, 0.0, 1.0, 1.0]),
        usage: BufferUsages::UNIFORM,
    });
    let bg_red = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg_red"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry { binding: 0, resource: red_buf.as_entire_binding() }],
    });
    let bg_blue = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg_blue"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry { binding: 0, resource: blue_buf.as_entire_binding() }],
    });

    let rt1 = make_rt(&device, "rt1", 4, 4);
    let rt2 = make_rt(&device, "rt2", 4, 4);
    let view1 = rt1.create_view(&TextureViewDescriptor::default());
    let view2 = rt2.create_view(&TextureViewDescriptor::default());

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    for (view, bg) in [(&view1, &bg_red), (&view2, &bg_blue)] {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("pre_bind_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        // Bind descriptor set BEFORE binding pipeline (exact Rune uber-pass ordering).
        rp.set_bind_group(0, bg, &[]);
        rp.set_pipeline(&pipe);
        rp.draw(0..3, 0..1);
    }
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "pre-pipeline bind must not emit validation error");

    let rb1 = device.create_buffer(&BufferDescriptor {
        label: Some("rb1"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        rt1.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb1,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&rb1, MapMode::Read, .., |r| assert!(r.is_ok()));
    let px2 = readback_texture(&device, &queue, enc, &rt2, 4, 4);
    let px1 = rb1.slice(..).get_mapped_range().expect("rb1 mapped").to_vec();
    rb1.unmap();
    for px in px1.chunks_exact(4) {
        assert_eq!(px, &[255, 0, 0, 255], "pass 1 pre-pipeline bind must draw red");
    }
    for px in px2.chunks_exact(4) {
        assert_eq!(px, &[0, 0, 255, 255], "pass 2 pre-pipeline bind must draw blue");
    }
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_1set_2set_dynamic_offset_alternation_readback() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    let wgsl_1set = r#"
struct BaseUniform { color: vec4<f32> };
@group(0) @binding(0) var<uniform> base: BaseUniform;
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return base.color; }
"#;
    let wgsl_2set = r#"
struct BaseUniform { color: vec4<f32> };
struct TintUniform { color: vec4<f32> };
@group(0) @binding(0) var<uniform> base: BaseUniform;
@group(1) @binding(0) var<uniform> tint: TintUniform;
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(base.color.rgb + tint.color.rgb, 1.0); }
"#;
    let bgl0 = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("dyn_bgl0"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: BufferSize::new(16),
            },
            count: None,
        }],
    });
    let bgl1 = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("tint_bgl1"),
        entries: &[BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Buffer {
                ty: BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: BufferSize::new(16),
            },
            count: None,
        }],
    });
    let pl_1set = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("pl_1set"),
        bind_group_layouts: &[Some(&bgl0)],
        immediate_size: 0,
    });
    let pl_2set = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("pl_2set"),
        bind_group_layouts: &[Some(&bgl0), Some(&bgl1)],
        immediate_size: 0,
    });
    let pipe_1set = make_render_pipe(&device, "p1", &pl_1set, wgsl_1set, PrimitiveState::default());
    let pipe_2set = make_render_pipe(&device, "p2", &pl_2set, wgsl_2set, PrimitiveState::default());

    let stride = device.limits().min_uniform_buffer_offset_alignment.max(256) as usize;
    let mut dyn_bytes = vec![0u8; stride * 2];
    dyn_bytes[0..16].copy_from_slice(bytemuck::cast_slice(&[1.0f32, 0.0, 0.0, 1.0]));
    dyn_bytes[stride..stride + 16].copy_from_slice(bytemuck::cast_slice(&[0.0f32, 1.0, 0.0, 1.0]));
    let dyn_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("dyn_buf"),
        contents: &dyn_bytes,
        usage: BufferUsages::UNIFORM,
    });
    let tint_buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
        label: Some("tint_buf"),
        contents: bytemuck::cast_slice(&[0.0f32, 0.0, 1.0, 1.0]),
        usage: BufferUsages::UNIFORM,
    });
    let bg0 = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg0"),
        layout: &bgl0,
        entries: &[exports::BindGroupEntry {
            binding: 0,
            resource: exports::BindingResource::Buffer(exports::BufferBinding {
                buffer: &dyn_buf,
                offset: 0,
                size: BufferSize::new(16),
            }),
        }],
    });
    let bg1 = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("bg1"),
        layout: &bgl1,
        entries: &[exports::BindGroupEntry { binding: 0, resource: tint_buf.as_entire_binding() }],
    });

    let rt = make_rt(&device, "alt_rt", 16, 4);
    let view = rt.create_view(&TextureViewDescriptor::default());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("alt_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_scissor_rect(0, 0, 4, 4);
        rp.set_bind_group(0, &bg0, &[0]);
        rp.set_bind_group(1, &bg1, &[]);
        rp.set_pipeline(&pipe_2set);
        rp.draw(0..3, 0..1);

        rp.set_scissor_rect(4, 0, 4, 4);
        rp.set_pipeline(&pipe_1set);
        rp.set_bind_group(0, &bg0, &[stride as u32]);
        rp.draw(0..3, 0..1);

        // Return to 2-set pipeline WITHOUT re-calling set_bind_group(1): set 1 must be restored!
        rp.set_scissor_rect(8, 0, 4, 4);
        rp.set_pipeline(&pipe_2set);
        rp.set_bind_group(0, &bg0, &[stride as u32]);
        rp.draw(0..3, 0..1);
    }
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "1-set/2-set alternation must be valid");
    let px = readback_texture(&device, &queue, enc, &rt, 16, 4);
    let pixel_at = |x: usize, y: usize| -> &[u8] {
        let off = (y * 16 + x) * 4;
        &px[off..off + 4]
    };
    assert_eq!(pixel_at(2, 2), &[255, 0, 255, 255], "tile 0: 2-set red+blue");
    assert_eq!(pixel_at(6, 2), &[0, 255, 0, 255], "tile 1: 1-set green");
    assert_eq!(pixel_at(10, 2), &[0, 255, 255, 255], "tile 2: restored 2-set green+blue");
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_compute_pre_pipeline_bind_readback() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    let wgsl = r#"
@group(0) @binding(0) var<storage, read_write> out_data: array<u32>;

@compute @workgroup_size(1)
fn main() {
    out_data[0] = 0x12345678u;
    out_data[1] = 0x9ABCDEF0u;
}
"#;
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("compute_pre_bind"),
        source: ShaderSource::Wgsl(Cow::Borrowed(wgsl)),
    });
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("compute_bgl"),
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
        label: Some("compute_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipe = device.create_compute_pipeline(&exports::ComputePipelineDescriptor {
        label: Some("compute_pipe"),
        layout: Some(&pl),
        module: &shader,
        entry_point: Some("main"),
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    let storage = device.create_buffer(&BufferDescriptor {
        label: Some("compute_out"),
        size: 16,
        usage: BufferUsages::STORAGE | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("compute_rb"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("compute_bg"),
        layout: &bgl,
        entries: &[exports::BindGroupEntry { binding: 0, resource: storage.as_entire_binding() }],
    });

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut cp = enc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        cp.set_bind_group(0, &bg, &[]);
        cp.set_pipeline(&pipe);
        cp.dispatch_workgroups(1, 1, 1);
    }
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "compute pre-pipeline bind must be valid");

    enc.copy_buffer_to_buffer(&storage, 0, &rb, 0, 16);
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll compute");
    device.poll(PollType::Poll).expect("poll compute map");
    {
        let bytes = rb.slice(..).get_mapped_range().expect("mapped compute bytes");
        assert_eq!(&bytes[0..8], bytemuck::cast_slice::<u32, u8>(&[0x1234_5678u32, 0x9ABC_DEF0u32]));
    }
    rb.unmap();
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_sub_viewport_scissor_and_ccw_back_culling_readback() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    let wgsl_ccw_green = r#"
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(-1.0, 1.0),
    );
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(0.0, 1.0, 0.0, 1.0); }
"#;
    let wgsl_cw_red = r#"
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 0.0, 0.0, 1.0); }
"#;
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("vp_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let prim = PrimitiveState {
        front_face: FrontFace::Ccw,
        cull_mode: Some(Face::Back),
        ..PrimitiveState::default()
    };
    let pipe_ccw = make_render_pipe(&device, "ccw_green", &pl, wgsl_ccw_green, prim);
    let pipe_cw = make_render_pipe(&device, "cw_red", &pl, wgsl_cw_red, prim);

    let rt = make_rt(&device, "vp_rt", 64, 64);
    let view = rt.create_view(&TextureViewDescriptor::default());
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("vp_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        // Sub-viewport x=[8..32), y=[14..30); upper NDC y=[0..1] maps to rows [14..22).
        // Scissor x=[10..22), y=[12..32) intersects to exact rows 14..22, cols 10..22 (96 px).
        rp.set_viewport(8.0, 14.0, 24.0, 16.0, 0.0, 1.0);
        rp.set_scissor_rect(10, 12, 12, 20);
        rp.set_pipeline(&pipe_ccw);
        rp.draw(0..6, 0..1);
        rp.set_pipeline(&pipe_cw);
        rp.draw(0..6, 0..1);

        let invalid_scope = device.push_error_scope(ErrorFilter::Validation);
        rp.set_viewport(0.0, 0.0, 0.0, 16.0, 0.0, 1.0);
        assert!(
            rune_core::task::block_on(invalid_scope.pop()).is_some(),
            "zero-width viewport must report validation error",
        );
    }

    let pixels = readback_texture(&device, &queue, enc, &rt, 64, 64);
    let mut green_count = 0usize;
    for y in 0..64usize {
        for x in 0..64usize {
            let off = (y * 64 + x) * 4;
            let px = &pixels[off..off + 4];
            if (14..22).contains(&y) && (10..22).contains(&x) {
                assert_eq!(px, &[0, 255, 0, 255], "expected green at ({x}, {y}), got {px:?}");
                green_count += 1;
            } else {
                assert_eq!(px, &[0, 0, 0, 255], "expected black outside target box at ({x}, {y}), got {px:?}");
            }
        }
    }
    assert_eq!(green_count, 96, "expected exact 12x8 = 96 green pixels");
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_copy_texture_to_buffer_then_render_pass_sample_readback() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    let wgsl = r#"
@group(0) @binding(0) var src_tex: texture_2d<f32>;
@group(0) @binding(1) var src_smp: sampler;
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return textureSample(src_tex, src_smp, vec2<f32>(0.5, 0.5)); }
"#;
    let src_tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("copy_then_sample_src"),
        size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let cyan = [0u8, 255, 255, 255].repeat(16);
    queue.write_texture(
        src_tex.as_image_copy(),
        &cyan,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
        label: Some("cts_bgl"),
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
        label: Some("cts_pl"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipe = make_render_pipe(&device, "cts_pipe", &pl, wgsl, PrimitiveState::default());
    let smp = device.create_sampler(&SamplerDescriptor::default());
    let src_view = src_tex.create_view(&TextureViewDescriptor::default());
    let bg = device.create_bind_group(&exports::BindGroupDescriptor {
        label: Some("cts_bg"),
        layout: &bgl,
        entries: &[
            exports::BindGroupEntry { binding: 0, resource: exports::BindingResource::TextureView(&src_view) },
            exports::BindGroupEntry { binding: 1, resource: exports::BindingResource::Sampler(&smp) },
        ],
    });
    let copy_buf = device.create_buffer(&BufferDescriptor {
        label: Some("cts_copy_rb"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let dst_rt = make_rt(&device, "cts_dst_rt", 4, 4);
    let dst_view = dst_rt.create_view(&TextureViewDescriptor::default());

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    // Same encoder: copy_texture_to_buffer transitions src_tex to TRANSFER_SRC_OPTIMAL and must
    // restore SHADER_READ_ONLY_OPTIMAL before the render pass samples it.
    enc.copy_texture_to_buffer(
        src_tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &copy_buf,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(4) },
        },
        Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&copy_buf, MapMode::Read, .., |r| assert!(r.is_ok()));
    {
        let mut rp = enc.begin_render_pass(&exports::RenderPassDescriptor {
            label: Some("cts_sample_pass"),
            color_attachments: &[Some(exports::RenderPassColorAttachment {
                view: &dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_bind_group(0, &bg, &[]);
        rp.set_pipeline(&pipe);
        rp.draw(0..3, 0..1);
    }
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "copy_texture_to_buffer -> sample must be valid");
    let rt_px = readback_texture(&device, &queue, enc, &dst_rt, 4, 4);
    let copy_px = copy_buf.slice(..).get_mapped_range().expect("copy_buf mapped").to_vec();
    copy_buf.unmap();
    for px in copy_px.chunks_exact(4) {
        assert_eq!(px, &[0, 255, 255, 255], "copy_texture_to_buffer must read back cyan");
    }
    for px in rt_px.chunks_exact(4) {
        assert_eq!(px, &[0, 255, 255, 255], "sampled render pass after copy_texture_to_buffer must draw cyan");
    }
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn vulkan_forget_lifetime_pass_teardown_drops_all_refs() {
    let Some((device, queue)) = open_test_vulkan_device() else { return };
    {
        let wgsl = r#"
struct ColorUniform { color: vec4<f32> };
@group(0) @binding(0) var<uniform> u: ColorUniform;
@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}
@fragment
fn fs_main() -> @location(0) vec4<f32> { return u.color; }
"#;
        let bgl = device.create_bind_group_layout(&exports::BindGroupLayoutDescriptor {
            label: Some("td_bgl"),
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&exports::PipelineLayoutDescriptor {
            label: Some("td_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipe = make_render_pipe(&device, "td_pipe", &pl, wgsl, PrimitiveState::default());
        let buf = device.create_buffer_init(&exports::util::BufferInitDescriptor {
            label: Some("td_u"),
            contents: bytemuck::cast_slice::<f32, u8>(&[0.0, 1.0, 0.0, 1.0]),
            usage: BufferUsages::UNIFORM,
        });
        let bg = device.create_bind_group(&exports::BindGroupDescriptor {
            label: Some("td_bg"),
            layout: &bgl,
            entries: &[exports::BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
        });
        let rt = make_rt(&device, "td_rt", 4, 4);
        let view = rt.create_view(&TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp: exports::RenderPass<'static> = enc
                .begin_render_pass(&exports::RenderPassDescriptor {
                    label: Some("td_pass"),
                    color_attachments: &[Some(exports::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            rp.set_bind_group(0, &bg, &[]);
            rp.set_pipeline(&pipe);
            rp.draw(0..3, 0..1);
        }
        queue.submit([enc.finish()]);
        device.poll(PollType::wait_indefinitely()).expect("poll teardown submit");
    }
    drop(queue);
    device.poll(PollType::Poll).expect("poll teardown retire");
    assert_eq!(
        device.0.strong_ref_count(),
        1,
        "all pass_binds and pass resources must release VulkanDeviceShared refs on teardown",
    );
}

#[test]
fn pass_bind_state_graphics_clean_fast_path_and_invalidations() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    struct TrackedLayout { sets: Vec<u32>, push_tag: u32, push_size: u32 }
    #[derive(Clone)]
    struct TrackedGroup {
        id: u64,
        tag: u32,
        dyn_bindings: Vec<DynamicBufferBinding>,
        compat_checks: Rc<Cell<usize>>,
        offset_checks: Rc<Cell<usize>>,
    }
    impl BindGroupRef for TrackedGroup {
        type SetId = u64;
        type Layout = Arc<TrackedLayout>;
        fn set_id(&self) -> u64 { self.id }
        fn validate_dynamic_offsets(&self, offs: &[u32]) -> Result<(), super::VulkanError> {
            self.offset_checks.set(self.offset_checks.get() + 1);
            validate_dynamic_buffer_offsets(&self.dyn_bindings, offs, 256, 32)
        }
        fn is_compatible_with_slot(&self, layout: &Arc<TrackedLayout>, slot: usize) -> bool {
            self.compat_checks.set(self.compat_checks.get() + 1);
            layout.sets.get(slot).is_some_and(|&t| t == self.tag)
        }
    }
    impl PipelineLayoutRef for Arc<TrackedLayout> {
        type Group = TrackedGroup;
        fn set_count(&self) -> usize { self.sets.len() }
        fn compatible_through(&self, other: &Self, s: usize) -> bool {
            self.push_tag == other.push_tag && s < self.sets.len() && s < other.sets.len()
                && self.sets[..=s] == other.sets[..=s]
        }
        fn compatible_for_push_constants(&self, other: &Self) -> bool { self.push_tag == other.push_tag }
        fn push_constant_size(&self) -> u32 { self.push_size }
        fn same_layout(&self, other: &Self) -> bool { Arc::ptr_eq(self, other) }
    }

    let compat = Rc::new(Cell::new(0));
    let offsets = Rc::new(Cell::new(0));
    let dyn_b = DynamicBufferBinding { binding: 0, is_storage: false, base_offset: 0, bound_size: 64, buffer_size: 1024 };
    let g0 = TrackedGroup { id: 1, tag: 10, dyn_bindings: vec![dyn_b], compat_checks: Rc::clone(&compat), offset_checks: Rc::clone(&offsets) };
    let g_bad = TrackedGroup { id: 2, tag: 99, dyn_bindings: Vec::new(), compat_checks: Rc::clone(&compat), offset_checks: Rc::clone(&offsets) };
    let l1 = Arc::new(TrackedLayout { sets: vec![10], push_tag: 1, push_size: 16 });
    let l1_clone_alloc = Arc::new(TrackedLayout { sets: vec![10], push_tag: 1, push_size: 16 });
    let mut state = PassBindState::<Arc<TrackedLayout>, TrackedGroup>::new();
    let (mut checks, mut binds) = (0usize, 0usize);

    // Failures never mark the pass clean.
    assert!(!state.is_graphics_clean());
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    state.set_graphics_pipeline(Arc::clone(&l1), 1);
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    state.set_vertex_buffer(0);
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    state.note_push_constants(&l1);
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    state.set_bind_group(0, Some(&g_bad), &[]).unwrap();
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    offsets.set(0);
    state.set_bind_group(0, Some(&g0), &[0]).unwrap();
    assert_eq!(offsets.get(), 1, "dynamic offsets validated once on staging");
    assert!(state.flush_graphics_for_test(|_| Err(super::VulkanError::InvalidArgument("layout")), |_, _, _, _| binds += 1).is_err());
    assert!(!state.is_graphics_clean() && binds == 0);

    // First valid flush checks each slot once (no double validation or duplicate offset check).
    compat.set(0);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).unwrap();
    assert!(state.is_graphics_clean());
    assert_eq!((compat.get(), offsets.get(), checks, binds), (1, 1, 1, 1));

    // Steady consecutive flush + `flush_with` skip validation and binding entirely.
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).unwrap();
    state.flush_with(|_, _, _, _| binds += 1).unwrap();
    assert_eq!((compat.get(), offsets.get(), checks, binds), (1, 1, 1, 1));

    // Same `Arc` layout + same required vertex slots stays clean; clearing VBO still rejects on fast path.
    state.set_graphics_pipeline(Arc::clone(&l1), 1);
    assert!(state.is_graphics_clean());
    state.clear_vertex_buffer(0);
    assert!(state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).is_err());
    assert!(state.flush_with(|_, _, _, _| binds += 1).is_err());
    state.set_vertex_buffer(0);
    state.flush_graphics_for_test(|_| { checks += 1; Ok(()) }, |_, _, _, _| binds += 1).unwrap();
    assert_eq!((compat.get(), checks, binds), (1, 1, 1));

    // Distinct `Arc` allocation, changed required vertex slots, offset update, push constants, unbind, poison, clear, reset all invalidate.
    state.set_graphics_pipeline(Arc::clone(&l1), 3);
    assert!(!state.is_graphics_clean());
    state.set_graphics_pipeline(Arc::clone(&l1), 1);
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    assert!(state.is_graphics_clean());
    state.set_graphics_pipeline(l1_clone_alloc, 1);
    assert!(!state.is_graphics_clean(), "distinct Arc must invalidate (Arc::ptr_eq)");
    state.set_graphics_pipeline(Arc::clone(&l1), 1);
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.set_bind_group(0, Some(&g0), &[256]).unwrap();
    assert!(!state.is_graphics_clean(), "dynamic offset update must invalidate");
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.note_push_constants(&l1);
    assert!(!state.is_graphics_clean());
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.set_bind_group(0, None, &[]).unwrap();
    assert!(!state.is_graphics_clean());
    state.set_bind_group(0, Some(&g0), &[0]).unwrap();
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.poison_bind_group(0).unwrap();
    assert!(!state.is_graphics_clean());
    assert!(state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).is_err());
    assert!(!state.is_graphics_clean());
    state.set_bind_group(0, Some(&g0), &[0]).unwrap();
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.set_pipeline_layout(Arc::clone(&l1));
    assert!(!state.is_graphics_clean(), "set_pipeline_layout changes required_vertex_slots 1 -> 0");
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.clear_pipeline_layout();
    assert!(!state.is_graphics_clean());
    state.set_graphics_pipeline(Arc::clone(&l1), 1);
    state.set_vertex_buffer(0);
    state.flush_graphics_for_test(|_| Ok(()), |_, _, _, _| {}).unwrap();
    state.reset();
    assert!(!state.is_graphics_clean());
}
