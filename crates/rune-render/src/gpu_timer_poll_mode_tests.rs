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

    // Drain any pending map callback cleanly before dropping the ring.
    device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("drain pending map");
    assert!(
        ring.poll_completed(&device, &queue, false, TimerPollMode::HarvestSignalsOnly)
            .is_ok()
    );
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
