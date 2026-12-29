//! Layout, trait, invalid-handle parity, shared pipeline-layout, and `VulkanBindGroupInner`
//! inline-vs-spill tests for `vulkan::exports`.

use core::fmt;
#[cfg(target_pointer_width = "64")]
use core::mem::size_of;
use core::sync::atomic::Ordering;
use std::sync::Arc;

use rune_alloc::{SmallBuf, SmallVec};

use crate::error_hub::ErrorHub;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
    DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor, PipelineCompilationOptions,
    PollType, PrimitiveState, RequestAdapterOptions, SamplerBindingType, SamplerDescriptor,
    ShaderStages, TextureDimension, TextureFormat, TextureSampleType, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};

use super::super::pass_state::DynamicBufferBinding;
use super::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor,
    BindingResource, Buffer, ComputePipeline, ComputePipelineDescriptor, Device, Instance,
    PipelineLayout, PipelineLayoutDescriptor, Queue, RenderPipeline, RenderPipelineDescriptor,
    ShaderModule, Texture, TextureDescriptor, TextureView, VertexState,
};

fn try_create_device() -> Option<(Device, Queue)> {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(
        instance.request_adapter(&RequestAdapterOptions::default()),
    )
    .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn assert_handle_traits<T: Clone + fmt::Debug + Eq + Send + Sync>() {}

fn sample_tex_desc(width: u32, height: u32, mips: u32, samples: u32) -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: None,
        size: Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: mips,
        sample_count: samples,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    }
}

#[test]
fn export_handle_sizes_and_traits() {
    assert_handle_traits::<Buffer>();
    assert_handle_traits::<Texture>();
    assert_handle_traits::<TextureView>();
    assert_handle_traits::<PipelineLayout>();
    assert_handle_traits::<RenderPipeline>();
    assert_handle_traits::<ComputePipeline>();
    assert_handle_traits::<ShaderModule>();

    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<Buffer>() <= 32, "Buffer size {}", size_of::<Buffer>());
        assert!(size_of::<Texture>() <= 16, "Texture size {}", size_of::<Texture>());
        assert!(size_of::<TextureView>() <= 24, "TextureView size {}", size_of::<TextureView>());
    }
}

#[test]
fn invalid_buffer_and_texture_preserve_metadata_and_equality() {
    let hub_a = ErrorHub::new();
    let hub_b = ErrorHub::new();

    let b1 = Buffer::invalid(Arc::clone(&hub_a), 128, BufferUsages::UNIFORM);
    let b2 = Buffer::invalid(Arc::clone(&hub_a), 128, BufferUsages::STORAGE);
    let b_diff_size = Buffer::invalid(Arc::clone(&hub_a), 256, BufferUsages::UNIFORM);
    let b_diff_hub = Buffer::invalid(Arc::clone(&hub_b), 128, BufferUsages::UNIFORM);

    assert!(b1.raw_vulkan().is_none());
    assert_eq!(b1.size(), 128);
    assert_eq!(b1.usage(), BufferUsages::UNIFORM);
    assert_eq!(b1, b1.clone());
    assert_eq!(b1, b2);
    assert_ne!(b1, b_diff_size);
    assert_ne!(b1, b_diff_hub);
    assert!(format!("{b1:?}").contains("VulkanExportBuffer"));
    b1.unmap();
    b1.destroy();

    let d1 = sample_tex_desc(16, 8, 0, 0);
    let d2 = TextureDescriptor { format: TextureFormat::Bgra8Unorm, ..d1.clone() };
    let d_diff_size = sample_tex_desc(32, 8, 1, 1);

    let t1 = Texture::invalid(Arc::clone(&hub_a), &d1);
    let t2 = Texture::invalid(Arc::clone(&hub_a), &d2);
    let t_diff_size = Texture::invalid(Arc::clone(&hub_a), &d_diff_size);
    let t_diff_hub = Texture::invalid(Arc::clone(&hub_b), &d1);

    assert!(t1.raw_vulkan().is_none());
    assert!(t1.raw_vk_image().is_none());
    assert_eq!(t1.size(), Extent3d { width: 16, height: 8, depth_or_array_layers: 1 });
    assert_eq!((t1.width(), t1.height(), t1.depth_or_array_layers()), (16, 8, 1));
    assert_eq!((t1.mip_level_count(), t1.sample_count()), (1, 1));
    assert_eq!(t1.dimension(), TextureDimension::D2);
    assert_eq!(t1.format(), TextureFormat::Rgba8Unorm);
    assert_eq!(t1.usage(), TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST);
    assert!(format!("{t1:?}").contains("VulkanExportTexture"));

    // Cloning an invalid Texture shares its boxed metadata Arc without touching ErrorHub's count.
    let hub_refs_before = Arc::strong_count(&hub_a);
    let t1_clone = t1.clone();
    assert_eq!(Arc::strong_count(&hub_a), hub_refs_before);
    assert_eq!(t1, t1_clone);
    assert_eq!(t1, t2);
    assert_ne!(t1, t_diff_size);
    assert_ne!(t1, t_diff_hub);

    let view = t1.create_view(&TextureViewDescriptor::default());
    assert!(view.raw.is_none());
    assert_eq!(view.texture(), &t1);
    assert_eq!(view.texture().format(), TextureFormat::Rgba8Unorm);
    assert_eq!(view, view.clone());
    assert_eq!(Arc::strong_count(&hub_a), hub_refs_before);
    t1.destroy();
}

