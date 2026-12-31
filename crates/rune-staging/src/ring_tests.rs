use super::*;

#[test]
fn normal_ring_state_machine_transition_table() {
    let small = ACTIVE_SMALL_FLUSH_BYTES;
    let large = ACTIVE_SMALL_FLUSH_BYTES + 4;
    let last = ACTIVE_SMALL_FLUSHES - 1;
    let cases = [
        // Burst
        (State::Burst, Event::Flush { uploaded_bytes: 0, normal_live_bytes: 0 }, State::QuietCounting { small_flushes: 1 }, None),
        (State::Burst, Event::Flush { uploaded_bytes: small, normal_live_bytes: small }, State::QuietCounting { small_flushes: 1 }, None),
        (State::Burst, Event::Flush { uploaded_bytes: large, normal_live_bytes: large }, State::Burst, None),
        (State::Burst, Event::LargeWrite, State::Burst, None),
        (State::Burst, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        (State::Burst, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        // QuietCounting
        (State::QuietCounting { small_flushes: 1 }, Event::Flush { uploaded_bytes: small, normal_live_bytes: small }, State::QuietCounting { small_flushes: 2 }, None),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: small, normal_live_bytes: small }, State::SmallActive, Some(Effect::TrimToSmallActive)),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: large, normal_live_bytes: large }, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::LargeWrite, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        (State::QuietCounting { small_flushes: last }, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        // SmallActive
        (State::SmallActive, Event::Flush { uploaded_bytes: 0, normal_live_bytes: 0 }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: small, normal_live_bytes: small }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: large, normal_live_bytes: large }, State::Burst, None),
        (State::SmallActive, Event::LargeWrite, State::Burst, None),
        (State::SmallActive, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
        (State::SmallActive, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateAboveIdle)),
    ];
    for (start, event, want_state, want_effect) in cases {
        let mut st = start;
        let got = step(&mut st, event);
        assert_eq!((st, got), (want_state, want_effect), "from {start:?} on {event:?}");
    }
}

#[test]
fn normal_ring_state_limits_and_predicates() {
    assert_eq!(ACTIVE_SMALL_FLUSHES, 600);
    assert_eq!(ACTIVE_SMALL_FLUSH_BYTES, 512 << 10);
    assert_eq!(ACTIVE_SMALL_KEEP_BYTES, 3 * (512 << 10));
    assert_eq!(SMALL_ACTIVE_CHUNK_MAX, 512 << 10);
    assert_eq!(crate::IDLE_KEEP_CHUNKS, 1);
    assert_eq!(IDLE_KEEP_BYTES, CHUNK);
    assert_eq!(State::Burst.keep_bytes(), KEEP_BYTES);
    assert_eq!(State::Burst.keep_chunk_max(), KEEP_CHUNK_MAX);
    assert!(!State::Burst.prefer_smallest());
    assert_eq!(State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 }.keep_bytes(), KEEP_BYTES);
    assert_eq!(State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 }.keep_chunk_max(), KEEP_CHUNK_MAX);
    assert!(!State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 }.prefer_smallest());
    assert_eq!(State::SmallActive.keep_bytes(), ACTIVE_SMALL_KEEP_BYTES);
    assert_eq!(State::SmallActive.keep_chunk_max(), SMALL_ACTIVE_CHUNK_MAX);
    assert!(State::SmallActive.prefer_smallest());
}

/// Stepping the pure normal-ring state machine across all 600 consecutive small flushes keeps
/// burst headroom resident through flushes 12, 41, 165, and 599, trimming only on flush 600.
#[test]
fn small_flush_hysteresis_requires_full_600_consecutive_flushes() {
    let mut state = State::Burst;
    for flush in 1..ACTIVE_SMALL_FLUSHES {
        let effect = step(&mut state, Event::Flush { uploaded_bytes: ACTIVE_SMALL_FLUSH_BYTES, normal_live_bytes: ACTIVE_SMALL_FLUSH_BYTES });
        assert_eq!(effect, None, "flush {flush} must not trim early");
        assert_eq!(state, State::QuietCounting { small_flushes: flush });
    }
    let effect = step(&mut state, Event::Flush { uploaded_bytes: ACTIVE_SMALL_FLUSH_BYTES, normal_live_bytes: ACTIVE_SMALL_FLUSH_BYTES });
    assert_eq!(effect, Some(Effect::TrimToSmallActive));
    assert_eq!(state, State::SmallActive);
}

