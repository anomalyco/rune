use super::*;

#[test]
fn normal_ring_state_machine_transition_table() {
    let small = ACTIVE_SMALL_FLUSH_BYTES;
    let large = ACTIVE_SMALL_FLUSH_BYTES + 4;
    let last = ACTIVE_SMALL_FLUSHES - 1;
    let cases = [
        // Burst
        (State::Burst, Event::Flush { uploaded_bytes: 0 }, State::QuietCounting { small_flushes: 1 }, None),
        (State::Burst, Event::Flush { uploaded_bytes: small }, State::QuietCounting { small_flushes: 1 }, None),
        (State::Burst, Event::Flush { uploaded_bytes: large }, State::Burst, None),
        (State::Burst, Event::LargeWrite, State::Burst, None),
        (State::Burst, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateBurstReturns)),
        (State::Burst, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateBurstReturns)),
        // QuietCounting
        (State::QuietCounting { small_flushes: 1 }, Event::Flush { uploaded_bytes: small }, State::QuietCounting { small_flushes: 2 }, None),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: small }, State::SmallActive, Some(Effect::TrimToSmallActive)),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: large }, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::LargeWrite, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateBurstReturns)),
        (State::QuietCounting { small_flushes: last }, Event::SoftTrim, State::SmallActive, Some(Effect::InvalidateBurstReturns)),
        // SmallActive
        (State::SmallActive, Event::Flush { uploaded_bytes: 0 }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: small }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: large }, State::Burst, None),
        (State::SmallActive, Event::LargeWrite, State::Burst, None),
        (State::SmallActive, Event::TrimAll, State::SmallActive, Some(Effect::InvalidateBurstReturns)),
        (State::SmallActive, Event::SoftTrim, State::SmallActive, None),
    ];
    for (start, event, want_state, want_effect) in cases {
        let mut st = start;
        let got = step(&mut st, event);
        assert_eq!((st, got), (want_state, want_effect), "from {start:?} on {event:?}");
    }
}

#[test]
fn normal_ring_state_limits_and_predicates() {
    assert_eq!(ACTIVE_SMALL_FLUSHES, 12);
    assert_eq!(ACTIVE_SMALL_KEEP_BYTES, 256 << 10);
    assert_eq!(SMALL_ACTIVE_CHUNK_MAX, CHUNK);
    assert_eq!(crate::IDLE_KEEP_CHUNKS, 1);
    assert_eq!(IDLE_KEEP_BYTES, CHUNK);
    assert_eq!(State::Burst.keep_bytes(), KEEP_BYTES);
    assert_eq!(State::Burst.keep_chunk_max(), KEEP_CHUNK_MAX);
    assert!(!State::Burst.prefer_smallest());
    assert_eq!(State::QuietCounting { small_flushes: 11 }.keep_bytes(), KEEP_BYTES);
    assert_eq!(State::QuietCounting { small_flushes: 11 }.keep_chunk_max(), KEEP_CHUNK_MAX);
    assert!(!State::QuietCounting { small_flushes: 11 }.prefer_smallest());
    assert_eq!(State::SmallActive.keep_bytes(), ACTIVE_SMALL_KEEP_BYTES);
    assert_eq!(State::SmallActive.keep_chunk_max(), SMALL_ACTIVE_CHUNK_MAX);
    assert!(State::SmallActive.prefer_smallest());
}

