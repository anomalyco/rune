use core::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use crate::error_hub::ErrorHub;
use crate::types::{
    BindGroupLayoutEntry, BindingType, BufferBindingType, BufferDescriptor, BufferUsages,
    DeviceDescriptor, ErrorFilter, Extent3d, InstanceDescriptor, MultisampleState,
    PipelineCompilationOptions, PrimitiveState, RequestAdapterOptions, ShaderStages,
    TextureDimension, TextureFormat, TextureSampleType, TextureUsages, TextureViewDescriptor,
    TextureViewDimension,
};

use super::super::upload::Dx12TextureView;
use super::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindingResource, Buffer,
    ComputePipeline, ComputePipelineDescriptor, Device, Instance, PipelineLayout,
    PipelineLayoutDescriptor, Queue, RenderPipeline, RenderPipelineDescriptor, ShaderModule,
    Texture, TextureDescriptor, TextureView, VertexState,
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
    assert_send_sync::<super::QueueWriteBufferView<'static>>();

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

    // Weak hub pointers stay distinct/equal after the owning ErrorHubs drop (no strong cycle).
    let weak_a = Arc::downgrade(&hub_a);
    let weak_b = Arc::downgrade(&hub_b);
    drop((hub_a, hub_b));
    assert!(weak_a.upgrade().is_none() && weak_b.upgrade().is_none());
    assert_eq!(b1, b2);
    assert_ne!(b1, b4);
    assert_eq!(t1, t2);
    assert_ne!(t1, t4);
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
    let hub_strong = Arc::strong_count(&device.0.error_hub);
    let hub_weak = Arc::weak_count(&device.0.error_hub);
    let buf_refs = Arc::strong_count(&buf.raw_dx12().expect("valid buffer").inner);
    let buf_clone = buf.clone();
    assert_eq!(Arc::strong_count(&device.0.error_hub), hub_strong);
    assert_eq!(Arc::weak_count(&device.0.error_hub), hub_weak);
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
    let hub_strong = Arc::strong_count(&device.0.error_hub);
    let hub_weak = Arc::weak_count(&device.0.error_hub);
    let ctr_refs = Arc::strong_count(&device.0.counters);
    let tex_clone = tex.clone();
    assert_eq!(Arc::strong_count(&device.0.error_hub), hub_strong);
    assert_eq!(Arc::weak_count(&device.0.error_hub), hub_weak);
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
    // A mismatched device (e.g. racing Surface::configure) must be rejected without poisoning OnceLocks.
    assert!(
        Texture::try_valid(
            raw_swap.clone(),
            &device2.0.heaps,
            &device2.0.error_hub,
            &device2.0.counters,
            false,
        )
        .is_none()
    );
    assert!(backing.hub.get().is_none() && backing.counters.get().is_none());
    let swap_tex = Texture::try_valid(
        raw_swap,
        &device.0.heaps,
        &device.0.error_hub,
        &device.0.counters,
        false,
    )
    .expect("matching device attaches swapchain texture");
    assert!(Arc::ptr_eq(
        &backing
            .hub
            .get()
            .and_then(Weak::upgrade)
            .expect("cached hub"),
        &device.0.error_hub,
    ));
    assert!(Arc::ptr_eq(
        backing.counters.get().expect("cached counters"),
        &device.0.counters
    ));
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

    let hub_weak = Arc::weak_count(&device.0.error_hub);
    let ctr_refs = Arc::strong_count(&device.0.counters);
    let swap_tex_2 = Texture::try_valid(
        backing.clone(),
        &device.0.heaps,
        &device.0.error_hub,
        &device.0.counters,
        false,
    )
    .expect("re-acquire on matching device");
    assert_eq!(swap_tex, swap_tex_2);
    assert_eq!(Arc::weak_count(&device.0.error_hub), hub_weak);
    assert_eq!(Arc::strong_count(&device.0.counters), ctr_refs);
    assert!(
        Texture::try_valid(
            backing.clone(),
            &device2.0.heaps,
            &device2.0.error_hub,
            &device2.0.counters,
            false,
        )
        .is_none()
    );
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