/// Active normal-ring hysteresis retains burst headroom past the old 12-flush cliff, resets on
/// `> 512 KiB`, tightens to `ACTIVE_SMALL_KEEP_BYTES` (1.5 MiB, `<= 512 KiB` per chunk) on the
/// `ACTIVE_SMALL_FLUSHES`-th (600th) consecutive `<= 512 KiB` flush, and keeps `IDLE_KEEP_BYTES`
/// (128 KiB) on `trim_oversized`.
#[test]
fn active_small_flushes_trim_normal_ring_after_hysteresis() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging active small trim buf"),
        size: 2 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let (s4k, s512k, s1m) = (vec![1u8; 4096], vec![3u8; 512 << 10], vec![4u8; 1 << 20]);
    let st = crate::Staging::new(&device, &queue);
    // Prime free with [128 KiB, 512 KiB, 1 MiB]; promoting >= 512 KiB consolidates out the
    // obsolete 128 KiB stepping-stone chunk so free converges to [512 KiB, 1 MiB] (1.5 MiB).
    let encs: Vec<_> = [&s4k, &s512k, &s1m].into_iter().map(|data| {
        let mut enc = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, data);
        st.flush(&mut enc);
        enc.finish()
    }).collect();
    queue.submit(encs);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let burst_bytes = (1 << 20) + (512 << 10);
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);

    let run = |data: &[u8]| {
        st.write_buffer(&buf, 0, data);
        crate::tests::flush_and_wait(&device, &queue, &st);
    };
    // 20 consecutive small flushes stay well inside the 600-flush hysteresis window (past the old
    // 12-flush thrash threshold), and an interleaved > 512 KiB flush resets the counter to `Burst`.
    for _ in 0..20 {
        run(&s4k);
    }
    assert_eq!(st.lock().normal, State::QuietCounting { small_flushes: 20 });
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);
    run(&s1m);
    assert_eq!(st.lock().normal, State::Burst, "interleaved > 512 KiB flush resets counter");
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);

    // Advance across the 599 -> 600 boundary: flush 599 keeps 1 MiB warm; flush 600 drops 1 MiB
    // while retaining the consolidated warm 512 KiB chunk (`512 KiB <= 1.5 MiB`).
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 2 };
    run(&s4k);
    assert_eq!(st.lock().normal, State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 });
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);
    run(&s4k);
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 512 << 10);

    let chunks_warm = st.stats().chunks;
    run(&s4k);
    run(&s512k);
    assert_eq!(st.stats().chunks, chunks_warm, "warm 512 KiB chunk reuses for 4 KiB and 512 KiB with 0 allocs");
    assert_eq!(st.lock().normal, State::SmallActive, "<= 512 KiB flushes stay in SmallActive");
    st.trim_oversized();
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "trim_oversized drops > IDLE_KEEP_BYTES (512 KiB)");
}

/// Periodic 4 Hz ticks at 165 Hz (~41 frames between ticks) with either `<= 512 KiB` or `1 MiB`
/// uploads never hit the staging ring trim cliff and allocate zero buffers in steady state.
#[test]
fn periodic_4hz_ticks_at_165hz_never_thrash_staging_ring() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging 4hz 165hz buf"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let (s4k, s512k, s1m) = (vec![0x11u8; 4096], vec![0x55u8; 512 << 10], vec![0x66u8; 1 << 20]);

    // 1. In `SmallActive`, periodic 512 KiB ticks every 41 frames stay resident with 0 reallocs.
    let st_small = crate::Staging::new(&device, &queue);
    st_small.trim_oversized();
    let mut e1 = device.create_command_encoder(&Default::default());
    st_small.write_buffer(&buf, 0, &s4k);
    st_small.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st_small.write_buffer(&buf, 0, &s512k);
    st_small.flush(&mut e2);
    queue.submit([e1.finish(), e2.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(st_small.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st_small), (512 << 10) + CHUNK);
    let warm_small = st_small.stats().chunks;
    for _ in 0..2 {
        for _ in 0..41 {
            st_small.write_buffer(&buf, 0, &s4k);
            crate::tests::flush_and_wait(&device, &queue, &st_small);
        }
        st_small.write_buffer(&buf, 0, &s512k);
        crate::tests::flush_and_wait(&device, &queue, &st_small);
    }
    assert_eq!(st_small.stats().chunks, warm_small, "4 Hz 512 KiB ticks at 165 Hz allocate 0 chunks");
    assert_eq!(st_small.lock().normal, State::SmallActive);

    // 2. Periodic 1 MiB bursts every 41 frames stay inside `ACTIVE_SMALL_FLUSHES` (600) with 0 reallocs.
    let st_burst = crate::Staging::new(&device, &queue);
    let mut b1 = device.create_command_encoder(&Default::default());
    st_burst.write_buffer(&buf, 0, &s4k);
    st_burst.flush(&mut b1);
    let mut b2 = device.create_command_encoder(&Default::default());
    st_burst.write_buffer(&buf, 0, &s1m);
    st_burst.flush(&mut b2);
    queue.submit([b1.finish(), b2.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    let warm_burst = st_burst.stats().chunks;
    for _ in 0..2 {
        for _ in 0..41 {
            st_burst.write_buffer(&buf, 0, &s4k);
            crate::tests::flush_and_wait(&device, &queue, &st_burst);
        }
        st_burst.write_buffer(&buf, 0, &s1m);
        crate::tests::flush_and_wait(&device, &queue, &st_burst);
    }
    assert_eq!(st_burst.stats().chunks, warm_burst, "4 Hz 1 MiB bursts at 165 Hz allocate 0 chunks");
    assert_eq!(crate::tests::kept_normal_bytes(&st_burst), (1 << 20) + CHUNK);
}

/// An intermittent 1 MiB upload every 5 flushes (4 small flushes in between) stays inside the
/// `ACTIVE_SMALL_FLUSHES` (600) hysteresis window and reuses its chunks with zero reallocations.
#[test]
fn intermittent_1mib_every_5_flushes_reuses_without_thrash() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging intermittent 1m"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![0x11u8; 4096];
    let s1m = vec![0x66u8; 1 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Prime one 1 MiB chunk + one 128 KiB companion chunk (1.125 MiB <= KEEP_BYTES).
    let mut enc_small = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s4k);
    st.flush(&mut enc_small);
    let mut enc_1m = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut enc_1m);
    queue.submit([enc_small.finish(), enc_1m.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(crate::tests::kept_normal_bytes(&st), (1 << 20) + CHUNK);

    let chunks_after_warm = st.stats().chunks;
    for _ in 0..4 {
        for _ in 0..4 {
            st.write_buffer(&buf, 0, &s4k);
            crate::tests::flush_and_wait(&device, &queue, &st);
        }
        st.write_buffer(&buf, 0, &s1m);
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(
        st.stats().chunks,
        chunks_after_warm,
        "intermittent 1 MiB every 5 flushes stays pooled with 0 reallocs",
    );
    assert_eq!(crate::tests::kept_normal_bytes(&st), (1 << 20) + CHUNK);
}

#[test]
fn active_small_flushes_drop_reused_2mib_chunk_and_preserve_lost_guard() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging active 2m drop buf"),
        size: 2 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![1u8; 4096];
    let s2m = vec![5u8; 2 << 20];

    // 1. Standalone 2 MiB chunk reused across 600 small flushes drops on the 600th without losing writes.
    let st = crate::Staging::new(&device, &queue);
    st.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st);
    for _ in 0..16 {
        st.write_buffer(&buf, 0, &s4k);
        crate::tests::flush_and_wait(&device, &queue, &st);
        assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);
    }
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 2 };
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "2 MiB chunk drops on 600th small flush");
    assert_eq!(st.lost(), 0);
    assert_eq!(st.residency().allocated_bytes, 0);
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK, "next small flush allocates 128 KiB chunk");

    // 2. Dropping the 600th small flush's encoder unsubmitted still increments `lost()` via LostGuard.
    let st_lost = crate::Staging::new(&device, &queue);
    st_lost.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st_lost);
    st_lost.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 };
    st_lost.write_buffer(&buf, 0, &s4k);
    let mut enc = device.create_command_encoder(&Default::default());
    st_lost.flush(&mut enc);
    drop(enc);
    assert_eq!(st_lost.lost(), 1, "dropped 600th small flush with non-recycled 2 MiB chunk increments lost()");
    assert_eq!(st_lost.residency().in_flight_bytes, 0);
}

