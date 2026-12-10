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
        (State::Burst, Event::Trim, State::Burst, None),
        // QuietCounting
        (State::QuietCounting { small_flushes: 1 }, Event::Flush { uploaded_bytes: small }, State::QuietCounting { small_flushes: 2 }, None),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: small }, State::SmallActive, Some(Effect::TrimToSmallActive)),
        (State::QuietCounting { small_flushes: last }, Event::Flush { uploaded_bytes: large }, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::LargeWrite, State::Burst, None),
        (State::QuietCounting { small_flushes: last }, Event::Trim, State::Burst, None),
        // SmallActive
        (State::SmallActive, Event::Flush { uploaded_bytes: 0 }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: small }, State::SmallActive, None),
        (State::SmallActive, Event::Flush { uploaded_bytes: large }, State::Burst, None),
        (State::SmallActive, Event::LargeWrite, State::Burst, None),
        (State::SmallActive, Event::Trim, State::Burst, None),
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
    assert_eq!(State::Burst.keep_bytes(), KEEP_BYTES);
    assert!(!State::Burst.prefer_smallest());
    assert_eq!(State::QuietCounting { small_flushes: 11 }.keep_bytes(), KEEP_BYTES);
    assert!(!State::QuietCounting { small_flushes: 11 }.prefer_smallest());
    assert_eq!(State::SmallActive.keep_bytes(), ACTIVE_SMALL_KEEP_BYTES);
    assert!(State::SmallActive.prefer_smallest());
}

/// Active normal-ring hysteresis trims excess burst chunks down to `ACTIVE_SMALL_KEEP_BYTES`
/// (1 MiB) after `ACTIVE_SMALL_FLUSHES` (12) consecutive `<= 128 KiB` flushes, resets on
/// `> 128 KiB`, preserves smallest-fitting reuse, and keeps `IDLE_KEEP_BYTES` on `trim_oversized`.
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

    // 12th consecutive small flush drops the 1 MiB chunk and keeps [512 KiB, 128 KiB] <= 1 MiB.
    run(&s4k);
    assert_eq!(crate::tests::kept_normal_bytes(&st), (512 << 10) + CHUNK);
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
    assert_eq!(res.evictable_bytes, CHUNK, "evictable_bytes must stay at warm 128 KiB (<= 1 MiB)");
    assert!(
        matches!(st.lock().returned.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
        "late burst chunks must drop inside callback instead of queuing in returned",
    );
}

/// In `SmallActive`, neither `trim_active_free` nor `insert_free` may evict warm smaller chunks
/// in favor of strictly larger active or rejected late-returning chunks.
#[test]
fn small_active_preserves_warm_small_chunks_over_larger_active_and_late_returns() {
    let Some((device, _queue)) = crate::tests::gpu() else { return };

    // 1. `trim_active_free`: `free = [128 KiB]`, `active = [1 MiB]` -> keeps warm 128 KiB in
    //    `free` and marks the larger 1 MiB active chunk non-recyclable.
    let mut retired = Vec::new();
    let mut free = vec![Chunk::dummy(&device, CHUNK)];
    let mut active = vec![Chunk::dummy(&device, 1 << 20)];
    trim_active_free(&mut free, &mut active, ACTIVE_SMALL_KEEP_BYTES, &mut retired);
    assert!(retired.is_empty());
    assert_eq!(free.len(), 1);
    assert_eq!(free[0].buffer.size(), CHUNK, "warm 128 KiB chunk in free must survive");
    assert!(!active[0].recyclable, "larger 1 MiB active chunk must yield to warm 128 KiB chunk");

    // 2. `insert_free` in `SmallActive`: full `free = [128 KiB x 8]` (1 MiB) rejects a larger
    //    512 KiB return without evicting any warm 128 KiB chunk, pushing the rejected chunk to `retired`.
    let mut full: Vec<Chunk> = (0..KEEP_CHUNKS).map(|_| Chunk::dummy(&device, CHUNK)).collect();
    insert_free(&mut full, Chunk::dummy(&device, 512 << 10), State::SmallActive, &mut retired);
    assert_eq!(retired.len(), 1);
    assert_eq!(retired[0].buffer.size(), 512 << 10);
    assert_eq!(full.len(), KEEP_CHUNKS, "rejected return must not evict a warm 128 KiB chunk");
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
