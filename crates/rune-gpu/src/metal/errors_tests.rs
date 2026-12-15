//! Calls this backend doesn't implement fail as wgpu errors do, naming the call.

use std::sync::{Arc, Mutex};

use super::bench::{clear, gpu};

fn target(device: &wgpu::Device) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1,
        dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC, view_formats: &[],
    })
}

fn indirect_args(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: wgpu::BufferUsages::INDIRECT, mapped_at_creation: false })
}

/// Clears `texture`, calls `unsupported` in the pass, and submits.
fn draw(device: &wgpu::Device, queue: &wgpu::Queue, texture: &wgpu::Texture, unsupported: impl FnOnce(&mut wgpu::RenderPass<'_>)) {
    let view = texture.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    unsupported(&mut clear(&mut encoder, &view));
    queue.submit([encoder.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}

#[test]
fn an_unsupported_command_goes_to_the_error_scope_and_is_skipped() {
    let (device, queue) = gpu();
    let (texture, args) = (target(&device), indirect_args(&device));
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    draw(&device, &queue, &texture, |pass| pass.multi_draw_indirect_count(&args, 0, &args, 0, 1));
    let error = rune_core::task::block_on(scope.pop()).expect("multi_draw_indirect_count is an error");
    let message = error.to_string();
    assert!(message.contains("indirect count draws") && message.contains("GpuBackend::Wgpu"), "names the call and the way back: {message}");
    // The queue keeps working after the skipped call.
    draw(&device, &queue, &texture, |_| {});
}

#[test]
fn the_uncaptured_error_handler_hears_unsupported_calls_and_shader_errors() {
    let (device, queue) = gpu();
    let heard = Arc::new(Mutex::new(Vec::new()));
    device.on_uncaptured_error(Arc::new({ let heard = Arc::clone(&heard); move |e: wgpu::Error| heard.lock().unwrap().push(e.to_string()) }));
    let (texture, args) = (target(&device), indirect_args(&device));
    draw(&device, &queue, &texture, |pass| pass.multi_draw_indirect_count(&args, 0, &args, 0, 1));
    let _broken = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("broken"), source: wgpu::ShaderSource::Wgsl("fn (".into()) });
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 2, "{heard:?}");
    assert!(heard[0].contains("indirect count draws"), "{}", heard[0]);
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn a_pipeline_past_max_color_targets_is_an_invalid_pipeline_that_draws_nothing() {
    let (device, queue) = gpu();
    let max = device.limits().max_color_attachments as usize;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(r#"
        @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
            return vec4<f32>(vec2<f32>(f32(i & 1u), f32(i >> 1u)) * 4.0 - 1.0, 0.0, 1.0);
        }
        @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
    "#.into()) });
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let targets = vec![Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::Rgba8Unorm)); max + 1];
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("too many targets"), layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &targets }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(), multiview_mask: None, cache: None,
    });
    let error = rune_core::task::block_on(scope.pop()).expect("exceeding max_color_attachments is an error");
    assert!(error.to_string().contains(&format!("more than {max} color targets")), "{error}");
    let texture = target(&device);
    draw(&device, &queue, &texture, |pass| { pass.set_pipeline(&pipeline); pass.draw(0..3, 0..1); });
    let out = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 1024, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(texture.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &out,
        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None } }, texture.size());
    queue.submit([encoder.finish()]);
    out.slice(..).map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(out.slice(..).get_mapped_range().unwrap()[..4], [0, 0, 51, 102], "only the clear: the invalid pipeline drew nothing");
}

#[test]
fn with_no_scope_or_handler_an_unsupported_call_panics_naming_it() {
    let (device, queue) = gpu();
    let (texture, args) = (target(&device), indirect_args(&device));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        draw(&device, &queue, &texture, |pass| pass.multi_draw_indirect_count(&args, 0, &args, 0, 1));
    }));
    let payload = panicked.expect_err("wgpu's default handler panics");
    let message = payload.downcast_ref::<String>().cloned().unwrap_or_default();
    assert!(message.contains("indirect count draws"), "{message}");
}