/// Earlier in-flight burst chunks (2 MiB / 1 MiB) completing AFTER the ring entered `SmallActive`
/// drop inside their completion callback instead of parking in `returned` past `ACTIVE_SMALL_KEEP_BYTES`.
#[test]
fn late_burst_return_after_small_active_drops_immediately_without_parking_in_returned() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging late burst return buf"),
        size: 2 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![1u8; 4096];
    let s1m = vec![2u8; 1 << 20];
    let s2m = vec![3u8; 2 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Encode 2 MiB and 1 MiB burst uploads without submitting yet.
    let mut late_2m = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s2m);
    st.flush(&mut late_2m);
    let mut late_1m = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut late_1m);

    // Enter `SmallActive` via `ACTIVE_SMALL_FLUSHES` and leave one warm 128 KiB chunk in `free`.
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 };
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);

    // Submit and complete the stale burst encoders now that `SmallActive` is active.
    queue.submit([late_2m.finish(), late_1m.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();

    // Check residency BEFORE any `receive()` drain: late burst chunks must already be dropped.
    let res = st.residency();
    assert_eq!(st.lost(), 0, "dropped late burst chunks must not increment lost()");
    assert_eq!(res.in_flight_bytes, 0);
    assert_eq!(res.evictable_bytes, CHUNK, "evictable_bytes must stay at warm 128 KiB (<= 1.5 MiB)");
    assert!(
        st.shared.returned.is_empty(),
        "late burst chunks must drop inside callback instead of queuing in returned",
    );
}

/// In `SmallActive`, neither `trim_active_free` nor `insert_free` may retain chunks above
/// `SMALL_ACTIVE_CHUNK_MAX` (512 KiB) or let rejected burst/duplicate returns evict warm chunks,
/// while `insert_free` evicts larger chunks for smaller returns and lets active `<= 512 KiB`
/// chunks displace stale smaller chunks.
#[test]
fn small_active_preserves_warm_small_chunks_over_larger_active_and_late_returns() {
    let Some((device, _queue)) = crate::tests::gpu() else { return };

    // 1. `trim_active_free`: `free = [128 KiB]`, `active = [1 MiB]` -> keeps warm 128 KiB in
    //    `free` and marks the larger 1 MiB active chunk non-recyclable.
    let mut retired = Vec::new();
    let mut free = vec![Chunk::dummy(&device, CHUNK)];
    let mut active = vec![Chunk::dummy(&device, 1 << 20)];
    trim_active_free(&mut free, &mut active, ACTIVE_SMALL_KEEP_BYTES, SMALL_ACTIVE_CHUNK_MAX, &mut retired);
    assert!(retired.is_empty());
    assert_eq!(free.len(), 1);
    assert_eq!(free[0].buffer.size(), CHUNK, "warm 128 KiB chunk in free must survive");
    assert!(!active[0].recyclable, "larger 1 MiB active chunk must yield to warm 128 KiB chunk");

    // 2. `trim_active_free`: a 1 MiB chunk exceeds `SMALL_ACTIVE_CHUNK_MAX` (512 KiB) even
    //    though 1 MiB < `ACTIVE_SMALL_KEEP_BYTES`, so both `free` and `active` drop it.
    let mut free_1m = vec![Chunk::dummy(&device, 1 << 20)];
    let mut active_1m = vec![Chunk::dummy(&device, 1 << 20)];
    trim_active_free(&mut free_1m, &mut active_1m, ACTIVE_SMALL_KEEP_BYTES, SMALL_ACTIVE_CHUNK_MAX, &mut retired);
    assert!(free_1m.is_empty(), "1 MiB free chunk exceeds SMALL_ACTIVE_CHUNK_MAX");
    assert!(!active_1m[0].recyclable, "1 MiB active chunk exceeds SMALL_ACTIVE_CHUNK_MAX");
    assert_eq!(retired.len(), 1);
    retired.clear();

    // 3. `insert_free` in `SmallActive`: full `free = [256 KiB x 6]` (1.5 MiB) rejects `> 512 KiB`
    //    burst chunks (1 MiB, 2 MiB) and an identical 7th 256 KiB chunk without evicting warm
    //    256 KiB chunks, while an active 512 KiB chunk can displace stale smaller chunks and a
    //    returning 128 KiB chunk displaces a larger 512 KiB chunk once full at `3 × 512 KiB`.
    let mut full: Vec<_> = (0..6).map(|_| Chunk::dummy(&device, 256 << 10)).collect();
    insert_free(&mut full, Chunk::dummy(&device, 1 << 20), State::SmallActive, &mut retired);
    insert_free(&mut full, Chunk::dummy(&device, 2 << 20), State::SmallActive, &mut retired);
    insert_free(&mut full, Chunk::dummy(&device, 256 << 10), State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 3);
    assert_eq!(full.len(), 6, "rejected burst and duplicate returns must not evict warm 256 KiB chunks");
    assert!(full.iter().all(|c| c.buffer.size() == 256 << 10));
    retired.clear();
    insert_free(&mut full, Chunk::dummy(&device, 512 << 10), State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 5, "promoting to 512 KiB evicts 5 excess 256 KiB chunks, preserving 1 companion");
    assert_eq!(full.len(), 2);
    assert_eq!(full.iter().map(|c| c.buffer.size()).sum::<u64>(), (512 << 10) + (256 << 10));
    retired.clear();
    let mut triple_512: Vec<_> = (0..3).map(|_| Chunk::dummy(&device, 512 << 10)).collect();
    insert_free(&mut triple_512, Chunk::dummy(&device, CHUNK), State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].buffer.size(), 512 << 10, "smaller 128 KiB return evicts larger 512 KiB chunk");
    assert_eq!(triple_512.iter().map(|c| c.buffer.size()).sum::<u64>(), 2 * (512 << 10) + CHUNK);
}