/// Active normal-ring hysteresis trims excess burst chunks down to `ACTIVE_SMALL_KEEP_BYTES`
/// (256 KiB, `<= 128 KiB` per chunk) after `ACTIVE_SMALL_FLUSHES` (12) consecutive `<= 128 KiB`
/// flushes, resets on `> 128 KiB`, preserves smallest-fitting reuse, and keeps `IDLE_KEEP_BYTES`
/// (128 KiB) on `trim_oversized`.
#[test]
fn active_small_flushes_trim_normal_ring_after_hysteresis() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging active small trim buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let (s4k, s256k, s512k, s1m) = (vec![1u8; 4096], vec![2u8; 256 << 10], vec![3u8; 512 << 10], vec![4u8; 1 << 20]);
    let st = crate::Staging::new(&device, &queue);
    // Prime free = [128 KiB, 512 KiB, 1 MiB] (1.625 MiB) ending in `Burst`.
    let encs: Vec<_> = [&s4k, &s512k, &s1m].into_iter().map(|data| {
        let mut enc = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, data);
        st.flush(&mut enc);
        enc.finish()
    }).collect();
    queue.submit(encs);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let burst_bytes = (1 << 20) + (512 << 10) + CHUNK;
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);

    let run = |data: &[u8]| {
        st.write_buffer(&buf, 0, data);
        crate::tests::flush_and_wait(&device, &queue, &st);
    };
    // 11 small flushes keep 2 MiB headroom; an interleaved > 128 KiB flush resets the counter.
    for _ in 0..(ACTIVE_SMALL_FLUSHES - 1) {
        run(&s4k);
    }
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes);
    run(&s256k);
    for _ in 0..(ACTIVE_SMALL_FLUSHES - 1) {
        run(&s4k);
    }
    assert_eq!(crate::tests::kept_normal_bytes(&st), burst_bytes, "interleaved > 128 KiB flush resets counter");

    // 12th consecutive small flush drops both 1 MiB and 512 KiB chunks, keeping only 128 KiB.
    run(&s4k);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);
    let chunks_warm = st.stats().chunks;
    run(&s4k);
    assert_eq!(st.stats().chunks, chunks_warm, "smallest-fitting 128 KiB chunk reused with 0 allocs");
    st.trim_oversized();
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK, "trim_oversized still enforces IDLE_KEEP_BYTES");
}

/// An intermittent 1 MiB upload every 5 flushes (4 small flushes in between) stays inside the
/// `ACTIVE_SMALL_FLUSHES` (12) hysteresis window and reuses its chunks with zero reallocations.
#[test]
fn intermittent_1mib_every_5_flushes_reuses_without_thrash() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging intermittent 1m"),
        size: 1 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![0x11u8; 4096];
    let s1m = vec![0x66u8; 1 << 20];
    let st = crate::Staging::new(&device, &queue);

    // Prime one 1 MiB chunk + one 128 KiB chunk (1.125 MiB <= KEEP_BYTES).
    let mut enc_small = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s4k);
    st.flush(&mut enc_small);
    let mut enc_1m = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s1m);
    st.flush(&mut enc_1m);
    queue.submit([enc_small.finish(), enc_1m.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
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
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging active 2m drop buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s4k = vec![1u8; 4096];
    let s2m = vec![5u8; 2 << 20];

    // 1. Standalone 2 MiB chunk reused across 12 small flushes drops on the 12th without losing writes.
    let st = crate::Staging::new(&device, &queue);
    st.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st);
    for _ in 0..(ACTIVE_SMALL_FLUSHES - 1) {
        st.write_buffer(&buf, 0, &s4k);
        crate::tests::flush_and_wait(&device, &queue, &st);
        assert_eq!(crate::tests::kept_normal_bytes(&st), 2 << 20);
    }
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "2 MiB chunk drops on 12th small flush");
    assert_eq!(st.lost(), 0);
    assert_eq!(st.residency().allocated_bytes, 0);
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK, "next small flush allocates 128 KiB chunk");

    // 2. Dropping the 12th small flush's encoder unsubmitted still increments `lost()` via LostGuard.
    let st_lost = crate::Staging::new(&device, &queue);
    st_lost.write_buffer(&buf, 0, &s2m);
    crate::tests::flush_and_wait(&device, &queue, &st_lost);
    for _ in 0..(ACTIVE_SMALL_FLUSHES - 1) {
        st_lost.write_buffer(&buf, 0, &s4k);
        crate::tests::flush_and_wait(&device, &queue, &st_lost);
    }
    st_lost.write_buffer(&buf, 0, &s4k);
    let mut enc = device.create_command_encoder(&Default::default());
    st_lost.flush(&mut enc);
    drop(enc);
    assert_eq!(st_lost.lost(), 1, "dropped 12th small flush with non-recycled 2 MiB chunk increments lost()");
    assert_eq!(st_lost.residency().in_flight_bytes, 0);
}