/// Too many colour targets (and too many pass attachments, unsupported vertex formats, and
/// unmapped texture formats) are validation errors, as wgpu reports them: an Internal scope around
/// a Validation one doesn't take them.
#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn too_many_color_targets_go_to_the_validation_scope_not_an_internal_one() {
    let (device, queue) = gpu();
    let max = device.limits().max_color_attachments as usize;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl(r#"
        @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }
        @fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
    "#.into()) });
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let targets = vec![Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::Rgba8Unorm)); max + 1];
    let _pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("too many targets"), layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(),
            targets: &targets }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(), multiview_mask: None, cache: None,
    });
    assert!(matches!(rune_core::task::block_on(validation.pop()), Some(wgpu::Error::Validation { .. })), "a validation error");
    assert!(rune_core::task::block_on(internal.pop()).is_none(), "not an internal one");

    // Render pass past max_color_attachments reports Validation instead of panicking.
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&Default::default());
    let empty_attachments: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> = vec![None; max + 1];
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("too many attachments"),
            color_attachments: &empty_attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.draw(0..3, 0..1);
    }
    let err = rune_core::task::block_on(scope.pop()).expect("too many pass attachments is a validation error");
    assert!(err.to_string().contains(&format!("more than {max} color attachments")), "{err}");
    queue.submit([enc.finish()]);

    // Unsupported vertex format (Float64) and unmapped target format (NV12) report Validation, not Internal.
    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let attrs = [wgpu::VertexAttribute { format: wgpu::VertexFormat::Float64, offset: 0, shader_location: 0 }];
    let _bad_vf = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("float64 vertex"), layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout { array_stride: 8, step_mode: wgpu::VertexStepMode::Vertex, attributes: &attrs })],
        },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::Rgba8Unorm))],
        }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
    });
    assert!(rune_core::task::block_on(validation.pop()).is_some_and(|e| e.to_string().contains("Float64")));
    assert!(rune_core::task::block_on(internal.pop()).is_none());

    let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _bad_tf = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("nv12 target"), layout: None,
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState::from(wgpu::TextureFormat::NV12))],
        }),
        primitive: Default::default(), depth_stencil: None, multisample: Default::default(), multiview_mask: None, cache: None,
    });
    assert!(rune_core::task::block_on(validation.pop()).is_some_and(|e| e.to_string().contains("NV12")));
    assert!(rune_core::task::block_on(internal.pop()).is_none());
}
fn shared(device: &wgpu::Device) -> Arc<super::Shared> {
    device.as_custom::<super::MetalDevice>().unwrap().shared.clone()
}

fn recording(device: &wgpu::Device) -> usize {
    shared(device).recording.load(std::sync::atomic::Ordering::Acquire)
}

fn watch_loss(device: &wgpu::Device) -> Arc<Mutex<Vec<String>>> {
    let sh = shared(device);
    let lost = Arc::new(Mutex::new(Vec::new()));
    let out = Arc::clone(&lost);
    device.set_device_lost_callback(move |_, msg| {
        // Re-acquiring `Shared::state` inside the callback catches any lock re-entrancy deadlock.
        let _last = sh.state.lock().last;
        out.lock().unwrap().push(msg);
    });
    lost
}