#[test]
fn error_hub_callback_capturing_bind_group_does_not_leak() {
    let (device, queue) = open_warp_device();
    let buf = device.create_buffer(&BufferDescriptor {
        label: Some("cycle_buf"),
        size: 256,
        usage: BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    let tex = device.create_texture(&tex_desc(4, 4, 1, 1));
    let view = tex.create_view(&TextureViewDescriptor::default());
    let bgl = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Buffer {
                    ty: BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            BindGroupLayoutEntry {
                binding: 1,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let bg = device.create_bind_group(&BindGroupDescriptor {
        label: None,
        layout: &bgl,
        entries: &[
            BindGroupEntry {
                binding: 0,
                resource: buf.as_entire_binding(),
            },
            BindGroupEntry {
                binding: 1,
                resource: BindingResource::TextureView(&view),
            },
        ],
    });
    assert!(bg.raw.is_some());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_buf = device.create_buffer(&BufferDescriptor {
        label: None,
        size: u64::MAX,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    assert!(rune_core::task::block_on(scope.pop()).is_some());
    let scope = device.push_error_scope(ErrorFilter::Validation);
    let inv_tex = device.create_texture(&tex_desc(0, 4, 1, 1));
    assert!(rune_core::task::block_on(scope.pop()).is_some());

    let weak_hub = Arc::downgrade(&device.0.error_hub);
    let weak_buf = Arc::downgrade(&buf.raw_dx12().expect("valid buffer").inner);
    let weak_tex = Arc::downgrade(&tex.raw_dx12().expect("valid texture").inner);
    let counters = Arc::clone(&device.0.counters);
    device.on_uncaptured_error(Arc::new(move |_| {
        let _ = (&bg, &inv_buf, &inv_tex);
    }));
    drop((bgl, view, tex, buf));
    drop((queue, device));

    assert!(
        weak_hub.upgrade().is_none(),
        "ErrorHub callback must not form a cycle"
    );
    assert!(
        weak_buf.upgrade().is_none(),
        "captured BindGroup buffer must drop with ErrorHub"
    );
    assert!(
        weak_tex.upgrade().is_none(),
        "captured BindGroup texture must drop with ErrorHub"
    );
    assert_eq!(counters.buffers.load(Ordering::Relaxed), 0);
    assert_eq!(counters.textures.load(Ordering::Relaxed), 0);
    assert_eq!(counters.texture_views.load(Ordering::Relaxed), 0);
    assert_eq!(counters.bind_groups.load(Ordering::Relaxed), 0);
}

#[test]
fn shader_module_static_dxbc_borrows_and_compares_by_slice_identity() {
    static A: [u8; 32] = *b"DXBC\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x01";
    static B: [u8; 32] = *b"DXBC\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x02";
    let a1 = ShaderModule { raw: Some(super::resources::ShaderBacking::StaticDxbc(&A)) };
    let a2 = ShaderModule { raw: Some(super::resources::ShaderBacking::StaticDxbc(&A)) };
    let b = ShaderModule { raw: Some(super::resources::ShaderBacking::StaticDxbc(&B)) };
    let owned = ShaderModule::from_module(
        super::super::shader::Dx12ShaderModule::from_dxbc(Some("a"), &A).expect("valid dxbc"),
    );
    let invalid = ShaderModule { raw: None };

    assert_eq!(a1, a1.clone());
    assert_eq!(a1, a2);
    assert_ne!(a1, b);
    assert_ne!(a1, owned);
    assert_ne!(a1, invalid);
    assert_eq!(invalid, ShaderModule { raw: None });
    assert!(format!("{a1:?}").contains("valid: true"));
    assert!(format!("{invalid:?}").contains("valid: false"));
    assert!(matches!(
        a1.raw.as_ref().map(super::resources::ShaderBacking::as_shader_ref),
        Some(super::super::shader::Dx12ShaderRef::StaticDxbc(bytes))
            if bytes.as_ptr() == A.as_ptr() && bytes.len() == A.len()
    ));
}


#[test]
fn write_buffer_with_staging_bounds_ordering_and_multi_view() {
    use core::sync::atomic::AtomicBool;
    use crate::types::{BufferSize, CommandEncoderDescriptor, MapMode, PollType};

    let sz = |n: u64| match BufferSize::new(n) {
        Some(v) => v,
        None => panic!("expected non-zero BufferSize"),
    };
    let (device, queue) = open_warp_device();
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
    let invalid = Buffer::invalid(Arc::clone(&device.0.error_hub), 16, BufferUsages::COPY_DST);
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

    // Two overlapping views lease disjoint staging slices and commit in drop order.
    let before = device.0.sync.upload_ring.stats().total_uploads;
    let Some(mut v1) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v1"); };
    let Some(mut v2) = queue.write_buffer_with(&buf, 0, sz(16)) else { panic!("v2"); };
    assert_ne!(v1.as_ptr(), v2.as_ptr());
    v1.fill(0x11);
    v2.fill(0x22);
    assert_eq!(device.0.sync.upload_ring.stats().total_uploads, before + 2);
    drop(v2);
    queue.write_buffer(&buf, 4, &[0x33; 4]);
    assert_ne!(queue.submit(core::iter::empty()).index, 0);
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    let before_v1_drop = device.0.sync.upload_ring.stats().total_uploads;
    drop(v1);
    assert_eq!(device.0.sync.upload_ring.stats().total_uploads, before_v1_drop);
    assert_eq!(read_span(&buf, 0, 16), [0x11; 16]);

    // Partial write preserves surrounding bytes.
    let Some(mut partial) = queue.write_buffer_with(&buf, 4, sz(8)) else { panic!("partial"); };
    partial.fill(0x44);
    drop(partial);
    let got = read_span(&buf, 0, 16);
    assert_eq!((&got[0..4], &got[4..12], &got[12..16]), (&[0x11; 4][..], &[0x44; 8][..], &[0x11; 4][..]));

    // Oversized write (> 1 MiB half-slab threshold) uses a dedicated committed upload buffer.
    let big_len = 1024 * 1024 + 4;
    let big = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_big"),
        size: big_len,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let Some(mut bv) = queue.write_buffer_with(&big, 0, sz(big_len)) else { panic!("big"); };
    bv.fill(0x5A);
    bv[0..4].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
    bv[big_len as usize - 4..].copy_from_slice(&[0xCA, 0xFE, 0xBA, 0xBE]);
    drop(bv);
    assert_eq!(read_span(&big, 0, 4), [0xDE, 0xAD, 0xBE, 0xEF]);
    assert_eq!(read_span(&big, big_len - 4, 4), [0xCA, 0xFE, 0xBA, 0xBE]);

    // Repeated oversized writes to an UPLOAD-heap buffer without submit reclaim transient slabs.
    let up_buf = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_up"),
        size: big_len,
        usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    assert_ne!(queue.submit(core::iter::empty()).index, 0);
    assert!(device.poll(PollType::wait_indefinitely()).is_ok());
    let base_active = device.0.sync.upload_ring.stats().active_slabs;
    for tag in [0xA1u8, 0xB2, 0xC3, 0xD4] {
        let Some(mut uv) = queue.write_buffer_with(&up_buf, 0, sz(big_len)) else { panic!("uv"); };
        uv.fill(tag);
        drop(uv);
        assert_eq!(device.0.sync.upload_ring.stats().active_slabs, base_active);
    }
    assert_eq!(read_span(&up_buf, 0, 4), [0xD4; 4]);
    assert_eq!(read_span(&up_buf, big_len - 4, 4), [0xD4; 4]);

    // Buffer from a dropped sibling device reports Validation without marking this device lost.
    let (other_dev, other_q) = open_warp_device();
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

    // Destroying the target buffer rejects both held-view drop and subsequent creation.
    let doomed = device.create_buffer(&BufferDescriptor {
        label: Some("wbw_doomed"),
        size: 16,
        usage: BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let Some(mut held) = queue.write_buffer_with(&doomed, 0, sz(16)) else { panic!("held"); };
    held.fill(0x55);
    doomed.destroy();
    let s = device.push_error_scope(ErrorFilter::Validation);
    drop(held);
    assert!(rune_core::task::block_on(s.pop()).is_some());
    let s = device.push_error_scope(ErrorFilter::Validation);
    assert!(queue.write_buffer_with(&doomed, 0, sz(16)).is_none());
    assert!(rune_core::task::block_on(s.pop()).is_some());

    // Destroyed device returns None without prematurely flipping is_lost before poll.
    device.destroy();
    assert!(queue.write_buffer_with(&buf, 0, sz(4)).is_none());
    assert!(!device.is_lost());
}