/// Earlier in-flight burst chunks (2 MiB / 1 MiB) completing AFTER the ring entered `SmallActive`
/// drop inside their completion callback instead of parking in `returned` past `ACTIVE_SMALL_KEEP_BYTES`.
#[test]
fn late_burst_return_after_small_active_drops_immediately_without_parking_in_returned() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging late burst return buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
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

    // Run 12 consecutive small flushes to enter `SmallActive` and drain the 128 KiB chunk to `free`.
    for _ in 0..ACTIVE_SMALL_FLUSHES {
        st.write_buffer(&buf, 0, &s4k);
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);

    // Submit and complete the stale burst encoders now that `SmallActive` is active.
    queue.submit([late_2m.finish(), late_1m.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    // Check residency BEFORE any `receive()` drain: late burst chunks must already be dropped.
    let res = st.residency();
    assert_eq!(st.lost(), 0, "dropped late burst chunks must not increment lost()");
    assert_eq!(res.in_flight_bytes, 0);
    assert_eq!(res.evictable_bytes, CHUNK, "evictable_bytes must stay at warm 128 KiB (<= 256 KiB)");
    assert!(
        st.shared.returned.is_empty(),
        "late burst chunks must drop inside callback instead of queuing in returned",
    );
}

/// In `SmallActive`, neither `trim_active_free` nor `insert_free` may retain chunks above
/// `SMALL_ACTIVE_CHUNK_MAX` (128 KiB) or evict warm smaller chunks in favor of larger ones.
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

    // 2. `trim_active_free`: a 256 KiB chunk exceeds `SMALL_ACTIVE_CHUNK_MAX` (128 KiB) even
    //    though 256 KiB == `ACTIVE_SMALL_KEEP_BYTES`, so both `free` and `active` drop it.
    let mut free_256 = vec![Chunk::dummy(&device, 256 << 10)];
    let mut active_256 = vec![Chunk::dummy(&device, 256 << 10)];
    trim_active_free(&mut free_256, &mut active_256, ACTIVE_SMALL_KEEP_BYTES, SMALL_ACTIVE_CHUNK_MAX, &mut retired);
    assert!(free_256.is_empty(), "256 KiB free chunk exceeds SMALL_ACTIVE_CHUNK_MAX");
    assert!(!active_256[0].recyclable, "256 KiB active chunk exceeds SMALL_ACTIVE_CHUNK_MAX");
    assert_eq!(retired.len(), 1);
    retired.clear();

    // 3. `insert_free` in `SmallActive`: full `free = [128 KiB x 2]` (256 KiB) rejects 512 KiB,
    //    256 KiB, and a 3rd 128 KiB chunk without evicting either warm 128 KiB chunk.
    let mut full = vec![Chunk::dummy(&device, CHUNK), Chunk::dummy(&device, CHUNK)];
    insert_free(&mut full, Chunk::dummy(&device, 512 << 10), State::SmallActive, &mut retired);
    insert_free(&mut full, Chunk::dummy(&device, 256 << 10), State::SmallActive, &mut retired);
    insert_free(&mut full, Chunk::dummy(&device, CHUNK), State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 3);
    assert_eq!(full.len(), 2, "rejected returns must not evict warm 128 KiB chunks");
    assert!(full.iter().all(|c| c.buffer.size() == CHUNK));
}

/// 512-byte texture placement padding (`TEX_OFFSET_ALIGN`) between small `write_texture_rect`
/// uploads must not inflate the small-flush classifier past `ACTIVE_SMALL_FLUSH_BYTES`.
#[test]
fn texture_alignment_padding_does_not_falsely_reset_small_flush_counter() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging tex align hysteresis buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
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

    // 300 x 256 B = 75 KiB staged (<= 128 KiB), but ~150 KiB of `chunk.used` (> 128 KiB) due to
    // 512-byte texture alignment gaps. 12 such flushes must still tighten to `SmallActive`.
    for _ in 0..ACTIVE_SMALL_FLUSHES {
        for _ in 0..300 {
            st.write_texture_rect(&tex, 0, 0, 64, 1, &one_row);
        }
        crate::tests::flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(
        crate::tests::kept_normal_bytes(&st),
        0,
        "75 KiB staged texture rects with 512 B alignment gaps must still tighten and drop 2 MiB chunk",
    );
}