#[test]
fn pipeline_layout_shares_arc_slice_across_pipelines() {
    let shared: Arc<[Option<BindGroupLayout>]> = Arc::from([Some(BindGroupLayout { raw: None }), None]);
    let pl = PipelineLayout { raw: None, layouts: Arc::clone(&shared) };
    let pl_clone = pl.clone();
    let rp = RenderPipeline::new(None, Arc::clone(&pl.layouts));
    let cp = ComputePipeline { raw: None, layouts: Arc::clone(&pl.layouts) };
    let cp_clone = cp.clone();

    assert!(Arc::ptr_eq(&shared, &pl_clone.layouts));
    assert!(Arc::ptr_eq(&shared, &rp.0.layouts));
    assert!(Arc::ptr_eq(&shared, &cp.layouts));
    assert!(Arc::ptr_eq(&shared, &cp_clone.layouts));
    assert_eq!(Arc::strong_count(&shared), 6);
    assert!(rp.get_bind_group_layout(0).raw.is_none());
    assert!(cp.get_bind_group_layout(1).raw.is_none());
    assert!(cp.get_bind_group_layout(99).raw.is_none());
}

#[test]
fn small_inline_storage_bounds_and_spill_parity() {
    let mut bufs: SmallBuf<u32, 4> = SmallBuf::with_capacity(4);
    for i in 0..4u32 {
        bufs.push(i);
        assert!(!bufs.spilled());
    }
    bufs.push(4);
    assert!(bufs.spilled());
    let collected: Vec<u32> = bufs.iter().copied().collect();
    assert_eq!(collected, [0, 1, 2, 3, 4]);

    let mut dyns: SmallVec<DynamicBufferBinding, 2> = SmallVec::with_capacity(2);
    for binding in [0u32, 1] {
        dyns.push(DynamicBufferBinding { binding, ..Default::default() });
        assert!(!dyns.spilled());
    }
    dyns.push(DynamicBufferBinding { binding: 2, ..Default::default() });
    assert!(dyns.spilled());
    assert_eq!(dyns.iter().map(|b| b.binding).collect::<Vec<_>>(), [0, 1, 2]);
}

