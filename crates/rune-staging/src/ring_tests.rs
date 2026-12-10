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
    assert_eq!(State::Burst.keep_bytes(), KEEP_BYTES);
    assert!(!State::Burst.prefer_smallest());
    assert_eq!(State::QuietCounting { small_flushes: 3 }.keep_bytes(), KEEP_BYTES);
    assert!(!State::QuietCounting { small_flushes: 3 }.prefer_smallest());
    assert_eq!(State::SmallActive.keep_bytes(), ACTIVE_SMALL_KEEP_BYTES);
    assert!(State::SmallActive.prefer_smallest());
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

    // 1. Standalone 2 MiB chunk reused across 4 small flushes drops on the 4th without losing writes.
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
    assert_eq!(crate::tests::kept_normal_bytes(&st), 0, "2 MiB chunk drops on 4th small flush");
    assert_eq!(st.lost(), 0);
    assert_eq!(st.residency().allocated_bytes, 0);
    st.write_buffer(&buf, 0, &s4k);
    crate::tests::flush_and_wait(&device, &queue, &st);
    assert_eq!(crate::tests::kept_normal_bytes(&st), CHUNK, "next small flush allocates 128 KiB chunk");

    // 2. Dropping the 4th small flush's encoder unsubmitted still increments `lost()` via LostGuard.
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
    assert_eq!(st_lost.lost(), 1, "dropped 4th small flush with non-recycled 2 MiB chunk increments lost()");
    assert_eq!(st_lost.residency().in_flight_bytes, 0);
}