/// 512-byte texture placement padding (`TEX_OFFSET_ALIGN`) between small `write_texture_rect`
/// uploads must not inflate the small-flush classifier past `ACTIVE_SMALL_FLUSH_BYTES` (512 KiB).
#[test]
fn texture_alignment_padding_does_not_falsely_reset_small_flush_counter() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging tex align hysteresis buf"),
        size: 2 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let tex = crate::tests::texture(&device, 64, 4);
    let one_row = vec![0x5Au8; 64 * 4]; // 256 B staged, 512 B stride via TEX_OFFSET_ALIGN
    let s2m = vec![0xAAu8; 2 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Prime a 2 MiB chunk in `Burst`.
    st.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);

    // 1200 x 256 B = 300 KiB staged (<= 512 KiB), but ~600 KiB of `chunk.used` (> 512 KiB) due to
    // 512-byte texture alignment gaps. Consecutive flushes must increment `QuietCounting` and
    // tighten to `SmallActive` on flush `ACTIVE_SMALL_FLUSHES` (600).
    let run_padded_flush = || {
        for _ in 0..1200 {
            st.write_texture_rect(&tex, 0, 0, 64, 1, &one_row);
        }
        crate::tests::flush_and_wait(&device, &queue, &st);
    };
    run_padded_flush();
    run_padded_flush();
    assert_eq!(st.lock().normal, State::QuietCounting { small_flushes: 2 });
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 1 };
    run_padded_flush();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(
        crate::tests::kept_normal_bytes(&st),
        0,
        "300 KiB staged texture rects with 512 B alignment gaps must still tighten and drop 2 MiB chunk",
    );
}

/// A startup `2 × 1 MiB` burst settles down to `SmallActive` (`<= 1.5 MiB`, `2 × 128 KiB` for
/// steady 38 KiB frames and `2 × 512 KiB` for steady 512 KiB frames) with zero per-frame
/// allocations, trims to `128 KiB` on idle `trim_oversized()`, and drops to `0` on full `trim()`.
#[test]
fn startup_1mib_burst_settles_to_small_active_and_128k_idle_trim() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging 1m settle buf"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s1m = vec![0xAAu8; 1 << 20];
    let s512k = vec![0x55u8; 512 << 10];
    let s38k = vec![0xBBu8; 38 << 10];
    let st = crate::Staging::new(&device, &queue);

    // Startup burst: two concurrent 1 MiB chunks (2 MiB total).
    let mut e1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut e2);
    queue.submit([e1.finish(), e2.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);
    assert_eq!(st.lock().normal, State::Burst);

    let run_pair = |data: &[u8]| {
        let mut a = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, data);
        st.flush(&mut a);
        let mut b = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, data);
        st.flush(&mut b);
        queue.submit([a.finish(), b.finish()]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    };

    // Crossing `ACTIVE_SMALL_FLUSHES` (600) consecutive 38 KiB flushes drops both 1 MiB burst chunks.
    assert_eq!(ACTIVE_SMALL_FLUSHES % 2, 0);
    run_pair(&s38k);
    assert_eq!(st.lock().normal, State::QuietCounting { small_flushes: 2 });
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 2 };
    run_pair(&s38k);
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.lost(), 0);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "both 1 MiB startup chunks must drop");

    // Steady double-buffered 38 KiB frames settle at 2 x 128 KiB = 256 KiB (<= 1.5 MiB) with 0 allocs.
    run_pair(&s38k);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 * CHUNK);
    assert!(st.residency().allocated_bytes <= ACTIVE_SMALL_KEEP_BYTES);
    let steady_chunks = st.stats().chunks;
    for _ in 0..4 {
        run_pair(&s38k);
    }
    assert_eq!(st.stats().chunks, steady_chunks, "double-buffered 38 KiB frames allocate 0 chunks");

    // Idle soft trim drops 2 x 128 KiB down to 1 x 128 KiB (IDLE_KEEP_BYTES) and stays in `SmallActive`.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);
    assert!(st.residency().allocated_bytes <= CHUNK);

    // Double-buffered 512 KiB frames displace the stale 128 KiB chunk and stay pooled at 1 MiB
    // (`2 × 512 KiB <= ACTIVE_SMALL_KEEP_BYTES`) in `SmallActive` with 0 reallocs once warmed,
    // then drop to 0 on idle `trim_oversized()`.
    run_pair(&s512k);
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 * SMALL_ACTIVE_CHUNK_MAX);
    let warm_512k = st.stats().chunks;
    for _ in 0..3 {
        run_pair(&s512k);
    }
    assert_eq!(st.stats().chunks, warm_512k, "double-buffered 512 KiB frames stay pooled in SmallActive");
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0);

    // Full idle trim drops to 0 and stays in `SmallActive`.
    st.trim();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.residency().allocated_bytes, 0);
}

