#[cfg(not(target_arch = "wasm32"))]
use super::*;

#[cfg(not(target_arch = "wasm32"))]
fn test_timestamp_device_and_queue() -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && adapter.features().contains(rune_gpu::Features::TIMESTAMP_QUERY)
        && let Ok(pair) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            required_features: rune_gpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            required_features: rune_gpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        }))
        .ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn harvest_signals_only_harvests_mapping_and_advances_metal_without_polling() {
    let Some((device, queue)) = test_timestamp_device_and_queue() else {
        return;
    };
    let mut ring = GpuTimestampRing::try_new(&device, &queue).expect("timestamp ring");
    ring.period_ns = 1_000.0;
    ring.deferred_resolve = false;

    // 1. Pre-populate slot 0 staging with [begin=10, end=260] ticks (250 us at 1000 ns/tick)
    //    and complete its async map once so SIGNAL_MAP_OK is already landed.
    let mut bytes = [0u8; 16];
    bytes[0..8].copy_from_slice(&10u64.to_le_bytes());
    bytes[8..16].copy_from_slice(&260u64.to_le_bytes());
    queue.write_buffer(&ring.slots[0].staging, 0, &bytes);
    assert!(ring.arm_frame(42, false));
    queue.submit([]);
    ring.on_submitted(&queue);
    assert_eq!(ring.slots[0].phase, SlotPhase::Mapping { frame_seq: 42 });
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("poll staging map");
    assert_eq!(
        read_signal(&ring.slots[0].signal, ring.slots[0].generation),
        SIGNAL_MAP_OK
    );

    let mut poll_calls = 0usize;
    let completed = ring
        .poll_completed_with(
            &device,
            &queue,
            false,
            TimerPollMode::HarvestSignalsOnly,
            &mut |_| {
                poll_calls += 1;
                true
            },
        )
        .expect("harvest mapping");
    assert_eq!(
        poll_calls, 0,
        "HarvestSignalsOnly must never invoke device.poll"
    );
    assert_eq!(ring.slots[0].phase, SlotPhase::Idle);
    assert_eq!(completed.len(), 1);
    assert_eq!(
        completed.iter().next(),
        Some(GpuTimestampSample {
            frame_seq: 42,
            gpu_us: 250,
        })
    );

    // 2. Pre-signaled Metal AwaitingGpu slot advances to Mapping (Step 1 ResolveAndMap)
    //    under HarvestSignalsOnly without invoking device.poll.
    ring.deferred_resolve = true;
    assert!(ring.arm_frame(99, false));
    let target = device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("gpu-timer-slot1-target"),
        size: rune_gpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: rune_gpu::TextureFormat::Rgba8Unorm,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    let writes = ring.active_writes();
    assert_eq!(
        writes.as_ref().map(|w| (w.beginning_of_pass_write_index, w.end_of_pass_write_index)),
        Some((Some(2), Some(3))),
    );
    {
        let _pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            label: Some("gpu-timer-slot1-write"),
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::BLACK),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: writes,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    queue.submit([encoder.finish()]);
    ring.on_submitted(&queue);
    assert_eq!(
        ring.slots[1].phase,
        SlotPhase::AwaitingGpu { frame_seq: 99 }
    );
    let generation = ring.slots[1].generation;
    ring.slots[1]
        .signal
        .fetch_max(pack_signal(generation, SIGNAL_GPU_DONE), Ordering::AcqRel);

    let metal_step = ring
        .poll_completed_with(
            &device,
            &queue,
            false,
            TimerPollMode::HarvestSignalsOnly,
            &mut |_| {
                poll_calls += 1;
                true
            },
        )
        .expect("advance metal deferred resolve");
    assert_eq!(
        poll_calls, 0,
        "HarvestSignalsOnly must advance pre-signaled AwaitingGpu without device.poll"
    );
    assert!(metal_step.is_empty());
    assert_eq!(ring.slots[1].phase, SlotPhase::Mapping { frame_seq: 99 });

    // 3. PollDevice invokes device.poll once when work is in flight and propagates loss.
    let _polled = ring
        .poll_completed_with(
            &device,
            &queue,
            false,
            TimerPollMode::PollDevice,
            &mut |_| {
                poll_calls += 1;
                true
            },
        )
        .expect("poll device ok");
    assert_eq!(poll_calls, 1);

    assert!(ring.arm_frame(100, false));
    ring.on_submitted(&queue);
    let lost = ring.poll_completed_with(
        &device,
        &queue,
        false,
        TimerPollMode::PollDevice,
        &mut |_| false,
    );
    assert!(lost.is_err());
    assert_eq!(step_slot(&mut ring.slots[2].phase, SlotEvent::Reset), None);

    // Drain slot 1's pending resolve/map cleanly before dropping the ring (slot 2 stays Idle
    // so harvesting slot 1 never submits an unwritten 4..6 resolve right before drop).
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("drain pending map");
    assert!(
        ring.poll_completed(&device, &queue, false, TimerPollMode::HarvestSignalsOnly)
            .is_ok()
    );
    assert_eq!(ring.slots[1].phase, SlotPhase::Idle);
    assert_eq!(ring.slots[2].phase, SlotPhase::Idle);
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("drain before drop");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn has_idle_slot_tracks_ring_occupancy_through_saturation() {
    let Some((device, queue)) = test_timestamp_device_and_queue() else {
        return;
    };
    let mut ring = GpuTimestampRing::try_new(&device, &queue).expect("timestamp ring");
    ring.deferred_resolve = true;
    assert!(ring.has_idle_slot());

    for idx in 0..GPU_TIMER_SLOTS {
        assert!(ring.has_idle_slot());
        assert!(ring.arm_frame(10 + idx as u64, false));
        ring.on_submitted(&queue);
    }
    assert!(
        !ring.has_idle_slot(),
        "all 4 slots occupied must report has_idle_slot() == false"
    );
    assert!(
        !ring.arm_frame(999, false),
        "saturated ring must reject new frame arm"
    );

    assert_eq!(step_slot(&mut ring.slots[0].phase, SlotEvent::Reset), None);
    assert!(
        ring.has_idle_slot(),
        "freeing one slot must restore has_idle_slot() == true"
    );
    assert!(ring.arm_frame(1000, false));
}

#[cfg(not(target_arch = "wasm32"))]
fn test_device_with_features(
    required_features: rune_gpu::Features,
) -> Option<(rune_gpu::Device, rune_gpu::Queue)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && adapter.features().contains(required_features)
        && let Ok(pair) = rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            required_features,
            ..Default::default()
        }))
    {
        return Some(pair);
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        descriptor.backend_options.noop.features = Some(required_features);
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()),
        )
        .ok()?;
        rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            required_features,
            ..Default::default()
        }))
        .ok()
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn encoder_bracketed_gpu_timer_suppresses_nested_pass_writes_and_unwritten_pass_timer_returns_false() {
    let ts_only = rune_gpu::Features::TIMESTAMP_QUERY;
    let ts_enc = ts_only | rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS;

    if let Some((device, queue)) = test_device_with_features(ts_only) {
        let mut renderer = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
        let mut encoder = device.create_command_encoder(&Default::default());
        if !device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY_INSIDE_ENCODERS) {
            assert!(
                !renderer.begin_gpu_timer_encoder(&device, &queue, 1, &mut encoder),
                "encoder-bracketed timer must require TIMESTAMP_QUERY_INSIDE_ENCODERS",
            );
        }
        assert!(renderer.begin_gpu_timer(&device, &queue, 2, false));
        assert!(renderer.claim_active_gpu_timestamp_writes().is_some());
        assert!(
            !renderer.resolve_gpu_timer(&mut encoder),
            "unwritten pass-level timer must abort and return false",
        );
        let ring = renderer.gpu_timer.as_deref().expect("timestamp ring");
        assert_eq!(ring.active_slot, None);
        assert_eq!(ring.slots[0].phase, SlotPhase::Idle);
    }

    let Some((device, queue)) = test_device_with_features(ts_enc) else {
        return;
    };
    let mut renderer = Renderer::new(&device, rune_gpu::TextureFormat::Rgba8Unorm);
    let mut encoder = device.create_command_encoder(&Default::default());
    assert!(renderer.begin_gpu_timer_encoder(&device, &queue, 10, &mut encoder));
    {
        let ring = renderer.gpu_timer.as_deref_mut().expect("timestamp ring");
        assert!(ring.encoder_bracketed);
        assert!(ring.active_writes().is_none());
        assert!(ring.active_continuation_end_writes().is_none());
        ring.defer_end_to_post_pass = true;
        assert!(ring.active_post_pass_end_writes().is_none());
        ring.defer_end_to_post_pass = false;
    }
    renderer.frame_draw_counters.mark_timestamps_written();
    assert!(renderer.claim_active_gpu_timestamp_writes().is_none());
    assert!(renderer.active_gpu_post_pass_end_writes().is_none());

    assert!(renderer.resolve_gpu_timer(&mut encoder));
    let ring = renderer.gpu_timer.as_deref_mut().expect("timestamp ring");
    assert!(!ring.encoder_bracketed);
    assert!(!renderer.frame_draw_counters.timestamps_written());
    assert_eq!(ring.slots[0].phase, SlotPhase::Recorded { frame_seq: 10 });

    ring.encoder_bracketed = true;
    ring.abort_active();
    assert!(!ring.encoder_bracketed);

    ring.encoder_bracketed = true;
    assert!(ring.arm_frame(11, false));
    assert!(!ring.encoder_bracketed);
    ring.abort_active();

    ring.encoder_bracketed = true;
    ring.on_submitted(&queue);
    assert!(!ring.encoder_bracketed);
}
