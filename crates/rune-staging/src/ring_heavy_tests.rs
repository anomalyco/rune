use super::*;

#[test]
fn heavy_state_machine_transitions_and_limits() {
    let small = ACTIVE_SMALL_FLUSH_BYTES;
    let large = ACTIVE_SMALL_FLUSH_BYTES + 4;
    let over = KEEP_BYTES + 1;
    let last = HEAVY_IDLE_FLUSHES - 1;

    assert_eq!(HEAVY_KEEP_CHUNKS, 16);
    assert_eq!(HEAVY_KEEP_BYTES, 16 << 20);
    assert_eq!(HEAVY_IDLE_FLUSHES, 120);

    let heavy = State::Heavy { light_flushes: 0 };
    assert_eq!(heavy.keep_bytes(), HEAVY_KEEP_BYTES);
    assert_eq!(heavy.keep_chunks(), HEAVY_KEEP_CHUNKS);
    assert_eq!(heavy.keep_chunk_max(), KEEP_CHUNK_MAX);
    assert!(heavy.is_heavy());
    assert!(!heavy.prefer_smallest());

    let cases = [
        // Entering Heavy requires both uploaded_bytes > 512 KiB and normal_live_bytes > KEEP_BYTES.
        (State::Burst, Event::Flush { uploaded_bytes: large, normal_live_bytes: KEEP_BYTES }, State::Burst, None),
        (State::Burst, Event::Flush { uploaded_bytes: small, normal_live_bytes: over }, State::QuietCounting { small_flushes: 1 }, None),
        (State::Burst, Event::Flush { uploaded_bytes: large, normal_live_bytes: over }, State::Heavy { light_flushes: 0 }, None),
        (State::QuietCounting { small_flushes: 10 }, Event::Flush { uploaded_bytes: large, normal_live_bytes: over }, State::Heavy { light_flushes: 0 }, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: large, normal_live_bytes: over }, State::Heavy { light_flushes: 0 }, None),
        // LargeWrite must not downgrade Heavy back to Burst while staging a burst.
        (State::Heavy { light_flushes: 7 }, Event::LargeWrite, State::Heavy { light_flushes: 7 }, None),
        // Another heavy flush resets the idle counter.
        (State::Heavy { light_flushes: last }, Event::Flush { uploaded_bytes: large, normal_live_bytes: over }, State::Heavy { light_flushes: 0 }, None),
        // Lighter flushes (including > 512 KiB with live <= KEEP_BYTES) count toward HEAVY_IDLE_FLUSHES.
        (State::Heavy { light_flushes: 0 }, Event::Flush { uploaded_bytes: large, normal_live_bytes: KEEP_BYTES }, State::Heavy { light_flushes: 1 }, None),
        (State::Heavy { light_flushes: 1 }, Event::Flush { uploaded_bytes: 0, normal_live_bytes: 0 }, State::Heavy { light_flushes: 2 }, None),
        (State::Heavy { light_flushes: last }, Event::Flush { uploaded_bytes: small, normal_live_bytes: small }, State::Burst, Some(Effect::TrimToBurst)),
        // Soft and full trims immediately drop to SmallActive and invalidate > IDLE_KEEP_BYTES.
        (State::Heavy { light_flushes: 3 }, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        (State::Heavy { light_flushes: 3 }, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
    ];
    for (start, event, want_state, want_effect) in cases {
        let mut st = start;
        let got = step(&mut st, event);
        assert_eq!((st, got), (want_state, want_effect), "from {start:?} on {event:?}");
    }
}

#[test]
fn heavy_insert_free_enforces_16_mib_and_16_chunk_caps() {
    let Some((device, _queue)) = crate::tests::gpu() else { return };
    let heavy = State::Heavy { light_flushes: 0 };

    // Byte cap: eight 2 MiB chunks fit (16 MiB); a 9th is retired.
    let mut free = Vec::new();
    let mut retired = Vec::new();
    for _ in 0..8 {
        insert_free(&mut free, Chunk::dummy(&device, 2 << 20), heavy, &mut retired);
    }
    assert!(retired.is_empty());
    assert_eq!(free.len(), 8);
    assert_eq!(free.iter().map(|c| c.buffer.size()).sum::<u64>(), HEAVY_KEEP_BYTES);

    insert_free(&mut free, Chunk::dummy(&device, 2 << 20), heavy, &mut retired);
    assert_eq!(retired.len(), 1);
    assert_eq!(free.len(), 8);
    assert_eq!(free.iter().map(|c| c.buffer.size()).sum::<u64>(), HEAVY_KEEP_BYTES);

    // Chunk-count cap: sixteen 512 KiB chunks fit (8 MiB); a 17th is retired.
    free.clear();
    retired.clear();
    for _ in 0..HEAVY_KEEP_CHUNKS {
        insert_free(&mut free, Chunk::dummy(&device, 512 << 10), heavy, &mut retired);
    }
    assert!(retired.is_empty());
    assert_eq!(free.len(), HEAVY_KEEP_CHUNKS);

    insert_free(&mut free, Chunk::dummy(&device, 512 << 10), heavy, &mut retired);
    assert_eq!(retired.len(), 1);
    assert_eq!(free.len(), HEAVY_KEEP_CHUNKS);
}

/// Recurring multi-image bursts (> 2 MiB of normal chunks per frame) reuse their mapped chunks in
/// `State::Heavy` with zero reallocations, trim back to `KEEP_BYTES` after `HEAVY_IDLE_FLUSHES`
/// lighter (including empty) flushes, and drop immediately on `trim_oversized()` / `trim()`.
#[test]
fn recurring_image_bursts_reuse_in_heavy_and_trim_back_to_burst_and_idle() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging heavy burst buf"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let poster = vec![0x55u8; 1 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Upload 4 x 1 MiB normal chunks in one burst (4 MiB > KEEP_BYTES).
    let run_burst = || {
        for _ in 0..4 {
            st.write_buffer(&buf, 0, &poster);
        }
        crate::tests::flush_and_wait(&device, &queue, &st);
    };
    run_burst();
    assert_eq!(st.lock().normal, State::Heavy { light_flushes: 0 });
    assert_eq!(crate::tests::kept_normal_bytes(&st), 4 << 20);
    let warm_chunks = st.stats().chunks;
    assert_eq!(warm_chunks, 4);

    // Subsequent 4 x 1 MiB bursts (with a few empty frames in between) allocate zero new chunks.
    for _ in 0..5 {
        for _ in 0..3 {
            let mut enc = device.create_command_encoder(&Default::default());
            st.flush(&mut enc);
            queue.submit([enc.finish()]);
        }
        run_burst();
    }
    assert_eq!(st.stats().chunks, warm_chunks, "recurring 4 MiB bursts must reuse pooled chunks");
    assert_eq!(st.lock().normal, State::Heavy { light_flushes: 0 });

    // 119 empty flushes keep Heavy resident; the 120th returns to Burst and trims to KEEP_BYTES.
    for i in 1..HEAVY_IDLE_FLUSHES {
        let mut enc = device.create_command_encoder(&Default::default());
        st.flush(&mut enc);
        queue.submit([enc.finish()]);
        assert_eq!(st.lock().normal, State::Heavy { light_flushes: i });
    }
    assert_eq!(crate::tests::kept_normal_bytes(&st), 4 << 20);
    let mut enc = device.create_command_encoder(&Default::default());
    st.flush(&mut enc);
    queue.submit([enc.finish()]);
    assert_eq!(st.lock().normal, State::Burst);
    assert!(crate::tests::kept_normal_bytes(&st) <= KEEP_BYTES);
    assert!(!st.shared.atomics.heavy_active.load(std::sync::atomic::Ordering::Acquire));

    // Re-enter Heavy via a pipelined burst (in-flight + active > KEEP_BYTES), then soft-trim.
    let mut e1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &poster);
    st.write_buffer(&buf, 0, &poster);
    st.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &poster);
    st.flush(&mut e2);
    assert_eq!(st.lock().normal, State::Heavy { light_flushes: 0 });
    queue.submit([e1.finish(), e2.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(st.shared.atomics.counters.normal_in_flight_bytes.load(std::sync::atomic::Ordering::Relaxed), 0);

    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert!(!st.shared.atomics.heavy_active.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0);
    assert_eq!(st.residency().allocated_bytes, 0);
}

/// Oversized (> `KEEP_CHUNK_MAX`) in-flight chunks must not count toward `normal_live_bytes` or
/// promote the normal ring into `State::Heavy`.
#[test]
fn oversized_in_flight_does_not_trigger_heavy_normal_ring() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging oversized not heavy buf"),
        size: 4 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4m = vec![0x44u8; 4 << 20];
    let s1m = vec![0x11u8; 1 << 20];
    let st = crate::Staging::new(&device, &queue);

    let mut e_over = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s4m);
    st.flush(&mut e_over);
    assert_eq!(st.shared.atomics.counters.normal_in_flight_bytes.load(std::sync::atomic::Ordering::Relaxed), 0);

    let mut e_norm = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut e_norm);
    assert_eq!(st.lock().normal, State::Burst, "oversized chunk must not push normal ring to Heavy");

    queue.submit([e_over.finish(), e_norm.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(st.shared.atomics.counters.normal_in_flight_bytes.load(std::sync::atomic::Ordering::Relaxed), 0);
}