/// `trim_oversized()` dispatches `Event::SoftTrim`, moving to `SmallActive` and invalidating all
/// in-flight `> IDLE_KEEP_BYTES` (`512 KiB` active and `1 MiB` burst) returns from both `Burst`
/// and `SmallActive`, while an in-flight `128 KiB` chunk still returns cleanly.
#[test]
fn trim_oversized_drops_in_flight_above_idle_and_stays_small_active() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging soft trim in-flight buf"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s1m = vec![0xBBu8; 1 << 20];
    let s512k = vec![0xAAu8; 512 << 10];
    let s4k = vec![0x11u8; 4096];
    let st = crate::Staging::new(&device, &queue);

    let mut late_128k = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s4k);
    st.flush(&mut late_128k);
    let mut late_512k = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s512k);
    st.flush(&mut late_512k);
    let mut late_1m = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut late_1m);
    assert_eq!(st.lock().normal, State::Burst);

    // Soft-trim while 128 KiB, 512 KiB, and 1 MiB chunks are in flight.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive, "trim_oversized must transition to SmallActive");

    queue.submit([late_128k.finish(), late_512k.finish(), late_1m.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();

    let res = st.residency();
    assert_eq!(st.lost(), 0, "invalidated in-flight chunks must not increment lost()");
    assert_eq!(res.in_flight_bytes, 0);
    assert_eq!(res.evictable_bytes, CHUNK, "512 KiB and 1 MiB drop in callback while 128 KiB returns");
    assert_eq!(res.allocated_bytes, CHUNK);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);
    assert_eq!(st.lock().normal, State::SmallActive);

    // Calling `trim_oversized()` when ALREADY in `SmallActive` also drops an in-flight 512 KiB chunk.
    let mut late_small_512k = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s512k);
    st.flush(&mut late_small_512k);
    assert_eq!(st.lock().normal, State::SmallActive);
    st.trim_oversized();
    queue.submit([late_small_512k.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(st.lost(), 0);
    assert_eq!(st.residency().allocated_bytes, CHUNK, "in-flight 512 KiB from SmallActive drops on SoftTrim");
}

/// Multi-MiB sustained bursts (`2 MiB` normal and `4 MiB` oversized) scale up seamlessly from
/// `SmallActive` with zero per-frame reallocations, then return cleanly to `2 × 128 KiB` once quiet.
#[test]
fn multi_mib_sustained_burst_scales_up_and_returns_to_256k_once_quiet() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging multi-mib burst buf"),
        size: 4 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s38k = vec![0x11u8; 38 << 10];
    let s2m = vec![0x22u8; 2 << 20];
    let s4m = vec![0x44u8; 4 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Start in `SmallActive`.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);

    // 1. Scale up to sustained 2 MiB normal bursts: reuses 2 MiB chunk with 0 allocs.
    st.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(st.lock().normal, State::Burst);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);
    let chunks_2m = st.stats().chunks;
    for _ in 0..3 {
        st.write_buffer(&buf, 0, &s2m);
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(st.stats().chunks, chunks_2m, "sustained 2 MiB bursts reuse with 0 allocs");

    // 2. Scale up to sustained 4 MiB oversized bursts: warms pool and reuses with 0 allocs.
    for _ in 0..2 {
        st.write_buffer(&buf, 0, &s4m);
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    let chunks_4m = st.stats().chunks;
    for _ in 0..3 {
        st.write_buffer(&buf, 0, &s4m);
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(st.stats().chunks, chunks_4m, "sustained 4 MiB oversized bursts reuse with 0 allocs");
    assert!(st.residency().evictable_bytes >= 4 << 20);

    // 3. Return to quiet double-buffered 38 KiB frames: oversized evicts after 12 flushes and
    //    normal settles to `SmallActive` (`2 × 128 KiB <= 1.5 MiB`) after `ACTIVE_SMALL_FLUSHES`.
    let run_pair = || {
        let mut a = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut a);
        let mut b = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut b);
        queue.submit([a.finish(), b.finish()]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    };
    for _ in 0..(crate::oversized::OVERSIZED_IDLE_FLUSHES / 2) {
        run_pair();
    }
    assert_eq!(st.lock().oversized, crate::oversized::State::Cold);
    st.lock().normal = State::QuietCounting { small_flushes: ACTIVE_SMALL_FLUSHES - 2 };
    run_pair();
    assert_eq!(st.lock().normal, State::SmallActive);

    run_pair();
    assert_eq!(crate::tests::kept_normal_bytes(&st), 2 * CHUNK);
    assert_eq!(st.residency().allocated_bytes, 2 * CHUNK);
    let steady_chunks = st.stats().chunks;
    for _ in 0..2 {
        run_pair();
    }
    assert_eq!(st.stats().chunks, steady_chunks, "steady quiet frames reuse 2 x 128 KiB with 0 allocs");
    assert_eq!(st.residency().allocated_bytes, 2 * CHUNK);
}

/// `push_returned` re-checks `KeepGen::is_live` under the `returned` lock: `invalidate_normal_burst`
/// drops only `> 512 KiB` burst chunks while keeping `NormalActive` (`256–512 KiB`) live, and
/// `invalidate_normal_above_idle` drops both `NormalBurst` and `NormalActive`.
#[test]
fn push_returned_rechecks_generation_under_returned_lock() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let st = crate::Staging::new(&device, &queue);
    let atomics = &st.shared.atomics;
    let returned = &st.shared.returned;

    // 1. Active `invalidate_normal_burst` rejects `NormalBurst(0)` while keeping `NormalActive(0)` live.
    let stale_burst = Some(crate::KeepGen::NormalBurst(0));
    let active_0 = Some(crate::KeepGen::NormalActive(0));
    let stale_oversized = Some(crate::KeepGen::Oversized(0));
    returned.invalidate_normal_burst(atomics);
    returned.invalidate_oversized(atomics);

    let dropped_burst = returned.push(atomics, Chunk::dummy(&device, 1 << 20), 1 << 20, stale_burst);
    let dropped_over = returned.push(atomics, Chunk::dummy(&device, 4 << 20), 4 << 20, stale_oversized);
    assert!(dropped_burst.is_some(), "stale normal burst chunk must be rejected under returned lock");
    assert!(dropped_over.is_some(), "stale oversized chunk must be rejected under returned lock");
    assert!(returned.push(atomics, Chunk::dummy(&device, 512 << 10), 512 << 10, active_0).is_none());
    let mut drained = Vec::new();
    returned.take(atomics, &mut drained);
    assert_eq!(drained.len(), 1);

    // 2. Idle `invalidate_normal_above_idle` rejects both `NormalActive(0)` and `NormalBurst(1)`.
    returned.invalidate_normal_above_idle(atomics);
    assert!(returned.push(atomics, Chunk::dummy(&device, 512 << 10), 512 << 10, active_0).is_some());
    assert!(returned.push(atomics, Chunk::dummy(&device, 1 << 20), 1 << 20, Some(crate::KeepGen::NormalBurst(1))).is_some());
    assert!(returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, 0);

    // 3. A small (`None`) chunk and fresh live-generation chunks enqueue and drain cleanly.
    let live_active = Some(crate::KeepGen::NormalActive(1));
    let live_burst = Some(crate::KeepGen::NormalBurst(2));
    assert!(returned.push(atomics, Chunk::dummy(&device, CHUNK), CHUNK, None).is_none());
    assert!(returned.push(atomics, Chunk::dummy(&device, 512 << 10), 512 << 10, live_active).is_none());
    assert!(returned.push(atomics, Chunk::dummy(&device, 1 << 20), 1 << 20, live_burst).is_none());
    assert!(!returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, CHUNK + (512 << 10) + (1 << 20));
    returned.take(atomics, &mut drained);
    assert_eq!(drained.len(), 3);
    assert_eq!(drained[0].buffer.size(), CHUNK);
    assert_eq!(drained[1].buffer.size(), 512 << 10);
    assert_eq!(drained[2].buffer.size(), 1 << 20);
    assert!(returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, 0);
}

