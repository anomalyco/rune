use core::sync::atomic::Ordering;
use std::sync::Arc;

use crate::error_hub::ErrorHub;
use crate::types::{
    BufferDescriptor, BufferUsages, DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor,
    MultisampleState, PipelineCompilationOptions, PrimitiveState, RequestAdapterOptions,
    TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};

use super::super::upload::Dx12TextureView;
use super::{
    BindGroupLayoutDescriptor, Buffer, ComputePipeline, ComputePipelineDescriptor, Device,
    Instance, PipelineLayout, PipelineLayoutDescriptor, Queue, RenderPipeline,
    RenderPipelineDescriptor, ShaderModule, Texture, TextureDescriptor, TextureView, VertexState,
};

fn open_warp_device() -> (Device, Queue) {
    let instance = Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter = rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions {
        force_fallback_adapter: true,
        ..Default::default()
    }))
    .expect("WARP adapter on Windows DX12");
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
        .expect("open dx12 device")
}

fn tex_desc(width: u32, height: u32, mips: u32, samples: u32) -> TextureDescriptor<'static> {
    TextureDescriptor {
        label: Some("export_handle_test"),
        size: Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: mips,
        sample_count: samples,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: &[],
    }
}

#[test]
fn export_handles_are_compact_and_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Buffer>();
    assert_send_sync::<Texture>();
    assert_send_sync::<TextureView>();
    assert_send_sync::<Dx12TextureView>();
    assert_send_sync::<PipelineLayout>();
    assert_send_sync::<RenderPipeline>();
    assert_send_sync::<ComputePipeline>();

    assert_eq!(size_of::<Dx12TextureView>(), size_of::<usize>());
    assert_eq!(
        size_of::<Option<Dx12TextureView>>(),
        size_of::<Dx12TextureView>()
    );
    assert_eq!(size_of::<ComputePipeline>(), size_of::<usize>());

    #[cfg(target_pointer_width = "64")]
    {
        assert!(size_of::<Buffer>() <= 32);
        assert!(size_of::<Texture>() <= 24);
        assert!(size_of::<TextureView>() <= 40);
    }
}

#[test]
fn invalid_handles_preserve_metadata_and_equality() {
    let hub_a = ErrorHub::new();
    let hub_b = ErrorHub::new();

    let b1 = Buffer::invalid(Arc::clone(&hub_a), 64, BufferUsages::COPY_DST);
    let b2 = Buffer::invalid(Arc::clone(&hub_a), 64, BufferUsages::UNIFORM);
    let b3 = Buffer::invalid(Arc::clone(&hub_a), 128, BufferUsages::COPY_DST);
    let b4 = Buffer::invalid(Arc::clone(&hub_b), 64, BufferUsages::COPY_DST);
    assert!(b1.raw_dx12().is_none());
    assert_eq!((b1.size(), b1.usage()), (64, BufferUsages::COPY_DST));
    assert_eq!(b1, b2);
    assert_ne!(b1, b3);
    assert_ne!(b1, b4);
    b1.unmap();
    b1.destroy();

    let d1 = tex_desc(16, 8, 0, 0);
    let d2 = tex_desc(32, 8, 1, 1);
    let t1 = Texture::invalid(Arc::clone(&hub_a), &d1);
    let t2 = Texture::invalid(Arc::clone(&hub_a), &d1);
    let t3 = Texture::invalid(Arc::clone(&hub_a), &d2);
    let t4 = Texture::invalid(Arc::clone(&hub_b), &d1);
    assert!(t1.raw_dx12().is_none());
    assert_eq!(
        (t1.width(), t1.height(), t1.depth_or_array_layers()),
        (16, 8, 1)
    );
    assert_eq!((t1.mip_level_count(), t1.sample_count()), (1, 1));
    assert_eq!(t1.dimension(), TextureDimension::D2);
    assert_eq!(t1.format(), TextureFormat::Rgba8Unorm);
    assert_eq!(
        t1.usage(),
        TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST
    );
    assert!(!t1.set_next_copy_subrects(&[[0, 0, 4, 4]]));
    assert_eq!(t1, t2);
    assert_ne!(t1, t3);
    assert_ne!(t1, t4);

    let v1 = t1.create_view(&TextureViewDescriptor::default());
    let v2 = t4.create_view(&TextureViewDescriptor::default());
    assert!(v1.raw.is_none() && v2.raw.is_none());
    assert_eq!(v1.texture(), &t1);
    assert_eq!(v2.texture(), &t4);
    assert_eq!(v1, v2);
}