#[test]
fn valid_handles_single_arc_clone_and_bind_group_inline_spill() {
    let Some((device, queue)) = try_create_device() else { return };
    let hub = &device.0.shared.error_hub;
    let hub_before = Arc::strong_count(hub);

    let buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 64,
        usage: BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    assert_eq!(Arc::strong_count(hub), hub_before);
    let buf_clone = buf.clone();
    assert_eq!(buf, buf_clone);
    assert_eq!(buf.size(), 64);
    assert_eq!(buf.usage(), BufferUsages::UNIFORM);
    assert_eq!(Arc::strong_count(hub), hub_before);
    assert_eq!(Arc::strong_count(&buf.raw_vulkan().expect("valid buffer").inner), 2);
    let inv_buf = Buffer::invalid(Arc::clone(hub), 64, BufferUsages::UNIFORM);
    assert_ne!(buf, inv_buf);
    drop(inv_buf);

    let tex_desc = sample_tex_desc(4, 4, 1, 1);
    let tex = device.create_texture(&tex_desc);
    assert_eq!(Arc::strong_count(hub), hub_before);
    let tex_clone = tex.clone();
    assert_eq!(tex, tex_clone);
    assert_eq!(tex.size(), tex_desc.size);
    assert_eq!(Arc::strong_count(hub), hub_before);
    assert_eq!(Arc::strong_count(&tex.raw_vulkan().expect("valid texture").inner), 2);
    let inv_tex = Texture::invalid(Arc::clone(hub), &tex_desc);
    assert_ne!(tex, inv_tex);
    drop(inv_tex);
    drop(tex_clone);

    let view = tex.create_view(&TextureViewDescriptor::default());
    assert_eq!(view.texture(), &tex);
    assert_eq!(Arc::strong_count(hub), hub_before);
    let tex_refs_with_view = Arc::strong_count(&tex.raw_vulkan().expect("valid texture").inner);
    let view_clone = view.clone();
    assert_eq!(view, view_clone);
    assert_eq!(Arc::strong_count(hub), hub_before);
    assert_eq!(Arc::strong_count(&view.raw.as_ref().expect("valid view").inner), 2);
    assert_eq!(Arc::strong_count(&tex.raw_vulkan().expect("valid texture").inner), tex_refs_with_view + 1);
    drop(view_clone);

    // `PipelineLayout` shares its `Arc<[Option<BindGroupLayout>]>` with both pipeline kinds.
    let empty_bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &[] });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&empty_bgl), None],
        immediate_size: 0,
    });
    let bad_shader = ShaderModule::invalid();
    let scope_rp = device.push_error_scope(ErrorFilter::Validation);
    let rp = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: None,
        layout: Some(&pl),
        vertex: VertexState {
            module: &bad_shader,
            entry_point: None,
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: None,
        multiview_mask: None,
        cache: None,
    });
    assert!(rune_core::task::block_on(scope_rp.pop()).is_some());
    let scope_cp = device.push_error_scope(ErrorFilter::Validation);
    let cp = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: Some(&pl),
        module: &bad_shader,
        entry_point: None,
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    assert!(rune_core::task::block_on(scope_cp.pop()).is_some());
    assert!(Arc::ptr_eq(&pl.layouts, &rp.0.layouts));
    assert!(Arc::ptr_eq(&pl.layouts, &cp.layouts));

    // `VulkanBindGroupInner` inline (<= 4 buffers/views, <= 2 samplers) vs spill (> cap), and
    // single view reference (no duplicate `bound_views`) still marked by `mark_used`.
    let mk_buf_bg = |count: u32| {
        let layout_entries: Vec<_> = (0..count)
            .map(|binding| BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            })
            .collect();
        let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &layout_entries });
        let entries: Vec<_> = (0..count)
            .map(|binding| BindGroupEntry { binding, resource: buf.as_entire_binding() })
            .collect();
        device.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl, entries: &entries })
    };
    let bg4_buf = mk_buf_bg(4);
    let bg5_buf = mk_buf_bg(5);
    assert_eq!(bg4_buf.raw.as_ref().expect("bg4_buf").inner.bound_buffers.len(), 4);
    assert!(!bg4_buf.raw.as_ref().expect("bg4_buf").inner.bound_buffers.spilled());
    assert_eq!(bg5_buf.raw.as_ref().expect("bg5_buf").inner.bound_buffers.len(), 5);
    assert!(bg5_buf.raw.as_ref().expect("bg5_buf").inner.bound_buffers.spilled());

    let mk_view_bg = |count: u32| {
        let layout_entries: Vec<_> = (0..count)
            .map(|binding| BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            })
            .collect();
        let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &layout_entries });
        let entries: Vec<_> = (0..count)
            .map(|binding| BindGroupEntry { binding, resource: BindingResource::TextureView(&view) })
            .collect();
        device.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl, entries: &entries })
    };
    let view_raw = view.raw.as_ref().expect("valid view");
    let view_refs_before = Arc::strong_count(&view_raw.inner);
    let bg4_view = mk_view_bg(4);
    let bg4_inner = &bg4_view.raw.as_ref().expect("bg4_view").inner;
    assert_eq!(bg4_inner.bound_view_layouts.len(), 4);
    assert!(!bg4_inner.bound_view_layouts.spilled());
    assert_eq!(Arc::strong_count(&view_raw.inner), view_refs_before + 4);
    let bg5_view = mk_view_bg(5);
    let bg5_inner = &bg5_view.raw.as_ref().expect("bg5_view").inner;
    assert_eq!(bg5_inner.bound_view_layouts.len(), 5);
    assert!(bg5_inner.bound_view_layouts.spilled());
    assert_eq!(Arc::strong_count(&view_raw.inner), view_refs_before + 9);

    let sub = queue.submit(core::iter::empty());
    device.poll(PollType::wait_indefinitely()).expect("poll empty submit");
    bg4_inner.mark_used(sub.index);
    assert!(view_raw.inner.last_used_serial.load(Ordering::Acquire) >= sub.index);

    let sampler = device.create_sampler(&SamplerDescriptor::default());
    let mk_smp_bg = |count: u32| {
        let layout_entries: Vec<_> = (0..count)
            .map(|binding| BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Sampler(SamplerBindingType::Filtering),
                count: None,
            })
            .collect();
        let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: None, entries: &layout_entries });
        let entries: Vec<_> = (0..count)
            .map(|binding| BindGroupEntry { binding, resource: BindingResource::Sampler(&sampler) })
            .collect();
        device.create_bind_group(&BindGroupDescriptor { label: None, layout: &bgl, entries: &entries })
    };
    let bg2_smp = mk_smp_bg(2);
    let bg3_smp = mk_smp_bg(3);
    assert!(!bg2_smp.raw.as_ref().expect("bg2_smp").inner.bound_samplers.spilled());
    assert!(bg3_smp.raw.as_ref().expect("bg3_smp").inner.bound_samplers.spilled());
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn multi_entry_point_shader_module_splits_stages_and_caches() {
    use std::borrow::Cow;

    use crate::types::{
        COPY_BYTES_PER_ROW_ALIGNMENT, Color, ColorTargetState, ColorWrites,
        CommandEncoderDescriptor, LoadOp, MapMode, MultisampleState, Operations,
        ShaderModuleDescriptor, ShaderSource, StoreOp, TexelCopyBufferInfo, TexelCopyBufferLayout,
    };

    use super::{
        FragmentState, RenderPassColorAttachment, RenderPassDescriptor,
        util::{BufferInitDescriptor, DeviceExt as _},
    };

    const WGSL: &str = r#"
struct ColorU { v: vec4<f32> }
@group(0) @binding(0) var<uniform> u0: ColorU;
@group(1) @binding(0) var<uniform> u1: ColorU;

@vertex
fn vs_a(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}

@fragment
fn fs_a() -> @location(0) vec4<f32> { return u0.v; }

@vertex
fn vs_b(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.0, 1.0);
}