/// A startup `2 × 512 KiB` burst settles down to `<= 256 KiB` (`2 × 128 KiB` double-buffered)
/// during steady `38 KiB` frames with zero per-frame allocations, trims to `128 KiB` on idle
/// `trim_oversized()`, and drops to `0` on full `trim()` while remaining in `SmallActive`.
#[test]
fn startup_512k_burst_settles_to_256k_steady_and_128k_idle_trim() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging 512k settle buf"),
        size: 512 << 10,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s512k = vec![0xAAu8; 512 << 10];
    let s38k = vec![0xBBu8; 38 << 10];
    let st = crate::Staging::new(&device, &queue);

    // Startup burst: two concurrent 512 KiB chunks (1 MiB total).
    let mut e1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s512k);
    st.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s512k);
    st.flush(&mut e2);
    queue.submit([e1.finish(), e2.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(crate::tests::kept_normal_bytes(&st), 1 << 20);
    assert_eq!(st.lock().normal, State::Burst);

    let run_pair = || {
        let mut a = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut a);
        let mut b = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut b);
        queue.submit([a.finish(), b.finish()]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    };

    // 12 consecutive double-buffered 38 KiB flushes drop both 512 KiB burst chunks.
    assert_eq!(ACTIVE_SMALL_FLUSHES % 2, 0);
    for _ in 0..(ACTIVE_SMALL_FLUSHES / 2) {
        run_pair();
    }
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.lost(), 0);
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "both 512 KiB startup chunks must drop");

    // Subsequent steady double-buffered 38 KiB frames settle at 2 x 128 KiB = 256 KiB with 0 allocs.
    run_pair();
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);
    assert!(st.residency().allocated_bytes <= ACTIVE_SMALL_KEEP_BYTES);
    let steady_chunks = st.stats().chunks;
    for _ in 0..4 {
        run_pair();
    }
    assert_eq!(st.stats().chunks, steady_chunks, "double-buffered 38 KiB frames allocate 0 chunks");
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);

    // Idle soft trim drops to 1 x 128 KiB and stays in `SmallActive`.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);
    assert!(st.residency().allocated_bytes <= CHUNK);

    // Full idle trim drops to 0 and stays in `SmallActive`.
    st.trim();
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.residency().allocated_bytes, 0);
}

/// `trim_oversized()` dispatches `Event::SoftTrim`, moving `Burst` directly to `SmallActive` and
/// invalidating in-flight burst (`> 128 KiB`) returns so a completing 512 KiB chunk drops inside
/// its GPU callback while an in-flight 128 KiB chunk still returns cleanly.
#[test]
fn trim_oversized_drops_in_flight_512k_burst_and_stays_small_active() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging soft trim in-flight buf"),
        size: 512 << 10,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let s512k = vec![0xAAu8; 512 << 10];
    let s4k = vec![0x11u8; 4096];
    let st = crate::Staging::new(&device, &queue);

    let mut late_128k = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s4k);
    st.flush(&mut late_128k);
    let mut late_512k = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &s512k);
    st.flush(&mut late_512k);
    assert_eq!(st.lock().normal, State::Burst);

    // Soft-trim while both chunks are in flight: must enter `SmallActive` and invalidate burst gen.
    st.trim_oversized();
    assert_eq!(st.lock().normal, State::SmallActive, "trim_oversized must transition to SmallActive");

    queue.submit([late_128k.finish(), late_512k.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    let res = st.residency();
    assert_eq!(st.lost(), 0, "invalidated in-flight burst chunk must not increment lost()");
    assert_eq!(res.in_flight_bytes, 0);
    assert_eq!(res.evictable_bytes, CHUNK, "512 KiB chunk drops in callback while 128 KiB returns");
    assert_eq!(res.allocated_bytes, CHUNK);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK);
    assert_eq!(st.lock().normal, State::SmallActive);
}