/// Promoting to a `>= 512 KiB` chunk consolidates excess `128/256 KiB` stepping-stone chunks
/// down to `1–2` chunks while preserving one small companion chunk so alternating mixed frames
/// (`[512 KiB, 4 KiB]` and `[512 KiB]`) incur zero per-frame allocations.
#[test]
fn promoting_to_512k_consolidates_stepping_stones_without_alternating_frame_churn() {
    let Some((device, queue)) = crate::tests::gpu() else { return };

    // 1. Direct `insert_free` consolidation: [128, 128, 256, 256] + 512 KiB -> [128 KiB, 512 KiB],
    //    then a second 512 KiB evicts the remaining 128 KiB -> [512 KiB, 512 KiB].
    let mut retired = Vec::new();
    let mut free = vec![
        Chunk::dummy(&device, CHUNK),
        Chunk::dummy(&device, CHUNK),
        Chunk::dummy(&device, 256 << 10),
        Chunk::dummy(&device, 256 << 10),
    ];
    insert_free(&mut free, Chunk::dummy(&device, 512 << 10), State::Burst, &mut retired);
    assert_eq!(retired.len(), 3, "3 excess 128/256 KiB stepping-stone chunks evicted, 1 companion kept");
    assert_eq!(free.len(), 2);
    assert_eq!(free.iter().map(|c| c.buffer.size()).sum::<u64>(), CHUNK + (512 << 10));
    retired.clear();

    insert_free(&mut free, Chunk::dummy(&device, 512 << 10), State::Burst, &mut retired);
    assert_eq!(retired.len(), 1, "second 512 KiB evicts companion 128 KiB to converge at 2 x 512 KiB");
    assert_eq!(retired[0].buffer.size(), CHUNK);
    assert_eq!(free.len(), 2);
    assert!(free.iter().all(|c| c.buffer.size() == 512 << 10));
    retired.clear();

    // In SmallActive too, a single returning 512 KiB chunk preserves a warm 128 KiB companion.
    let mut small_pair = vec![Chunk::dummy(&device, CHUNK)];
    insert_free(&mut small_pair, Chunk::dummy(&device, 512 << 10), State::SmallActive, &mut retired);
    assert!(retired.is_empty());
    assert_eq!(small_pair.len(), 2);

    // 2. End-to-end `Staging` stepping-stone ramp (4 KiB -> 200 KiB -> 400 KiB x 2) converges to
    //    2 x 512 KiB chunks with zero retained 128/256 KiB fragments.
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging consolidation buf"),
        size: 1 << 20,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![0x11u8; 4096];
    let s200k = vec![0x22u8; 200 << 10];
    let s400k_a = vec![0x33u8; 400 << 10];
    let s400k_b = vec![0x44u8; 400 << 10];
    let s512k = vec![0x55u8; 512 << 10];
    let st = crate::Staging::new(&device, &queue);
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    st.write_buffer(&buf, 0, &s200k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    st.write_buffer(&buf, 0, &s400k_a);
    crate::tests::flush_and_wait(&device, &queue, &st);

    let mut e1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s400k_a);
    st.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s400k_b);
    st.flush(&mut e2);
    queue.submit([e1.finish(), e2.finish()]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();

    assert_eq!(crate::tests::kept_normal_bytes(&st), 1 << 20);
    let sizes: Vec<u64> = st.lock().free.iter().map(|c| c.buffer.size()).collect();
    assert!(sizes.len() <= 2, "staging ring must converge to 1-2 chunks, got {sizes:?}");
    assert!(
        sizes.iter().all(|&sz| sz >= CONSOLIDATE_MIN_CHUNK_BYTES),
        "no 128/256 KiB stepping-stone chunks may remain once 2 x >= 512 KiB chunks exist: {sizes:?}",
    );

    // 3. Alternating mixed frames `[512 KiB, 4 KiB]` and `[512 KiB]` preserve the 128 KiB
    //    companion chunk and incur 0 reallocations in steady state (both Burst and SmallActive).
    for small_active in [false, true] {
        let alt = crate::Staging::new(&device, &queue);
        if small_active {
            alt.trim_oversized();
        }
        // Warm one mixed `[512 KiB, 4 KiB]` frame so [512 KiB, 128 KiB] are resident.
        alt.write_buffer(&buf, 0, &s512k);
        alt.write_buffer(&buf, 512 << 10, &s4k);
        crate::tests::flush_and_wait(&device, &queue, &alt);
        let warm_chunks = alt.stats().chunks;
        for _ in 0..8 {
            // Single-chunk 512 KiB frame must not evict the 128 KiB companion.
            alt.write_buffer(&buf, 0, &s512k);
            crate::tests::flush_and_wait(&device, &queue, &alt);
            // Mixed [512 KiB, 4 KiB] frame reuses both chunks with 0 new allocations.
            alt.write_buffer(&buf, 0, &s512k);
            alt.write_buffer(&buf, 512 << 10, &s4k);
            crate::tests::flush_and_wait(&device, &queue, &alt);
        }
        assert_eq!(
            alt.stats().chunks,
            warm_chunks,
            "alternating [512 KiB, 4 KiB] / [512 KiB] (small_active={small_active}) must allocate 0 chunks",
        );
        assert_eq!(crate::tests::kept_normal_bytes(&alt), (512 << 10) + CHUNK);
        assert_eq!(alt.lock().free.len(), 2);
    }
}