@fragment
fn fs_b() -> @location(0) vec4<f32> { return u0.v + u1.v; }
"#;

    crate::register_wgsl_compiler();
    let Some((device, queue)) = try_create_device() else { return };

    let s_val = device.push_error_scope(ErrorFilter::Validation);
    let s_int = device.push_error_scope(ErrorFilter::Internal);
    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("multi_ep"),
        source: ShaderSource::Wgsl(Cow::Borrowed(WGSL)),
    });
    assert!(rune_core::task::block_on(s_int.pop()).is_none());
    assert!(rune_core::task::block_on(s_val.pop()).is_none());
    assert!(shader.is_valid());
    let cached = |m: &ShaderModule| m.inner.as_deref().map_or(0, |i| i.cached_stage_count());
    assert_eq!(cached(&shader), 0, "no VkShaderModule created before pipeline build");

    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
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
    let pl_a = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("pl_a"), bind_group_layouts: &[Some(&bgl)], immediate_size: 0,
    });
    let pl_b = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("pl_b"), bind_group_layouts: &[Some(&bgl), Some(&bgl)], immediate_size: 0,
    });
    let targets = [Some(ColorTargetState {
        format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL,
    })];
    let mk_pipe = |pl: &PipelineLayout, vs: &str, fs: &str| {
        device.create_render_pipeline(&RenderPipelineDescriptor {
            label: None,
            layout: Some(pl),
            vertex: VertexState {
                module: &shader, entry_point: Some(vs),
                compilation_options: PipelineCompilationOptions::default(), buffers: &[],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: &shader, entry_point: Some(fs),
                compilation_options: PipelineCompilationOptions::default(), targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        })
    };

    let pipe_a = mk_pipe(&pl_a, "vs_a", "fs_a");
    let pipe_b = mk_pipe(&pl_b, "vs_b", "fs_b");
    assert!(pipe_a.0.raw.is_some() && pipe_b.0.raw.is_some());
    assert_eq!(cached(&shader), 4);
    let pipe_a2 = mk_pipe(&pl_a, "vs_a", "fs_a");
    assert!(pipe_a2.0.raw.is_some());
    assert_eq!(cached(&shader), 4, "stage cache must reuse compiled modules");

    let mk_bg = |rgba: [f32; 4]| {
        let buf = device.create_buffer_init(&BufferInitDescriptor {
            label: None, contents: bytemuck::cast_slice(&rgba), usage: BufferUsages::UNIFORM,
        });
        device.create_bind_group(&BindGroupDescriptor {
            label: None, layout: &bgl,
            entries: &[BindGroupEntry { binding: 0, resource: buf.as_entire_binding() }],
        })
    };
    let bg0 = mk_bg([1.0, 0.0, 0.0, 1.0]);
    let bg1 = mk_bg([0.0, 1.0, 0.0, 0.0]);
    let ext = Extent3d { width: 4, height: 2, depth_or_array_layers: 1 };
    let row_bytes = COPY_BYTES_PER_ROW_ALIGNMENT;
    let rt = device.create_texture(&TextureDescriptor {
        label: None, size: ext, mip_level_count: 1, sample_count: 1,
        dimension: TextureDimension::D2, format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC, view_formats: &[],
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("multi_ep_rb"),
        size: u64::from(row_bytes) * u64::from(ext.height),
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let view = rt.create_view(&TextureViewDescriptor::default());
    let s_draw = device.push_error_scope(ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    {
        let mut rp = enc.begin_render_pass(&RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(RenderPassColorAttachment {
                view: &view, depth_slice: None, resolve_target: None,
                ops: Operations { load: LoadOp::Clear(Color::BLACK), store: StoreOp::Store },
            })],
            ..Default::default()
        });
        rp.set_scissor_rect(0, 0, 2, 2);
        rp.set_pipeline(&pipe_a);
        rp.set_bind_group(0, &bg0, &[]);
        rp.draw(0..3, 0..1);
        rp.set_scissor_rect(2, 0, 2, 2);
        rp.set_pipeline(&pipe_b);
        rp.set_bind_group(0, &bg0, &[]);
        rp.set_bind_group(1, &bg1, &[]);
        rp.draw(0..3, 0..1);
    }
    enc.copy_texture_to_buffer(
        rt.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout {
                offset: 0, bytes_per_row: Some(row_bytes), rows_per_image: Some(ext.height),
            },
        },
        ext,
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
    queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll multi-ep draw");
    device.poll(PollType::Poll).expect("poll multi-ep map");
    assert!(rune_core::task::block_on(s_draw.pop()).is_none());
    {
        let mapped = rb.slice(..).get_mapped_range().expect("multi-ep readback");
        let stride = row_bytes as usize;
        assert_eq!(&mapped[0..4], &[255, 0, 0, 255], "left half (pipeline A) must be red");
        assert_eq!(&mapped[12..16], &[255, 255, 0, 255], "right half (pipeline B) must be yellow");
        assert_eq!(&mapped[stride..stride + 4], &[255, 0, 0, 255], "row 1 left (pipeline A)");
        assert_eq!(&mapped[stride + 12..stride + 16], &[255, 255, 0, 255], "row 1 right (pipeline B)");
    }
    rb.unmap();

    let bad_int = device.push_error_scope(ErrorFilter::Internal);
    let bad = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("bad"), source: ShaderSource::Wgsl(Cow::Borrowed("not valid wgsl")),
    });
    assert!(rune_core::task::block_on(bad_int.pop()).is_some() && !bad.is_valid());

    let mis_val = device.push_error_scope(ErrorFilter::Validation);
    let mis_int = device.push_error_scope(ErrorFilter::Internal);
    let mis = mk_pipe(&pl_a, "fs_a", "fs_a");
    assert!(mis.0.raw.is_none());
    assert!(rune_core::task::block_on(mis_int.pop()).is_some());
    assert!(rune_core::task::block_on(mis_val.pop()).is_some());
    assert_eq!(cached(&shader), 4);
}