#[test]
fn counters_swapchain_tracking_equality_and_shared_pipeline_layouts() {
    let (device, _queue) = open_warp_device();
    let (device2, _queue2) = open_warp_device();
    let counts = || {
        (
            device.0.counters.buffers.load(Ordering::Relaxed),
            device.0.counters.textures.load(Ordering::Relaxed),
            device.0.counters.texture_views.load(Ordering::Relaxed),
        )
    };
    let base = counts();

    // Buffer counter parity, single-Arc clone (no error_hub clone), and retained inner lifetime.
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("counted_buf"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    assert_eq!(
        (buf.size(), buf.usage()),
        (64, BufferUsages::COPY_DST | BufferUsages::UNIFORM)
    );
    assert_eq!(counts(), (base.0 + 1, base.1, base.2));
    let hub_refs = Arc::strong_count(&device.0.error_hub);
    let buf_refs = Arc::strong_count(&buf.raw_dx12().expect("valid buffer").inner);
    let buf_clone = buf.clone();
    assert_eq!(Arc::strong_count(&device.0.error_hub), hub_refs);
    assert_eq!(
        Arc::strong_count(&buf.raw_dx12().expect("valid buffer").inner),
        buf_refs + 1
    );
    assert_eq!(buf, buf_clone);
    let retained_buf = buf.raw_dx12().expect("valid buffer").clone();
    drop((buf, buf_clone));
    assert_eq!(counts(), (base.0 + 1, base.1, base.2));
    drop(retained_buf);
    assert_eq!(counts(), base);

    // Texture and TextureView counter parity, 2-Arc view clone, and valid vs invalid equality.
    let valid_desc = tex_desc(8, 8, 1, 1);
    let tex = device.create_texture(&valid_desc);
    assert_eq!((tex.width(), tex.height()), (8, 8));
    assert_eq!(counts(), (base.0, base.1 + 1, base.2));
    let hub_refs = Arc::strong_count(&device.0.error_hub);
    let ctr_refs = Arc::strong_count(&device.0.counters);
    let tex_clone = tex.clone();
    assert_eq!(Arc::strong_count(&device.0.error_hub), hub_refs);
    assert_eq!(Arc::strong_count(&device.0.counters), ctr_refs);
    assert_eq!(tex, tex_clone);
    drop(tex_clone);

    let view1 = tex.create_view(&TextureViewDescriptor::default());
    let view2 = tex.create_view(&TextureViewDescriptor::default());
    assert_eq!(counts(), (base.0, base.1 + 1, base.2 + 2));
    assert_eq!(view1.texture(), &tex);
    assert_ne!(view1, view2);
    let raw_view1 = view1.raw.as_ref().expect("valid view");
    assert_eq!(
        (raw_view1.format, raw_view1.base_mip, raw_view1.mip_count),
        (TextureFormat::Rgba8Unorm, 0, 1)
    );
    let tex_refs = Arc::strong_count(&tex.raw_dx12().expect("valid tex").inner);
    let view_refs = Arc::strong_count(&raw_view1.inner);
    let view1_clone = view1.clone();
    assert_eq!(
        Arc::strong_count(&tex.raw_dx12().expect("valid tex").inner),
        tex_refs + 1
    );
    assert_eq!(Arc::strong_count(&raw_view1.inner), view_refs + 1);
    assert_eq!(view1, view1_clone);

    // Error-scope-invalid handles leave counters unchanged and match prior PartialEq rules.
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_buf_a = device.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::MAX,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_buf_b = device.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::MAX,
        usage: BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let scope = device2.push_error_scope(ErrorFilter::Validation);
    let inv_buf_other = device2.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::MAX,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let live_buf_a = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 64,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let live_buf_b = device.create_buffer(&BufferDescriptor {
        label: None,
        size: 64,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(inv_buf_a.raw_dx12().is_none());
    assert_eq!(inv_buf_a, inv_buf_b);
    assert_ne!(inv_buf_a, inv_buf_other);
    assert_ne!(live_buf_a, live_buf_b);
    assert_ne!(live_buf_a, inv_buf_a);
    drop((live_buf_a, live_buf_b));

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_tex = device.create_texture(&tex_desc(0, 4, 1, 1));
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(inv_tex.raw_dx12().is_none());
    assert_ne!(tex, inv_tex);

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_view_valid_tex = tex.create_view(&TextureViewDescriptor {
        base_mip_level: 9,
        ..Default::default()
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let inv_view_invalid_tex = inv_tex.create_view(&TextureViewDescriptor::default());
    assert!(inv_view_valid_tex.raw.is_none() && inv_view_invalid_tex.raw.is_none());
    assert_eq!(inv_view_valid_tex, inv_view_invalid_tex);
    assert_ne!(view1, inv_view_valid_tex);
    assert_eq!(counts(), (base.0, base.1 + 1, base.2 + 2));

    drop((
        inv_buf_a,
        inv_buf_b,
        inv_buf_other,
        inv_view_valid_tex,
        inv_view_invalid_tex,
        inv_tex,
    ));
    drop((tex, view1, view2));
    assert_eq!(counts(), (base.0, base.1 + 1, base.2 + 1));
    drop(view1_clone);
    assert_eq!(counts(), base);

    // Swapchain-style `track_live: false` on a shared `Dx12Texture` leaves `textures` unchanged,
    // still tracks views and reports view errors, and reuses `hub`/`counters` on re-acquire.
    let raw_swap = device
        .0
        .create_texture(&valid_desc)
        .expect("create swapchain-like texture");
    let backing = raw_swap.clone();
    assert_eq!(Arc::strong_count(&backing.inner), 2);
    let swap_tex = Texture::valid(raw_swap, &device.0.error_hub, &device.0.counters, false);
    assert_eq!(counts(), base);
    let swap_view = swap_tex.create_view(&TextureViewDescriptor::default());
    assert!(swap_view.raw.is_some());
    assert_eq!(counts(), (base.0, base.1, base.2 + 1));
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let bad_swap_view = swap_tex.create_view(&TextureViewDescriptor {
        base_mip_level: 9,
        ..Default::default()
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(bad_swap_view.raw.is_none());
    drop((bad_swap_view, swap_view));
    assert_eq!(counts(), base);

    let hub_refs = Arc::strong_count(&device.0.error_hub);
    let ctr_refs = Arc::strong_count(&device.0.counters);
    let swap_tex_2 = Texture::valid(
        backing.clone(),
        &device.0.error_hub,
        &device.0.counters,
        false,
    );
    assert_eq!(swap_tex, swap_tex_2);
    assert_eq!(Arc::strong_count(&device.0.error_hub), hub_refs);
    assert_eq!(Arc::strong_count(&device.0.counters), ctr_refs);
    drop((swap_tex, swap_tex_2, backing));
    assert_eq!(counts(), base);

    // Shared `Arc<[Option<BindGroupLayout>]>` across PipelineLayout / RenderPipeline / ComputePipeline.
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[],
    });
    let pl = device.create_pipeline_layout(&PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pl_clone = pl.clone();
    assert!(Arc::ptr_eq(&pl.layouts, &pl_clone.layouts));
    let bad_shader = ShaderModule { raw: None };
    let scope = device.push_error_scope(ErrorFilter::Validation);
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
        multisample: MultisampleState::default(),
        fragment: None,
        multiview_mask: None,
        cache: None,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(rp.raw().is_none());
    assert!(Arc::ptr_eq(&pl.layouts, &rp.0.layouts));
    assert_eq!(rp.get_bind_group_layout(0), bgl);
    assert_ne!(rp.get_bind_group_layout(1), bgl);

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let cp = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: Some(&pl),
        module: &bad_shader,
        entry_point: None,
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert!(cp.raw().is_none());
    assert!(Arc::ptr_eq(&pl.layouts, &cp.0.layouts));
    assert_eq!(cp.get_bind_group_layout(0), bgl);
    assert_ne!(cp.get_bind_group_layout(1), bgl);
    let cp_clone = cp.clone();
    assert!(Arc::ptr_eq(&cp.0, &cp_clone.0));
    assert_eq!(cp, cp_clone);

    let scope = device.push_error_scope(ErrorFilter::Validation);
    let cp_none = device.create_compute_pipeline(&ComputePipelineDescriptor {
        label: None,
        layout: None,
        module: &bad_shader,
        entry_point: None,
        compilation_options: PipelineCompilationOptions::default(),
        cache: None,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    assert_eq!(cp, cp_none);
}