#[cfg(feature = "metal-wgsl-compiler")]
#[test]
fn failed_buffer_allocation_reports_oom_and_propagates_invalid_handle() {
    use super::device::fault;
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let sh = shared(&device);
    let before = sh.buffers.load(std::sync::atomic::Ordering::Relaxed);

    sh.set_faults(fault::BUFFER);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let bad = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("oom buf"),
        size: 64,
        usage: B::COPY_SRC | B::COPY_DST | B::VERTEX | B::INDEX | B::STORAGE | B::INDIRECT | B::MAP_READ,
        mapped_at_creation: false,
    });
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert_eq!(sh.buffers.load(std::sync::atomic::Ordering::Relaxed), before, "failed buffer must not bump live count");

    // Mapping fails immediately with BufferAsyncError.
    let mapped = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&mapped);
    bad.slice(..).map_async(wgpu::MapMode::Read, move |r| *slot.lock().unwrap() = Some(r.is_ok()));
    assert_eq!(*mapped.lock().unwrap(), Some(false));

    // Direct get_mapped_range reports Validation inside a scope instead of panicking.
    let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let view = bad.slice(0..16).get_mapped_range().unwrap();
    assert!(view.is_empty());
    drop(view);
    bad.unmap();
    assert!(matches!(rune_core::task::block_on(val.pop()), Some(wgpu::Error::Validation { .. })));

    // Queue writes, encoder copies/clears, bind groups, vertex/index/indirect binds all skip cleanly.
    let good = device.create_buffer(&wgpu::BufferDescriptor {
        label: None, size: 64, usage: B::COPY_SRC | B::COPY_DST, mapped_at_creation: false,
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::COMPUTE | wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        }],
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: None, layout: &bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: bad.as_entire_binding() }],
    });
    let cs_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: None,
        source: wgpu::ShaderSource::Wgsl("@group(0) @binding(0) var<storage, read> buf: array<u32>; @compute @workgroup_size(1) fn main() { let _x = buf[0]; }".into()),
    });
    let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(&bgl)], immediate_size: 0 });
    let cp = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: None, layout: Some(&pl), module: &cs_mod, entry_point: Some("main"), compilation_options: Default::default(), cache: None,
    });

    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    queue.write_buffer(&bad, 0, &[1, 2, 3, 4]);
    let tex = target(&device);
    let tv = tex.create_view(&Default::default());
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&bad, 0, &good, 0, 16);
    enc.copy_buffer_to_buffer(&good, 0, &bad, 0, 16);
    enc.clear_buffer(&bad, 0, Some(16));
    {
        let mut rp = clear(&mut enc, &tv);
        rp.set_vertex_buffer(0, bad.slice(..));
        rp.set_index_buffer(bad.slice(..), wgpu::IndexFormat::Uint16);
        rp.draw(0..3, 0..1);
        rp.draw_indexed(0..3, 0, 0..1);
    }
    {
        let mut cpass = enc.begin_compute_pass(&Default::default());
        cpass.set_pipeline(&cp);
        cpass.set_bind_group(0, &bg, &[]);
        cpass.dispatch_workgroups(1, 1, 1);
        cpass.dispatch_workgroups_indirect(&bad, 0);
    }
    queue.submit([enc.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert!(rune_core::task::block_on(scope.pop()).is_none(), "invalid buffer propagation must not emit spurious errors");
    assert!(lost.lock().unwrap().is_empty(), "device stays healthy after buffer OOM");
}

#[test]
fn spare_ring_and_staging_buffer_oom_do_not_panic() {
    use super::device::fault;
    use super::resource::MetalBuffer;
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let sh = shared(&device);
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ring"), size: 16, usage: B::COPY_SRC | B::COPY_DST, mapped_at_creation: false,
    });
    let metal = buf.as_custom::<MetalBuffer>().unwrap();
    let _busy = metal.raw().unwrap();

    // Direct write_ahead returns false when spare allocation returns nil.
    sh.set_faults(fault::BUFFER);
    assert!(!metal.store.write_ahead(&sh, 0, &[1, 2, 3, 4], || true));
    assert_eq!(metal.store.swaps().1, 0);

    // Queue::write_buffer with both spare and staging OOM reports OutOfMemory without pinning.
    sh.set_faults(fault::BUFFER | fault::BUFFER_BYTES);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    queue.write_buffer(&buf, 0, &[5, 6, 7, 8]);
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(!metal.store.pinned(), "failed staging must not pin buffer");

    // Queue::write_texture staged upload OOM reports OutOfMemory cleanly.
    let priv_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("priv"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    sh.set_faults(fault::BUFFER_BYTES);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    queue.write_texture(
        priv_tex.as_image_copy(),
        &[0u8; 64],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
        priv_tex.size(),
    );
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(lost.lock().unwrap().is_empty());
}