#[test]
fn write_buffer_with_staging_bounds_ordering_and_multi_view() {
    use core::sync::atomic::AtomicBool;
    use crate::types::{BufferSize, CommandEncoderDescriptor, MapMode};

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<super::QueueWriteBufferView<'static>>();
    let sz = |n: u64| match BufferSize::new(n) {
        Some(v) => v,
        None => panic!("expected non-zero BufferSize"),
    };
    let Some((device, queue)) = try_create_device() else { return };
    let read_span = |src: &Buffer, off: u64, len: u64| -> Vec<u8> {
        let rb = device.create_buffer(&BufferDescriptor {
            label: Some("wbw_rb"),
            size: len,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(src, off, &rb, 0, Some(len));
        let ok = Arc::new(AtomicBool::new(false));
        let ok2 = Arc::clone(&ok);
        enc.map_buffer_on_submit(&rb, MapMode::Read, .., move |res| {
            ok2.store(res.is_ok(), Ordering::Release);
        });
        assert_ne!(queue.submit([enc.finish()]).index, 0);
        assert!(device.poll(PollType::wait_indefinitely()).is_ok());
        assert!(device.poll(PollType::Poll).is_ok());
        assert!(ok.load(Ordering::Acquire));
        let bytes = match rb.slice(..).get_mapped_range() {
            Ok(view) => view.to_vec(),
            Err(err) => panic!("readback map failed: {err:?}"),
        };
        rb.unmap();
        bytes
    };

    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_buf"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let invalid = Buffer::invalid(Arc::clone(&device.0.shared.error_hub), 16, BufferUsages::COPY_DST);
    let clean = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&invalid, 0, sz(4)).is_none());
    assert!(queue.write_buffer_with(&buf, 12, sz(8)).is_none());
    assert!(queue.write_buffer_with(&buf, u64::MAX - 3, sz(4)).is_none());
    assert!(rune_core::task::block_on(clean.pop()).is_none());

    let no_copy = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_no_copy"),
        size: 16,
        usage: BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    let s = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&no_copy, 0, sz(4)).is_none());
    assert!(rune_core::task::block_on(s.pop()).is_some());
    for (off, len) in [(2, 4), (0, 2)] {
        let s = device.push_error_scope(ErrorFilter::Validation);
        assert!(queue.write_buffer_with(&buf, off, sz(len)).is_none());
        assert!(rune_core::task::block_on(s.pop()).is_some());
    }
    let mapped = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_mapped"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: true,
    });
    let s = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&mapped, 0, sz(4)).is_none());
    assert!(rune_core::task::block_on(s.pop()).is_some());
    mapped.unmap();

    // Two overlapping views lease disjoint staging slices and stay pinned across submit.
    let Some(mut v1) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v1"); };
    let Some(mut v2) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v2"); };
    assert_ne!(v1.as_ptr(), v2.as_ptr());
    v1.fill(0x11);
    v2.fill(0x22);
    drop(v2);
    queue.write_buffer(&buf, 4, &[0x33; 4]);
    assert_ne!(queue.submit(core::iter::empty()).index, 0);
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    assert!(device.0.shared.upload_ring.live_slab_count() >= 1);
    drop(v1);
    assert_eq!(read_span(&buf, 0, 16), [0x11; 16]);

    // Partial write preserves surrounding bytes.
    let Some(mut partial) = queue.write_buffer_with(&buf, 4, sz(8)) else { panic!("partial"); };
    partial.fill(0x44);
    drop(partial);
    let got = read_span(&buf, 0, 16);
    assert_eq!((&got[0..4], &got[4..12], &got[12..16]), (&[0x11; 4][..], &[0x44; 8][..], &[0x11; 4][..]));

    // Oversized write (> 2 MiB slab) submits immediately after any buffered pending writes.
    let big_len = 2 * 1024 * 1024 + 4;
    let big = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_big"),
        size: big_len,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let Some(mut bv) = queue.write_buffer_with(&big, 0, sz(big_len)) else { panic!("big"); };
    // Initialize every byte before drop; recycled slabs hold arbitrary initialized bytes.
    bv.fill(0x5A);
    bv[0..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    bv[big_len as usize - 4..].copy_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE]);
    queue.write_buffer(&big, 0, &[0x99; 4]);
    drop(bv);
    assert_eq!(read_span(&big, 0, 4), [0xDE, 0xAD, 0xBE, 0xEF]);
    assert_eq!(read_span(&big, 1024 * 1024, 4), [0x5A; 4]);
    assert_eq!(read_span(&big, big_len - 4, 4), [0xCA, 0xFE, 0xBA, 0xBE]);

    // Destroyed buffer rejects new views with None and discards held-view commits.
    let doomed = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_doomed"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    queue.write_buffer(&doomed, 0, &[0x22; 16]);
    let Some(mut doomed_view) = queue.write_buffer_with(&doomed, 0, sz(16)) else { panic!("doomed"); };
    doomed_view.fill(0x66);
    doomed.destroy();
    let s = device.push_error_scope(ErrorFilter::Validation);
    drop(doomed_view);
    assert!(queue.write_buffer_with(&doomed, 0, sz(16)).is_none());
    assert!(rune_core::task::block_on(s.pop()).is_none());
    assert_eq!(read_span(&doomed, 0, 16), [0x22; 16]);

    // Buffer from a dropped sibling device is rejected without marking this device lost.
    if let Some((other_dev, other_q)) = try_create_device() {
        let other_buf = other_dev.create_buffer(&BufferDescriptor {
            label: Some("wbw_other"),
            size: 16,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        drop((other_dev, other_q));
        let s = device.push_error_scope(ErrorFilter::Validation);
        assert!(queue.write_buffer_with(&other_buf, 0, sz(4)).is_none());
        assert!(rune_core::task::block_on(s.pop()).is_some());
        assert!(!device.is_lost());
    }

    // Mapping the target buffer while a view is held rejects the commit on drop.
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_map_race"),
        size: 16,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let Some(mut held) = queue.write_buffer_with(&rb, 0, sz(16)) else { panic!("held"); };
    held.fill(0x55);
    rb.slice(..).map_async(MapMode::Read, |res| assert!(res.is_ok()));
    let s = device.push_error_scope(ErrorFilter::Validation);
    drop(held);
    assert!(rune_core::task::block_on(s.pop()).is_some());
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    assert!(device.poll(PollType::Poll).is_ok());
    rb.unmap();

    // Destroyed device returns None without prematurely flipping is_lost before poll.
    device.destroy();
    assert!(queue.write_buffer_with(&buf, 0, sz(4)).is_none());
    assert!(!device.is_lost());
}

#[test]
fn non_coherent_upload_reservation_isolates_sibling_flushes() {
    use super::super::allocator::compute_non_coherent_range;
    use super::super::buffer::upload_ring::aligned_upload_reservation;

    assert_eq!(aligned_upload_reservation(16, 4, true, 64), Some((4, 16)));
    assert_eq!(aligned_upload_reservation(16, 4, false, 1), Some((4, 16)));
    assert_eq!(aligned_upload_reservation(16, 4, false, 64), Some((64, 64)));
    assert_eq!(aligned_upload_reservation(16, 256, false, 64), Some((256, 64)));
    assert_eq!(aligned_upload_reservation(64, 4, false, 64), Some((64, 64)));
    assert_eq!(aligned_upload_reservation(68, 4, false, 64), Some((64, 128)));
    assert_eq!(aligned_upload_reservation(u64::MAX, 4, false, 64), None);

    let (off0, len0) = compute_non_coherent_range(64, 4096, 0, 16, 64);
    let (off1, len1) = compute_non_coherent_range(64, 4096, 64, 16, 64);
    assert_eq!((off0, len0, off1, len1), (64, 64, 128, 64));
    assert_eq!(off0 + len0, off1);
}

#[test]
fn report_vk_error_for_prefixes_resource_label() {
    use super::super::VulkanError;
    use super::resources::report_vk_error_for;

    let hub = ErrorHub::new();
    let err = VulkanError::InvalidArgument("buffer usage must not be empty");

    let scope = hub.push_error_scope(ErrorFilter::Validation);
    report_vk_error_for(&hub, Some("glyph_atlas"), &err);
    let msg = rune_core::task::block_on(scope.pop()).expect("labeled validation error").to_string();
    assert!(msg.contains("glyph_atlas: invalid Vulkan argument: buffer usage must not be empty"), "{msg}");

    for unlabeled in [None, Some("")] {
        let scope = hub.push_error_scope(ErrorFilter::Validation);
        report_vk_error_for(&hub, unlabeled, &err);
        let msg = rune_core::task::block_on(scope.pop()).expect("unlabeled validation error").to_string();
        assert_eq!(msg, "Validation Error: invalid Vulkan argument: buffer usage must not be empty");
    }

    let oom_scope = hub.push_error_scope(ErrorFilter::OutOfMemory);
    report_vk_error_for(&hub, Some("staging_ring"), &VulkanError::OutOfMemory);
    let oom_msg = rune_core::task::block_on(oom_scope.pop()).expect("labeled oom error").to_string();
    assert!(oom_msg.contains("staging_ring: Vulkan out of memory"), "{oom_msg}");

    let Some((device, _queue)) = try_create_device() else { return };
    let buf_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad_buf = device.create_buffer(&BufferDescriptor {
        label: Some("bad_buf"),
        size: 16,
        usage: BufferUsages::empty(),
        mapped_at_creation: false,
    });
    assert!(bad_buf.raw_vulkan().is_none());
    let buf_msg = rune_core::task::block_on(buf_scope.pop()).expect("buffer error").to_string();
    assert!(buf_msg.contains("bad_buf:"), "{buf_msg}");

    let tex_scope = device.push_error_scope(ErrorFilter::Validation);
    let bad_tex = device.create_texture(&TextureDescriptor {
        label: Some("bad_tex"),
        size: Extent3d { width: 0, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert!(bad_tex.raw_vulkan().is_none());
    let tex_msg = rune_core::task::block_on(tex_scope.pop()).expect("texture error").to_string();
    assert!(tex_msg.contains("bad_tex:"), "{tex_msg}");
}

#[cfg(feature = "wgsl-compiler")]
#[test]
fn depth_prepass_then_mrt_same_encoder_preserves_attachment_1() {
    use std::borrow::Cow;

    use crate::types::{
        BlendComponent, BlendFactor, BlendOperation, BlendState, COPY_BYTES_PER_ROW_ALIGNMENT,
        Color, ColorTargetState, ColorWrites, CommandEncoderDescriptor, CompareFunction,
        DepthBiasState, DepthStencilState, LoadOp, MapMode, MultisampleState, Operations,
        ShaderModuleDescriptor, ShaderSource, StencilState, StoreOp, TexelCopyBufferInfo,
        TexelCopyBufferLayout,
    };
    use crate::vulkan::command::pass::needs_lavapipe_mrt_split;

    use super::{
        FragmentState, RenderPassColorAttachment, RenderPassDepthStencilAttachment,
        RenderPassDescriptor,
    };

    const WGSL: &str = r#"
struct FsOut {
    @location(0) att0: vec4<f32>,
    @location(1) att1: vec4<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    var pos = array<vec2<f32>, 3>(vec2<f32>(-1.0, -1.0), vec2<f32>(3.0, -1.0), vec2<f32>(-1.0, 3.0));
    return vec4<f32>(pos[vid], 0.5, 1.0);
}

@fragment
fn fs_mrt() -> FsOut {
    return FsOut(vec4<f32>(1.0, 0.0, 0.0, 1.0), vec4<f32>(0.0, 0.0, 0.0, 1.0));
}
"#;

    crate::register_wgsl_compiler();
    let Some((device, queue)) = try_create_device() else { return };
    let is_lavapipe = needs_lavapipe_mrt_split(
        device.0.shared.physical_properties.vendor_id,
        device.0.shared.adapter_info.device_type,
    );

    let ext = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
    let mk_tex = |label, format, usage| {
        device.create_texture(&TextureDescriptor {
            label: Some(label),
            size: ext,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let depth = mk_tex("prepass_depth", TextureFormat::Depth32Float, TextureUsages::RENDER_ATTACHMENT);
    let att0 = mk_tex("mrt_att0", TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);
    let att1 = mk_tex("mrt_att1", TextureFormat::Rgba8Unorm, TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC);
    let depth_view = depth.create_view(&TextureViewDescriptor::default());
    let view0 = att0.create_view(&TextureViewDescriptor::default());
    let view1 = att1.create_view(&TextureViewDescriptor::default());

    let shader = device.create_shader_module(ShaderModuleDescriptor {
        label: Some("depth_mrt"),
        source: ShaderSource::Wgsl(Cow::Borrowed(WGSL)),
    });
    assert!(shader.is_valid());
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: Some("depth_mrt_pl"),
        bind_group_layouts: &[],
        immediate_size: 0,
    });
    let depth_pipe = device.create_render_pipeline(&RenderPipelineDescriptor {
        label: Some("depth_prepass"),
        layout: Some(&pl),
        vertex: VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: PrimitiveState::default(),
        depth_stencil: Some(DepthStencilState {
            format: TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(CompareFunction::Less),
            stencil: StencilState::default(),
            bias: DepthBiasState::default(),
        }),
        multisample: MultisampleState::default(),
        fragment: None,
        multiview_mask: None,
        cache: None,
    });

    let additive = BlendState {
        color: BlendComponent { src_factor: BlendFactor::One, dst_factor: BlendFactor::One, operation: BlendOperation::Add },
        alpha: BlendComponent { src_factor: BlendFactor::One, dst_factor: BlendFactor::One, operation: BlendOperation::Add },
    };
    let mut att0_blends = vec![None];
    if device.0.shared.has_independent_blend {
        // Reproduces OIT-style independent blend: if Lavapipe loses `independent_blend_enable`,
        // att1 inherits att0's additive (ONE, ONE) blend and `0.0 + 1.0` leaves it at clear white.
        att0_blends.push(Some(additive));
    }

    let row_bytes = COPY_BYTES_PER_ROW_ALIGNMENT;
    let slice_bytes = u64::from(row_bytes) * u64::from(ext.height);
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("mrt_rb"),
        size: slice_bytes * 2,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    for att0_blend in att0_blends {
        let targets = [
            Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: att0_blend, write_mask: ColorWrites::ALL }),
            Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL }),
        ];
        let mrt_pipe = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("mrt_pipe"),
            layout: Some(&pl),
            vertex: VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: PrimitiveState::default(),
            depth_stencil: None,
            multisample: MultisampleState::default(),
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fs_mrt"),
                compilation_options: PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache: None,
        });

        let scope = device.push_error_scope(ErrorFilter::Validation);
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        {
            let mut rp = enc.begin_render_pass(&RenderPassDescriptor {
                label: Some("depth_pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(RenderPassDepthStencilAttachment {
                    view: &depth_view,
                    depth_ops: Some(Operations { load: LoadOp::Clear(1.0), store: StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            rp.set_pipeline(&depth_pipe);
            rp.draw(0..3, 0..1);
        }
        {
            let mut rp = enc.begin_render_pass(&RenderPassDescriptor {
                label: Some("mrt_pass"),
                color_attachments: &[
                    Some(RenderPassColorAttachment {
                        view: &view0, depth_slice: None, resolve_target: None,
                        ops: Operations { load: LoadOp::Clear(Color::TRANSPARENT), store: StoreOp::Store },
                    }),
                    Some(RenderPassColorAttachment {
                        view: &view1, depth_slice: None, resolve_target: None,
                        ops: Operations { load: LoadOp::Clear(Color::WHITE), store: StoreOp::Store },
                    }),
                ],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            rp.set_pipeline(&mrt_pipe);
            rp.draw(0..3, 0..1);
        }
        for (tex, offset) in [(&att0, 0), (&att1, slice_bytes)] {
            enc.copy_texture_to_buffer(
                tex.as_image_copy(),
                TexelCopyBufferInfo {
                    buffer: &rb,
                    layout: TexelCopyBufferLayout {
                        offset, bytes_per_row: Some(row_bytes), rows_per_image: Some(ext.height),
                    },
                },
                ext,
            );
        }
        enc.map_buffer_on_submit(&rb, MapMode::Read, .., |r| assert!(r.is_ok()));
        let cb = enc.finish();
        let prefix_len = cb.raw.as_ref().expect("valid cb").uses.prefix_cbs.len();
        assert_eq!(prefix_len, usize::from(is_lavapipe), "split only on Mesa Lavapipe");
        queue.submit([cb]);
        device.poll(PollType::wait_indefinitely()).expect("poll depth+mrt");
        device.poll(PollType::Poll).expect("poll depth+mrt map");
        assert!(rune_core::task::block_on(scope.pop()).is_none());
        {
            let mapped = rb.slice(..).get_mapped_range().expect("mrt readback");
            let off1 = slice_bytes as usize;
            assert_eq!(&mapped[0..4], &[255, 0, 0, 255], "att0 (blend={att0_blend:?})");
            assert_eq!(&mapped[off1..off1 + 4], &[0, 0, 0, 255], "att1 (blend={att0_blend:?})");
        }
        rb.unmap();
    }
}