/// Multi-MiB sustained bursts (`2 MiB` normal and `4 MiB` oversized) scale up seamlessly from
/// `SmallActive` with zero per-frame reallocations, then return cleanly to `<= 256 KiB` once quiet.
#[test]
fn multi_mib_sustained_burst_scales_up_and_returns_to_256k_once_quiet() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging multi-mib burst buf"),
        size: 4 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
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

    // 3. Return to quiet double-buffered 38 KiB frames: oversized evicts and normal settles to 256 KiB.
    let run_pair = || {
        let mut a = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut a);
        let mut b = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &s38k);
        st.flush(&mut b);
        queue.submit([a.finish(), b.finish()]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    };
    for _ in 0..(ACTIVE_SMALL_FLUSHES / 2) {
        run_pair();
    }
    assert_eq!(st.lock().normal, State::SmallActive);
    assert_eq!(st.lock().oversized, crate::oversized::State::Cold);

    run_pair();
    assert_eq!(crate::tests::kept_normal_bytes(&st), ACTIVE_SMALL_KEEP_BYTES);
    assert_eq!(st.residency().allocated_bytes, ACTIVE_SMALL_KEEP_BYTES);
    let steady_chunks = st.stats().chunks;
    for _ in 0..2 {
        run_pair();
    }
    assert_eq!(st.stats().chunks, steady_chunks, "steady quiet frames reuse 2 x 128 KiB with 0 allocs");
    assert_eq!(st.residency().allocated_bytes, ACTIVE_SMALL_KEEP_BYTES);
}

/// `push_returned` re-checks `KeepGen::is_live` under the `returned` lock so a callback that
/// raced with a concurrent `trim_oversized` / `invalidate_*` drops its stale chunk instead of
/// enqueueing it after the drain.
#[test]
fn push_returned_rechecks_generation_under_returned_lock() {
    let Some((device, queue)) = crate::tests::gpu() else { return };
    let st = crate::Staging::new(&device, &queue);
    let atomics = &st.shared.atomics;
    let returned = &st.shared.returned;

    // Capture gen 0 for normal burst & oversized, then invalidate both (as concurrent trim does).
    let stale_burst = Some(crate::KeepGen::NormalBurst(0));
    let stale_oversized = Some(crate::KeepGen::Oversized(0));
    returned.invalidate_normal_burst(atomics);
    returned.invalidate_oversized(atomics);

    // Direct `push` simulates a callback that passed the pre-lock check before trim ran.
    let dropped_burst = returned.push(atomics, Chunk::dummy(&device, 512 << 10), 512 << 10, stale_burst);
    let dropped_over = returned.push(atomics, Chunk::dummy(&device, 4 << 20), 4 << 20, stale_oversized);
    assert!(dropped_burst.is_some(), "stale normal burst chunk must be rejected under returned lock");
    assert!(dropped_over.is_some(), "stale oversized chunk must be rejected under returned lock");
    assert!(returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, 0);

    // A small (`None`) chunk and a fresh live-generation burst chunk enqueue and drain cleanly.
    let live_burst = Some(crate::KeepGen::NormalBurst(1));
    assert!(returned.push(atomics, Chunk::dummy(&device, CHUNK), CHUNK, None).is_none());
    assert!(returned.push(atomics, Chunk::dummy(&device, 512 << 10), 512 << 10, live_burst).is_none());
    assert!(!returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, CHUNK + (512 << 10));
    let drained = returned.take(atomics);
    assert_eq!(drained.len(), 2);
    assert_eq!(drained[0].buffer.size(), CHUNK);
    assert_eq!(drained[1].buffer.size(), 512 << 10);
    assert!(returned.is_empty());
    assert_eq!(st.residency().evictable_bytes, 0);
}