#[test]
fn failed_texture_view_and_sampler_allocations_report_and_propagate() {
    use super::device::fault;
    use wgpu::TextureUsages as U;
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let sh = shared(&device);
    let before = sh.textures.load(std::sync::atomic::Ordering::Relaxed);

    sh.set_faults(fault::TEXTURE);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let bad_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("oom tex"),
        size: wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: U::RENDER_ATTACHMENT | U::COPY_SRC | U::COPY_DST | U::TEXTURE_BINDING,
        view_formats: &[],
    });
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert_eq!(sh.textures.load(std::sync::atomic::Ordering::Relaxed), before);

    // Invalid texture creates an invalid view silently and skips passes/copies without panicking.
    let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let bad_view = bad_tex.create_view(&Default::default());
    queue.write_texture(
        bad_tex.as_image_copy(),
        &[0u8; 256],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(32), rows_per_image: None },
        bad_tex.size(),
    );
    let good_tex = target(&device);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_texture(bad_tex.as_image_copy(), good_tex.as_image_copy(), good_tex.size());
    drop(clear(&mut enc, &bad_view));
    queue.submit([enc.finish()]);
    assert!(rune_core::task::block_on(val.pop()).is_none());

    // Undeclared view format nil -> Validation; same-format partial view nil -> OutOfMemory; OOB -> Validation.
    let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
    sh.set_faults(fault::TEXTURE_VIEW);
    let _undeclared = good_tex.create_view(&wgpu::TextureViewDescriptor {
        format: Some(wgpu::TextureFormat::Rgba8UnormSrgb),
        ..Default::default()
    });
    assert!(matches!(rune_core::task::block_on(val.pop()), Some(wgpu::Error::Validation { .. })));

    let mip_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
        mip_level_count: 2, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm, usage: U::TEXTURE_BINDING, view_formats: &[],
    });
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    sh.set_faults(fault::TEXTURE_VIEW);
    let _mip_view = mip_tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: 1, mip_level_count: Some(1), ..Default::default() });
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));

    let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let _oob_view = good_tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: 4, ..Default::default() });
    assert!(matches!(rune_core::task::block_on(val.pop()), Some(wgpu::Error::Validation { .. })));

    // Sampler OOM reports OutOfMemory cleanly.
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    sh.set_faults(fault::SAMPLER);
    let _bad_sampler = device.create_sampler(&Default::default());
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(lost.lock().unwrap().is_empty());
}

#[test]
fn query_set_failures_report_into_error_scopes() {
    use super::device::fault;
    assert_eq!(super::query::counter_error_filter(0), wgpu::ErrorFilter::OutOfMemory);
    assert_eq!(super::query::counter_error_filter(1), wgpu::ErrorFilter::Validation);
    assert_eq!(super::query::counter_error_filter(2), wgpu::ErrorFilter::Internal);

    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let sh = shared(&device);
    let desc = wgpu::QuerySetDescriptor { label: Some("ts"), ty: wgpu::QueryType::Timestamp, count: 4 };

    sh.set_faults(fault::COUNTER_SETS);
    let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let bad = device.create_query_set(&desc);
    assert!(matches!(rune_core::task::block_on(val.pop()), Some(wgpu::Error::Validation { .. })));

    // Using the invalid query set in passes and resolve skips without panicking.
    let dst = device.create_buffer(&wgpu::BufferDescriptor {
        label: None, size: 512, usage: wgpu::BufferUsages::QUERY_RESOLVE, mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    drop(enc.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: None,
        timestamp_writes: Some(wgpu::ComputePassTimestampWrites {
            query_set: &bad, beginning_of_pass_write_index: Some(0), end_of_pass_write_index: Some(1),
        }),
    }));
    enc.resolve_query_set(&bad, 0..2, &dst, 0);
    queue.submit([enc.finish()]);

    if super::query::supported(&sh.device) {
        sh.set_faults(fault::COUNTER_BUFFER_OOM);
        let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let oom_set = device.create_query_set(&desc);
        assert!(!oom_set.as_custom::<super::query::QuerySet>().unwrap().raw.is_valid());
        assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));

        sh.set_faults(fault::COUNTER_BUFFER_INVALID);
        let val = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let bad_set = device.create_query_set(&desc);
        assert!(!bad_set.as_custom::<super::query::QuerySet>().unwrap().raw.is_valid());
        assert!(matches!(rune_core::task::block_on(val.pop()), Some(wgpu::Error::Validation { .. })));
    }
    assert!(lost.lock().unwrap().is_empty());
}