#[test]
fn trim_oversized_drops_final_idle_chunk_when_shared_textures_enabled() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let st = crate::Staging::new(&device, &queue);
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("shared_trim_zero_chunk"),
        size: CHUNK,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    st.write_buffer(&buf, 0, &vec![7u8; 4096]);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);

    // Non-shared-texture devices keep the warm 128 KiB idle floor.
    st.trim_oversized_for(false);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);

    // Unified-memory shared-texture devices drop the final 128 KiB idle chunk to 0 B at rest.
    st.trim_oversized_for(true);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0);
    assert_eq!(st.residency().allocated_bytes, 0);
}

/// In `SmallActive`, triple-buffered `512 KiB` uploads (`frameLatency = 2`, two frames in flight
/// while recording a third) retain all three `512 KiB` chunks (`3 × 512 KiB = 1.5 MiB`) even when
/// returned out of order, retire a 4th `512 KiB` chunk, and still trim back to `IDLE_KEEP_BYTES`
/// on `SoftTrim` (`trim_oversized`) and `0` on `TrimAll` (`trim`).
#[test]
fn small_active_retains_three_512k_chunks_for_triple_buffering_and_trims_to_idle() {
    let Some((device, queue)) = crate::tests::gpu() else { return };

    // 1. Direct `insert_free`: three 512 KiB chunks returned out of order stay retained; a 4th retires.
    let c0 = Chunk::dummy(&device, SMALL_ACTIVE_CHUNK_MAX);
    let c1 = Chunk::dummy(&device, SMALL_ACTIVE_CHUNK_MAX);
    let c2 = Chunk::dummy(&device, SMALL_ACTIVE_CHUNK_MAX);
    let c3 = Chunk::dummy(&device, SMALL_ACTIVE_CHUNK_MAX);
    let (id0, id1, id2, id3) = (
        c0.buffer.clone(),
        c1.buffer.clone(),
        c2.buffer.clone(),
        c3.buffer.clone(),
    );
    let mut free = Vec::new();
    let mut retired = Vec::new();
    for (idx, chunk) in [c2, c0, c1].into_iter().enumerate() {
        insert_free(&mut free, chunk, State::SmallActive, &mut retired);
        assert!(
            retired.is_empty(),
            "chunk {} must stay retained within ACTIVE_SMALL_KEEP_BYTES",
            idx + 1,
        );
        assert_eq!(free.len(), idx + 1);
    }
    assert_eq!(free.iter().map(|c| c.buffer.size()).sum::<u64>(), ACTIVE_SMALL_KEEP_BYTES);
    assert!(free.iter().any(|c| c.buffer == id0));
    assert!(free.iter().any(|c| c.buffer == id1));
    assert!(free.iter().any(|c| c.buffer == id2));

    insert_free(&mut free, c3, State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 1, "4th 512 KiB chunk exceeds ACTIVE_SMALL_KEEP_BYTES");
    assert!(retired[0].buffer == id3, "incoming 4th 512 KiB chunk must be retired without evicting warm chunks");
    assert_eq!(free.len(), 3);
    assert_eq!(free.iter().map(|c| c.buffer.size()).sum::<u64>(), ACTIVE_SMALL_KEEP_BYTES);

    // 2. End-to-end `Staging` in `SmallActive`: three concurrent 512 KiB chunks stay pooled with 0
    //    reallocations across repeated out-of-order submissions; a 4th concurrent chunk is retired.
    let buf = device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("staging triple-buffer small active buf"),
        size: SMALL_ACTIVE_CHUNK_MAX,
        usage: rune_gpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s512k = vec![0x5Au8; 512 << 10];
    let s4k = vec![0x11u8; 4096];
    let st = crate::Staging::new(&device, &queue);
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);

    let encode = |data: &[u8]| {
        let mut enc = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, data);
        st.flush(&mut enc);
        enc.finish()
    };

    let [e0, e1, e2] = [encode(&s512k), encode(&s512k), encode(&s512k)];
    assert_eq!(st.lock().normal, State::SmallActive);
    queue.submit([e2, e0, e1]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);
    assert_eq!(st.lock().free.len(), 3);

    let warm_chunks = st.stats().chunks;
    for _ in 0..3 {
        let [a, b, c] = [encode(&s512k), encode(&s512k), encode(&s512k)];
        queue.submit([b, c, a]);
        device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    }
    assert_eq!(st.stats().chunks, warm_chunks, "triple-buffered 512 KiB frames stay pooled in SmallActive");
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);

    let [a, b, c, d] = [encode(&s512k), encode(&s512k), encode(&s512k), encode(&s512k)];
    queue.submit([d, a, c, b]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(st.stats().chunks, warm_chunks + 1);
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);
    assert_eq!(st.lock().free.len(), 3, "4th returned 512 KiB chunk must be retired in SmallActive");

    // 3. `SoftTrim` (`trim_oversized`) drops drained and returned 512 KiB chunks back to at most
    //    `IDLE_KEEP_BYTES`, and `TrimAll` (`trim`) drops all remaining chunks to 0.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0);

    let [a, b, c, small] = [encode(&s512k), encode(&s512k), encode(&s512k), encode(&s4k)];
    queue.submit([a, b, c, small]);
    device.poll(rune_gpu::PollType::wait_indefinitely()).unwrap();
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), IDLE_KEEP_BYTES);
    assert_eq!(st.residency().allocated_bytes, IDLE_KEEP_BYTES);

    st.trim();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.residency().allocated_bytes, 0);
}