#[test]
fn zeros_and_default_depth_stencil_oom_retry_after_transient_failure() {
    use super::device::fault;
    let (device, _queue) = gpu();
    let sh = shared(&device);

    // Transient Zeros OOM reports OutOfMemory and drops the unzeroed texture, then retries.
    sh.set_faults(fault::ZEROS);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    let desc = wgpu::TextureDescriptor {
        label: Some("eager"),
        size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    };
    let failed = device.create_texture(&desc);
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(!failed.as_custom::<super::resource::MetalTexture>().unwrap().raw.is_valid());
    let ok = device.create_texture(&desc);
    assert!(ok.as_custom::<super::resource::MetalTexture>().unwrap().raw.is_valid());

    // Transient default_depth_stencil OOM reports OutOfMemory, then succeeds on retry.
    sh.set_faults(fault::DEPTH_STENCIL);
    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    assert!(sh.default_depth_stencil().is_none());
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(sh.default_depth_stencil().is_some());
}

#[test]
fn nil_command_buffer_and_internal_encoders_lose_device_without_leaking_recording() {
    use super::device::fault;
    use wgpu::BufferUsages as B;

    // 1. Rec::cb nil
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let a = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_SRC, mapped_at_creation: false });
    let b = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_DST, mapped_at_creation: false });
    shared(&device).set_faults(fault::COMMAND_BUFFER);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&a, 0, &b, 0, 16);
    assert_eq!(recording(&device), 0, "recording balanced after nil command buffer");
    assert_eq!(lost.lock().unwrap().len(), 1);
    queue.submit([enc.finish()]);

    // 2. Rec::blit nil (after cb already incremented recording)
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let a = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_SRC, mapped_at_creation: false });
    let b = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_DST, mapped_at_creation: false });
    shared(&device).set_faults(fault::BLIT_ENCODER);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_buffer_to_buffer(&a, 0, &b, 0, 16);
    assert_eq!(recording(&device), 0, "recording balanced after nil blit encoder");
    assert_eq!(lost.lock().unwrap().len(), 1);
    queue.submit([enc.finish()]);

    // 3. Shared::upload nil blit encoder (no state lock deadlock in lost callback)
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let priv_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST, view_formats: &[],
    });
    queue.submit([]);
    shared(&device).set_faults(fault::BLIT_ENCODER);
    queue.write_texture(
        priv_tex.as_image_copy(),
        &[0u8; 64],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
        priv_tex.size(),
    );
    assert_eq!(lost.lock().unwrap().len(), 1);

    // 4. Shared::clear_subresources nil clear encoder
    let (device, _queue) = gpu();
    let lost = watch_loss(&device);
    shared(&device).set_faults(fault::CLEAR_ENCODER);
    let _ds = device.create_texture(&wgpu::TextureDescriptor {
        label: None, size: wgpu::Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth24PlusStencil8, usage: wgpu::TextureUsages::RENDER_ATTACHMENT, view_formats: &[],
    });
    assert_eq!(lost.lock().unwrap().len(), 1);

    // 5. clear_on_encoder nil clear encoder balances recording
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let lazy_rt = target(&device);
    let dst = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 1024, usage: B::COPY_DST, mapped_at_creation: false });
    shared(&device).set_faults(fault::CLEAR_ENCODER);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        lazy_rt.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &dst,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None },
        },
        lazy_rt.size(),
    );
    assert_eq!(recording(&device), 0);
    assert_eq!(lost.lock().unwrap().len(), 1);
    queue.submit([enc.finish()]);
}

#[test]
fn nil_pass_encoders_check_error_scopes_before_losing_device() {
    use super::device::fault;

    // With active scope: captured, device NOT lost.
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let tex = target(&device);
    let view = tex.create_view(&Default::default());
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    shared(&device).set_faults(fault::RENDER_ENCODER);
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let mut rp = clear(&mut enc, &view);
        rp.draw(0..3, 0..1);
    }
    assert!(matches!(rune_core::task::block_on(scope.pop()), Some(wgpu::Error::Validation { .. })));
    assert!(lost.lock().unwrap().is_empty());

    let oom = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
    shared(&device).set_faults(fault::COMPUTE_ENCODER);
    {
        let mut cp = enc.begin_compute_pass(&Default::default());
        cp.dispatch_workgroups(1, 1, 1);
    }
    assert!(matches!(rune_core::task::block_on(oom.pop()), Some(wgpu::Error::OutOfMemory { .. })));
    assert!(lost.lock().unwrap().is_empty());
    queue.submit([enc.finish()]);
    assert_eq!(recording(&device), 0);

    // Without active scope: marks device lost and balances recording.
    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    let tex = target(&device);
    let view = tex.create_view(&Default::default());
    shared(&device).set_faults(fault::RENDER_ENCODER);
    let mut enc = device.create_command_encoder(&Default::default());
    drop(clear(&mut enc, &view));
    assert_eq!(recording(&device), 0);
    assert_eq!(lost.lock().unwrap().len(), 1);
    queue.submit([enc.finish()]);

    let (device, queue) = gpu();
    let lost = watch_loss(&device);
    shared(&device).set_faults(fault::COMPUTE_ENCODER);
    let mut enc = device.create_command_encoder(&Default::default());
    drop(enc.begin_compute_pass(&Default::default()));
    assert_eq!(recording(&device), 0);
    assert_eq!(lost.lock().unwrap().len(), 1);
    queue.submit([enc.finish()]);
}