#[test]
fn returned_queue_take_reuses_buffer_capacity_across_drains() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let st = crate::Staging::new(&device, &queue);
    let atomics = &st.shared.atomics;
    let returned = &st.shared.returned;

    let mut scratch = Vec::with_capacity(4);
    let (ptr_a, cap_a) = (scratch.as_ptr(), scratch.capacity());

    returned.take(atomics, &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!((scratch.as_ptr(), scratch.capacity()), (ptr_a, cap_a));

    assert!(returned.push(atomics, Chunk::dummy(&device, CHUNK), CHUNK, None).is_none());
    returned.take(atomics, &mut scratch);
    assert_eq!(scratch.len(), 1);
    assert_eq!(st.residency().evictable_bytes, 0);
    let (ptr_b, cap_b) = (scratch.as_ptr(), scratch.capacity());
    assert!(cap_b >= 1 && ptr_b != ptr_a);
    scratch.clear();

    for expected in [(ptr_a, cap_a), (ptr_b, cap_b), (ptr_a, cap_a), (ptr_b, cap_b)] {
        assert!(returned.push(atomics, Chunk::dummy(&device, CHUNK), CHUNK, None).is_none());
        returned.take(atomics, &mut scratch);
        assert_eq!(scratch.len(), 1);
        assert_eq!((scratch.as_ptr(), scratch.capacity()), expected);
        assert_eq!(st.residency().evictable_bytes, 0);
        scratch.clear();
    }

    assert!(returned.close(atomics).is_empty());
    returned.take(atomics, &mut scratch);
    assert!(scratch.is_empty());
    assert_eq!((scratch.as_ptr(), scratch.capacity()), (ptr_b, cap_b));
}