#[test]
fn validation_and_unsupported_sites_honor_error_scopes() {
    use wgpu::BufferUsages as B;
    let (device, queue) = gpu();

    // 1. Queue::write_buffer validation errors go to Validation scope.
    let no_dst = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_SRC, mapped_at_creation: false });
    let dst = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::COPY_DST, mapped_at_creation: false });
    for (buf, off, data, expected) in [
        (&no_dst, 0u64, &[0u8; 4][..], "Usage"),
        (&dst, 2, &[0u8; 4], "UnalignedBuffer"),
        (&dst, 0, &[0u8; 3], "UnalignedBuffer"),
        (&dst, 16, &[0u8; 4], "OutOfBounds"),
        (&dst, u64::MAX - 3, &[0u8; 4], "OutOfBounds"),
    ] {
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        queue.write_buffer(buf, off, data);
        let err = rune_core::task::block_on(scope.pop()).expect("expected validation error");
        assert!(err.to_string().contains(expected), "{err}");
    }

    // 2. Queue::write_texture invalid write goes to Validation scope.
    let tex = target(&device);
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    queue.write_texture(
        tex.as_image_copy(),
        &[0u8; 64],
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: None },
        tex.size(),
    );
    assert!(rune_core::task::block_on(scope.pop()).is_some_and(|e| e.to_string().contains("Usage")));

    // 3. CommandEncoder::refuse goes to Validation scope and skips without losing encoder.
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut enc = device.create_command_encoder(&Default::default());
    enc.clear_buffer(&no_dst, 0, Some(4));
    assert!(rune_core::task::block_on(scope.pop()).is_some_and(|e| e.to_string().contains("clear_buffer")));
    queue.submit([enc.finish()]);

    // 4. LayoutRaw::group on a failed pipeline reports Validation and yields an invalid layout.
    let broken_mod = {
        let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let m = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: None, source: wgpu::ShaderSource::Wgsl("fn (".into()) });
        drop(rune_core::task::block_on(s.pop()));
        m
    };
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let bad_cp = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("bad cp"), layout: None, module: &broken_mod, entry_point: Some("main"), compilation_options: Default::default(), cache: None,
    });
    drop(rune_core::task::block_on(s.pop()));
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let bad_bgl = bad_cp.get_bind_group_layout(0);
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("no bind group 0")));
    let _bad_bg = device.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &bad_bgl, entries: &[] });

    // 5. MetalPass::set_vertex_buffer slot >= 8 routes through unsupported_call!.
    let vb = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: 16, usage: B::VERTEX, mapped_at_creation: false });
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    draw(&device, &queue, &tex, |pass| pass.set_vertex_buffer(8, vb.slice(..)));
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("vertex buffer slot 8")));

    #[cfg(feature = "metal-wgsl-compiler")]
    {
        // 6a. derive::layout with texture_external without Features::EXTERNAL_TEXTURE reports Validation (not Internal).
        let ext_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ext"),
            source: wgpu::ShaderSource::Wgsl(
                "@group(0) @binding(0) var ext_tex: texture_external; @compute @workgroup_size(1) fn main() { let _d = textureDimensions(ext_tex); }".into(),
            ),
        });
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _ext_pipe = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("ext pipe"), layout: None, module: &ext_mod, entry_point: Some("main"), compilation_options: Default::default(), cache: None,
        });
        assert!(rune_core::task::block_on(validation.pop()).is_some_and(|e| e.to_string().contains("external textures")));
        assert!(rune_core::task::block_on(internal.pop()).is_none());

        // 6b. derive::layout unsupported precompiled library reports Validation (not Internal).
        // SAFETY: empty metallib yields an unloaded library module without reading out of bounds.
        #[allow(unsafe_code)]
        let pre = unsafe {
            device.create_shader_module_passthrough(wgpu::ShaderModuleDescriptorPassthrough {
                label: Some("pre"),
                metallib: Some(std::borrow::Cow::Borrowed(&[])),
                ..Default::default()
            })
        };
        let internal = device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let _p = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("pre pipe"), layout: None, module: &pre, entry_point: Some("main"), compilation_options: Default::default(), cache: None,
        });
        assert!(rune_core::task::block_on(validation.pop()).is_some_and(|e| e.to_string().contains("precompiled library")));
        assert!(rune_core::task::block_on(internal.pop()).is_none());
    }

    // 7. MetalSurface::configure unsupported color space reports Validation.
    let layer = objc2_quartz_core::CAMetalLayer::new();
    let ptr = objc2::rc::Retained::as_ptr(&layer).cast_mut().cast();
    // SAFETY: `layer` is a live CAMetalLayer that outlives `surface`.
    #[allow(unsafe_code)]
    let surface = unsafe { crate::create_metal_surface_from_layer(&super::instance(), ptr) }.unwrap();
    let s = device.push_error_scope(wgpu::ErrorFilter::Validation);
    surface.configure(&device, &wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 16,
        height: 16,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: wgpu::SurfaceColorSpace::Bt2100Pq,
    });
    assert!(rune_core::task::block_on(s.pop()).is_some_and(|e| e.to_string().contains("surface color space")));
    drop(surface);
}
