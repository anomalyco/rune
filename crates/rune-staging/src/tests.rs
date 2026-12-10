use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use super::*;

fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::yield_now();
    }
}

pub(crate) fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = match block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) {
        Ok(adapter) => adapter,
        Err(error) => {
            if std::env::var_os("RUNE_ALLOW_NO_GPU")
                .is_some_and(|v| matches!(v.to_str(), Some("1" | "true" | "TRUE" | "yes")))
            {
                eprintln!("skipped: no GPU adapter: {error} (RUNE_ALLOW_NO_GPU=1)");
                return None;
            }
            panic!("a wgpu adapter: {error}");
        }
    };
    Some(block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).expect("a wgpu device"))
}

fn texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("staging test texture"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    })
}

pub(crate) fn flush_and_wait(device: &wgpu::Device, queue: &wgpu::Queue, staging: &Staging) {
    let mut encoder = device.create_command_encoder(&Default::default());
    staging.flush(&mut encoder);
    queue.submit([encoder.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
}

/// 1 MiB and 2 MiB uploads are kept on return and reused within `KEEP_BYTES` (2 MiB) without
/// allocating a new chunk on every upload, while chunks above `KEEP_BYTES` go through oversized.
#[test]
fn large_chunks_up_to_keep_bytes_are_reused() {
    let Some((device, queue)) = gpu() else { return };
    let tex = texture(&device, 1024, 512);

    // 1 MiB: 256 rows of 1024-wide RGBA8 (4096 bytes/row).
    let staging_1m = Staging::new(&device, &queue);
    let rows_1m = vec![0xAAu8; 1 << 20];
    for _ in 0..4 {
        staging_1m.write_texture_rows(&tex, 0, &rows_1m);
        flush_and_wait(&device, &queue, &staging_1m);
    }
    assert_eq!(staging_1m.stats().chunks, 1, "1 MiB chunk should be kept and reused");

    // 2 MiB: 512 rows of 1024-wide RGBA8, equal to KEEP_BYTES.
    let staging_2m = Staging::new(&device, &queue);
    let rows_2m = vec![0xBBu8; 2 << 20];
    for _ in 0..4 {
        staging_2m.write_texture_rows(&tex, 0, &rows_2m);
        flush_and_wait(&device, &queue, &staging_2m);
    }
    assert_eq!(staging_2m.stats().chunks, 1, "2 MiB chunk should be kept and reused");

    // 4 MiB: exceeds KEEP_BYTES (2 MiB), so first write is one-shot oversized and second allocates fresh.
    let staging_4m = Staging::new(&device, &queue);
    let buf_4m = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging test 4m"),
        size: 4 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let data_4m = vec![0xCCu8; 4 << 20];
    for _ in 0..2 {
        staging_4m.write_buffer(&buf_4m, 0, &data_4m);
        flush_and_wait(&device, &queue, &staging_4m);
    }
    assert_eq!(staging_4m.stats().chunks, 2, "4 MiB chunk exceeds KEEP_BYTES and must not stay in normal pool");
    assert_eq!(kept_normal_bytes(&staging_4m), 0);

    // Active normal ring enforces KEEP_CHUNKS (8) without cutting off small 128 KiB chunks early.
    let buf_small = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging keep cap buf"),
        size: 1 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let st_cap = Staging::new(&device, &queue);
    let small_4k = vec![0xDDu8; 4096];
    let mut encs = Vec::new();
    for _ in 0..(KEEP_CHUNKS + 2) {
        let mut enc = device.create_command_encoder(&Default::default());
        st_cap.write_buffer(&buf_small, 0, &small_4k);
        st_cap.flush(&mut enc);
        encs.push(enc.finish());
    }
    queue.submit(encs);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(kept_normal_bytes(&st_cap), (KEEP_CHUNKS as u64) * CHUNK, "active ring caps kept chunks at KEEP_CHUNKS (8)");
}

/// When both a large and a small chunk are free, a small write takes the smallest fitting chunk
/// so the large chunk stays free for the next large write instead of causing a second allocation.
#[test]
fn stage_picks_smallest_fitting_free_chunk() {
    let Some((device, queue)) = gpu() else { return };
    let tex = texture(&device, 1024, 256);
    let staging = Staging::new(&device, &queue);
    let large = vec![1u8; 1 << 20];
    let small = vec![2u8; 4096];

    // Push a 1 MiB chunk onto the free list first, then a 128 KiB chunk (total 1.125 MiB <= KEEP_BYTES).
    staging.write_texture_rows(&tex, 0, &large);
    flush_and_wait(&device, &queue, &staging);
    // Use a separate chunk so the small write allocates a 128 KiB chunk while the 1 MiB chunk
    // is in active use, then both return with the 1 MiB chunk first in `free`.
    staging.write_texture_rows(&tex, 0, &large);
    staging.write_texture_rows(&tex, 0, &small);
    flush_and_wait(&device, &queue, &staging);
    assert_eq!(staging.stats().chunks, 2, "one 1 MiB chunk and one 128 KiB chunk");

    // Next frame writes small first, then large: small must pick the 128 KiB chunk so large can
    // reuse the 1 MiB chunk without allocating a third chunk.
    staging.write_texture_rows(&tex, 0, &small);
    staging.write_texture_rows(&tex, 0, &large);
    flush_and_wait(&device, &queue, &staging);
    assert_eq!(staging.stats().chunks, 2, "small write must pick the 128 KiB chunk, leaving the 1 MiB chunk free");
}

/// Priming `free` with a stale 128 KiB chunk must not block returning 1 MiB (2-in-flight) or
/// 2 MiB chunks from displacing it in `receive()`, keeping recurring uploads at 0 allocs/frame.
#[test]
fn mixed_size_return_displaces_smaller_free_chunk_for_steady_1mib_reuse() {
    let Some((device, queue)) = gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging mixed displacement buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let small_4k = vec![0x11u8; 4096];
    let data_1m = vec![0x22u8; 1 << 20];
    let data_2m = vec![0x33u8; 2 << 20];

    // 1. Prime `free` with a 128 KiB chunk, then run 2-in-flight 1 MiB uploads (total 2 MiB = KEEP_BYTES).
    let st = Staging::new(&device, &queue);
    st.write_buffer(&buf, 0, &small_4k);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(kept_normal_bytes(&st), CHUNK);

    let mut enc1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &data_1m);
    st.flush(&mut enc1);
    let mut enc2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &data_1m);
    st.flush(&mut enc2);
    queue.submit([enc1.finish(), enc2.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    // Stale 128 KiB chunk is evicted so both 1 MiB chunks fit in KEEP_BYTES (2 MiB).
    assert_eq!(kept_normal_bytes(&st), 2 << 20);

    let steady_chunks = st.stats().chunks;
    for _ in 0..4 {
        let mut a = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &data_1m);
        st.flush(&mut a);
        let mut b = device.create_command_encoder(&Default::default());
        st.write_buffer(&buf, 0, &data_1m);
        st.flush(&mut b);
        queue.submit([a.finish(), b.finish()]);
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    }
    assert_eq!(st.stats().chunks, steady_chunks, "recurring 2-in-flight 1 MiB uploads allocate 0 new chunks");

    // 2. Prime `free` with a 128 KiB chunk, then run recurring 2 MiB uploads (= KEEP_BYTES).
    let st2 = Staging::new(&device, &queue);
    st2.write_buffer(&buf, 0, &small_4k);
    flush_and_wait(&device, &queue, &st2);
    st2.write_buffer(&buf, 0, &data_2m);
    flush_and_wait(&device, &queue, &st2);
    assert_eq!(kept_normal_bytes(&st2), 2 << 20, "returning 2 MiB chunk displaces stale 128 KiB chunk");
    let before = st2.stats().chunks;
    for _ in 0..4 {
        st2.write_buffer(&buf, 0, &data_2m);
        flush_and_wait(&device, &queue, &st2);
    }
    assert_eq!(st2.stats().chunks, before, "recurring 2 MiB uploads allocate 0 new chunks after displacement");
}

pub(crate) fn kept_normal_bytes(staging: &Staging) -> u64 {
    let mut s = staging.lock();
    s.receive(&staging.counters);
    s.free.iter().map(|c| c.buffer.size()).sum()
}

fn kept_oversized(staging: &Staging) -> (usize, u64) {
    let mut s = staging.lock();
    s.receive(&staging.counters);
    (s.oversized_free.len(), s.oversized_bytes())
}

/// First oversized upload (8 MiB or 1080x2400 = 10.44 MiB) is one-shot: it allocates at 64 KiB
/// alignment (10.0 MiB, not 16 MiB), retains 0 oversized bytes immediately, has no in-flight
/// recyclable chunks, and still increments `Staging::lost()` if its encoder is dropped unsubmitted.
#[test]
fn one_shot_oversized_retains_zero_bytes_and_preserves_lost_counter() {
    let Some((device, queue)) = gpu() else { return };
    let tex = texture(&device, 1080, 2400);
    let staging = Staging::new(&device, &queue);
    let frame = vec![0x5Au8; 1080 * 2400 * 4];

    staging.write_texture_rows(&tex, 0, &frame);
    {
        let s = staging.lock();
        assert_eq!(s.active.len(), 1);
        assert_eq!(s.active[0].buffer.size(), 10 << 20, "1080x2400 padded allocates 10.0 MiB, not 16 MiB");
        assert!(!s.active[0].recyclable, "first oversized write is one-shot");
    }
    flush_and_wait(&device, &queue, &staging);
    assert!(!staging.has_oversized_in_flight(), "one-shot chunk does not remap or track in-flight");
    assert_eq!(kept_oversized(&staging), (0, 0), "one-shot oversized write retains 0 bytes");
    assert_eq!(staging.lost(), 0, "submitted one-shot write is not lost");

    // Dropped unsubmitted encoder with a one-shot oversized write still increments lost().
    let staging_lost = Staging::new(&device, &queue);
    staging_lost.write_texture_rows(&tex, 0, &frame);
    let mut enc = device.create_command_encoder(&Default::default());
    staging_lost.flush(&mut enc);
    drop(enc);
    assert_eq!(staging_lost.lost(), 1, "dropped unsubmitted one-shot encoder counts as lost");
    assert_eq!(kept_oversized(&staging_lost), (0, 0));
}

/// Recurring 1080x2400 uploads allocate 10.0 MiB chunks and reach 0 new chunks/frame in both
/// serial (1 chunk = 10.0 MiB held) and 2-in-flight pipelined (2 chunks = 20.0 MiB held) loops.
#[test]
fn recurring_oversized_1080x2400_reuses_10mib_chunks_serial_and_pipelined() {
    let Some((device, queue)) = gpu() else { return };
    let tex = texture(&device, 1080, 2400);
    let frame = vec![0x3Cu8; 1080 * 2400 * 4];

    // Serial loop: frame 1 one-shot (dropped), frame 2 allocates 10.0 MiB recyclable chunk,
    // frames 3..10 reuse it with 0 new chunks.
    let serial = Staging::new(&device, &queue);
    for _ in 0..10 {
        serial.write_texture_rows(&tex, 0, &frame);
        flush_and_wait(&device, &queue, &serial);
    }
    assert_eq!(serial.stats().chunks, 2, "1 one-shot + 1 reused 10.0 MiB chunk across 10 serial frames");
    assert_eq!(kept_oversized(&serial), (1, 10 << 20), "serial stream retains 1 chunk (10.0 MiB)");

    // 2-in-flight pipelined loop: keep previous submission in flight while submitting the next.
    let pipelined = Staging::new(&device, &queue);
    let mut prev: Option<wgpu::SubmissionIndex> = None;
    for i in 0..12 {
        pipelined.write_texture_rows(&tex, 0, &frame);
        let mut enc = device.create_command_encoder(&Default::default());
        pipelined.flush(&mut enc);
        let sub = queue.submit([enc.finish()]);
        if let Some(old) = prev.replace(sub) {
            device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None }).unwrap();
        }
        if i == 4 {
            // By frame 5 (index 4), warmup (1 one-shot + at most 2 pipelined chunks) is done.
            let chunks_at_4 = pipelined.stats().chunks;
            assert!(chunks_at_4 <= 3, "pipelined warmup created at most 3 chunks, got {chunks_at_4}");
        }
    }
    if let Some(old) = prev.take() {
        device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None }).unwrap();
    }
    let chunks_before_steady = pipelined.stats().chunks;
    for _ in 0..6 {
        pipelined.write_texture_rows(&tex, 0, &frame);
        let mut enc = device.create_command_encoder(&Default::default());
        pipelined.flush(&mut enc);
        let sub = queue.submit([enc.finish()]);
        if let Some(old) = prev.replace(sub) {
            device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None }).unwrap();
        }
    }
    if let Some(old) = prev.take() {
        device.poll(wgpu::PollType::Wait { submission_index: Some(old), timeout: None }).unwrap();
    }
    assert_eq!(pipelined.stats().chunks, chunks_before_steady, "steady 2-in-flight pipelined stream allocates 0 new chunks/frame");
    let (count, bytes) = kept_oversized(&pipelined);
    assert!(count <= oversized::OVERSIZED_KEEP_CHUNKS && bytes <= oversized::OVERSIZED_KEEP_BYTES);
    assert!(count >= 1 && bytes <= 20 << 20, "pipelined 1080x2400 holds at most 2x10 MiB = 20 MiB (got {count}, {bytes})");
}

/// Oversized pool enforces (2 chunks, 20 MiB) bounds, never keeps > 20 MiB chunks, never lets
/// <= 2 MiB writes steal oversized chunks, and refuses reuse beyond 2x slack.
#[test]
fn oversized_pool_bounds_and_2x_slack_limit() {
    let Some((device, queue)) = gpu() else { return };

    // > 20 MiB is never kept even when repeated (e.g. 24 MiB / 32 MiB 4K uploads stay one-shot).
    let buf_24m = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging test 24m"),
        size: 24 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let data_24m = vec![0x11u8; 24 << 20];
    let st_24m = Staging::new(&device, &queue);
    for _ in 0..3 {
        st_24m.write_buffer(&buf_24m, 0, &data_24m);
        flush_and_wait(&device, &queue, &st_24m);
    }
    assert_eq!(st_24m.stats().chunks, 3, "> 20 MiB writes are always one-shot");
    assert_eq!(kept_oversized(&st_24m), (0, 0));

    // Byte cap: two 12 MiB chunks cannot both stay under 20 MiB, so oldest is evicted.
    let buf_16m = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging test 16m"),
        size: 16 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let st = Staging::new(&device, &queue);
    let data_12m = vec![0x22u8; 12 << 20];
    let data_5m = vec![0x33u8; 5 << 20];
    let small = vec![0x44u8; 4096];

    // Arm pool with one-shot + first recyclable 12 MiB chunk.
    st.write_buffer(&buf_16m, 0, &data_12m);
    flush_and_wait(&device, &queue, &st);
    st.write_buffer(&buf_16m, 0, &data_12m);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(kept_oversized(&st), (1, 12 << 20));

    // Submit two 12 MiB chunks concurrently (both recyclable): when both return, total 24 MiB > 20 MiB
    // so only 1 chunk (12 MiB) stays kept.
    let mut enc1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf_16m, 0, &data_12m);
    st.flush(&mut enc1);
    let mut enc2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf_16m, 0, &data_12m);
    st.flush(&mut enc2);
    queue.submit([enc1.finish(), enc2.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let (count, bytes) = kept_oversized(&st);
    assert_eq!((count, bytes), (1, 12 << 20), "20 MiB byte cap evicts oldest 12 MiB chunk");

    // Small <= 2 MiB write must NOT steal the 12 MiB oversized chunk.
    let chunks_before = st.stats().chunks;
    st.write_buffer(&buf_16m, 0, &small);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(st.stats().chunks, chunks_before + 1, "small write allocates normal chunk, not oversized");
    assert_eq!(kept_oversized(&st), (1, 12 << 20), "oversized chunk remains untouched by small write");

    // Shrinking stream: 5 MiB write must NOT reuse a 12 MiB chunk (12 > 2 * 5); it allocates a
    // 5 MiB chunk instead, and both (12 + 5 = 17 MiB <= 20 MiB) fit in the pool.
    let chunks_before = st.stats().chunks;
    st.write_buffer(&buf_16m, 0, &data_5m);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(st.stats().chunks, chunks_before + 1, "5 MiB write must not pin 12 MiB chunk (> 2x slack)");
    assert_eq!(kept_oversized(&st), (2, 17 << 20));
}

/// An intermittent 4 MiB upload every 5 flushes (24 fps on a 120 Hz display) enters `Pooled`
/// within `OVERSIZED_IDLE_FLUSHES` (12) and reuses its chunk with zero thrash.
#[test]
fn intermittent_oversized_every_5_flushes_stays_pooled_without_thrash() {
    let Some((device, queue)) = gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging intermittent 4m"),
        size: 4 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let frame_4m = vec![0x66u8; 4 << 20];
    let small_4k = vec![0x11u8; 4096];
    let st = Staging::new(&device, &queue);

    // 1st oversized write (one-shot -> SeenOnce), 4 small flushes, 2nd oversized write (Pooled).
    st.write_buffer(&buf, 0, &frame_4m);
    flush_and_wait(&device, &queue, &st);
    for _ in 0..4 {
        st.write_buffer(&buf, 0, &small_4k);
        flush_and_wait(&device, &queue, &st);
    }
    st.write_buffer(&buf, 0, &frame_4m);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(kept_oversized(&st), (1, 4 << 20));

    let chunks_after_warm = st.stats().chunks;
    for _ in 0..4 {
        for _ in 0..4 {
            st.write_buffer(&buf, 0, &small_4k);
            flush_and_wait(&device, &queue, &st);
        }
        st.write_buffer(&buf, 0, &frame_4m);
        flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(st.stats().chunks, chunks_after_warm, "intermittent 4 MiB every 5 flushes reuses pooled chunk with 0 allocs");
}

/// Oversized chunks evict after `OVERSIZED_IDLE_FLUSHES` (12) non-oversized flushes and on
/// `trim_oversized()`, while small warm chunks stay kept.
#[test]
fn oversized_evicts_after_idle_flushes_and_on_trim_oversized() {
    let Some((device, queue)) = gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging idle test"),
        size: 10 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let big = vec![0x77u8; 8 << 20];
    let small = vec![0x88u8; 4096];

    // 1. Flush-count TTL eviction after `OVERSIZED_IDLE_FLUSHES` (12) non-oversized flushes.
    let st = Staging::new(&device, &queue);
    // Prime normal pool (128 KiB) + recurring oversized pool (8 MiB).
    st.write_buffer(&buf, 0, &small);
    flush_and_wait(&device, &queue, &st);
    for _ in 0..2 {
        st.write_buffer(&buf, 0, &big);
        flush_and_wait(&device, &queue, &st);
    }
    assert_eq!(kept_oversized(&st), (1, 8 << 20));
    assert_eq!(kept_normal_bytes(&st), CHUNK);

    for i in 0..oversized::OVERSIZED_IDLE_FLUSHES - 1 {
        st.write_buffer(&buf, 0, &small);
        flush_and_wait(&device, &queue, &st);
        assert_eq!(kept_oversized(&st), (1, 8 << 20), "still kept after {} non-oversized flushes", i + 1);
    }
    // `OVERSIZED_IDLE_FLUSHES`-th non-oversized flush evicts the oversized chunk while keeping the normal 128 KiB chunk.
    st.write_buffer(&buf, 0, &small);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(kept_oversized(&st), (0, 0), "evicted after OVERSIZED_IDLE_FLUSHES non-oversized flushes");
    assert_eq!(kept_normal_bytes(&st), CHUNK, "normal <= 2 MiB chunk stays kept");

    // Even empty flushes (e.g. Direct path where staging is not busy) age out the pool AND drain
    // returned oversized chunks immediately without waiting for a later `stage()` miss.
    for _ in 0..2 {
        st.write_buffer(&buf, 0, &big);
        flush_and_wait(&device, &queue, &st);
    }
    // Intentionally do NOT call `kept_oversized(&st)` here so the 8 MiB chunk remains in `returned`.
    for _ in 0..oversized::OVERSIZED_IDLE_FLUSHES {
        let mut enc = device.create_command_encoder(&Default::default());
        st.flush(&mut enc);
        drop(enc);
    }
    {
        let s = st.lock();
        assert!(s.oversized_free.is_empty(), "empty flushes clear oversized_free");
        assert!(
            matches!(s.returned.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "empty-flush eviction drains already-returned oversized chunks immediately",
        );
    }
    assert_eq!(kept_oversized(&st), (0, 0), "empty flushes also age out oversized chunks");

    // 2. trim_oversized + has_oversized_in_flight rest flow:
    let st2 = Staging::new(&device, &queue);
    st2.write_buffer(&buf, 0, &small);
    flush_and_wait(&device, &queue, &st2);
    st2.write_buffer(&buf, 0, &big);
    flush_and_wait(&device, &queue, &st2);
    // Second oversized write is recyclable and left submitted without polling yet.
    st2.write_buffer(&buf, 0, &big);
    let mut enc = device.create_command_encoder(&Default::default());
    st2.flush(&mut enc);
    let sub = queue.submit([enc.finish()]);
    assert!(st2.has_oversized_in_flight(), "recyclable oversized chunk reports in-flight before poll");

    device.poll(wgpu::PollType::Wait { submission_index: Some(sub), timeout: None }).unwrap();
    assert!(!st2.has_oversized_in_flight(), "in-flight clears once GPU completes and returns chunk");
    st2.trim_oversized();
    assert_eq!(kept_oversized(&st2), (0, 0), "trim_oversized drops returned and free oversized chunks");
    assert_eq!(kept_normal_bytes(&st2), CHUNK, "trim_oversized keeps small warm chunks within IDLE_KEEP_BYTES");

    // 3. Late-returned oversized buffer completing AFTER idle-flush eviction drops immediately
    // without queuing in `returned` or falsely incrementing `lost()`.
    let st3 = Staging::new(&device, &queue);
    st3.write_buffer(&buf, 0, &big);
    flush_and_wait(&device, &queue, &st3);
    st3.write_buffer(&buf, 0, &big);
    let mut late_enc = device.create_command_encoder(&Default::default());
    st3.flush(&mut late_enc);
    assert!(st3.has_oversized_in_flight());

    // Evict the pool to `Cold` with `OVERSIZED_IDLE_FLUSHES` empty flushes before submitting `late_enc`.
    for _ in 0..oversized::OVERSIZED_IDLE_FLUSHES {
        let mut empty_enc = device.create_command_encoder(&Default::default());
        st3.flush(&mut empty_enc);
        drop(empty_enc);
    }
    let sub = queue.submit([late_enc.finish()]);
    device.poll(wgpu::PollType::Wait { submission_index: Some(sub), timeout: None }).unwrap();
    assert_eq!(st3.lost(), 0, "late return after eviction must not increment lost()");
    assert!(!st3.has_oversized_in_flight(), "in-flight clears after late completion");
    {
        let s = st3.lock();
        assert!(s.oversized_free.is_empty());
        assert!(
            matches!(s.returned.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)),
            "late-returned oversized chunk drops inside callback instead of queuing in returned",
        );
    }

    // 4. Non-poolable (> OVERSIZED_KEEP_BYTES) one-shot uploads do NOT keep an older pool warm.
    let buf_big = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging non-poolable test"),
        size: 24 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let huge = vec![0x99u8; 24 << 20];
    let st4 = Staging::new(&device, &queue);
    for _ in 0..2 {
        st4.write_buffer(&buf_big, 0, &big);
        flush_and_wait(&device, &queue, &st4);
    }
    assert_eq!(kept_oversized(&st4), (1, 8 << 20));
    for expected_idle in 1..=2 {
        st4.write_buffer(&buf_big, 0, &huge);
        flush_and_wait(&device, &queue, &st4);
        assert_eq!(
            st4.lock().oversized,
            oversized::State::IdleCounting { idle_flushes: expected_idle },
            "non-poolable one-shot upload must advance idle_flushes instead of refreshing pool",
        );
    }
    for _ in 2..oversized::OVERSIZED_IDLE_FLUSHES {
        let mut empty_enc = device.create_command_encoder(&Default::default());
        st4.flush(&mut empty_enc);
        drop(empty_enc);
    }
    assert_eq!(kept_oversized(&st4), (0, 0), "older 8 MiB chunk ages out under non-poolable uploads");
}

#[test]
fn write_texture_rect_writes_unaligned_subrects_without_clobbering_neighbors() {
    let Some((device, queue)) = gpu() else { return };
    let (w, h) = (32u32, 16u32);
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("staging rect test"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let st = Staging::new(&device, &queue);
    // Two unaligned-width sub-rectangles on the same rows: 13x7 at (2, 3) and 11x7 at (17, 3).
    let left = [200u8, 40, 20, 255].repeat(13 * 7);
    let right = [30u8, 180, 240, 255].repeat(11 * 7);
    st.write_texture_rect(&tex, 2, 3, 13, 7, &left);
    st.write_texture_rect(&tex, 17, 3, 11, 7, &right);
    flush_and_wait(&device, &queue, &st);

    // Update only the left sub-rectangle; right sub-rectangle on the same rows must stay intact.
    let left2 = [10u8, 220, 90, 255].repeat(13 * 7);
    st.write_texture_rect(&tex, 2, 3, 13, 7, &left2);
    flush_and_wait(&device, &queue, &st);

    let bpr = padded_row_bytes(w, 4);
    let rb = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging rect readback"),
        size: u64::from(bpr) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &rb,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: Some(h) },
        },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = rb.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let pixels = unpad_rows(&slice.get_mapped_range().unwrap(), w as usize * 4, h, bpr);
    let px = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        pixels[i..i + 4].try_into().unwrap()
    };
    assert_eq!(px(0, 0), [0, 0, 0, 0], "untouched corner stays zero");
    assert_eq!(px(2, 3), [10, 220, 90, 255], "updated left rect top-left");
    assert_eq!(px(14, 9), [10, 220, 90, 255], "updated left rect bottom-right");
    assert_eq!(px(15, 5), [0, 0, 0, 0], "gap between rects stays zero");
    assert_eq!(px(17, 3), [30, 180, 240, 255], "untouched right rect top-left preserved");
    assert_eq!(px(27, 9), [30, 180, 240, 255], "untouched right rect bottom-right preserved");
}

/// Texture writes a texture can't take return without staging or panicking: rows of a combined
/// depth-stencil format (no single block size), and rectangles past mip 0 or whose ends
/// overflow. A rectangle that just fits still stages.
#[test]
fn texture_writes_out_of_range_or_without_a_block_size_stage_nothing() {
    let Some((device, queue)) = gpu() else { return };
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("staging depth-stencil"),
        size: wgpu::Extent3d { width: 16, height: 16, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth24PlusStencil8,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let st = Staging::new(&device, &queue);
    st.write_texture_rows(&depth, 0, &[0; 16 * 4 * 2]);
    st.write_texture_rect(&depth, 0, 0, 4, 4, &[0; 4 * 4 * 4]);
    let tex = texture(&device, 32, 16);
    let px = [7u8; 8 * 8 * 4];
    for (x, y, w, h) in [(30, 0, 4, 4), (0, 14, 4, 4), (32, 0, 1, 1), (u32::MAX, 0, 1, 1), (0, u32::MAX, 1, 1)] {
        st.write_texture_rect(&tex, x, y, w, h, &px);
    }
    // Rows from 15: two rows of 32 texels reach past the 16-row texture.
    st.write_texture_rows(&tex, 15, &[7; 32 * 4 * 2]);
    assert!(!st.is_pending(), "nothing staged");
    assert_eq!(st.stats().writes, 0);
    st.write_texture_rect(&tex, 28, 12, 4, 4, &px);
    assert!(st.is_pending(), "a rectangle at the far corner stages");
    flush_and_wait(&device, &queue, &st);
    assert_eq!(st.stats().writes, 1);
}

/// Row strides, buffer sizes and unpadding can't overflow or read past the data.
#[test]
fn row_math_saturates_and_unpad_stops_at_the_data() {
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let max = u32::MAX / align * align;
    assert_eq!(padded_row_bytes(u32::MAX, 4), max, "saturates to the largest aligned stride");
    assert_eq!(padded_row_bytes(u32::MAX / 4 + 1, 4), max);
    assert_eq!(padded_row_bytes(64, 4), 256, "unchanged where it fits");
    let data = [1u8, 2, 3, 4, 9, 9, 9, 9, 5, 6];
    assert_eq!(unpad_rows(&data, 4, 3, 8), [1, 2, 3, 4], "the second row isn't whole: stops there");
    assert_eq!(unpad_rows(&data, 4, u32::MAX, u32::MAX), [1, 2, 3, 4]);
    assert!(unpad_rows(&data, usize::MAX, 2, 8).is_empty());
}

/// Growing to a count past the largest power of two keeps the count, and the buffer's size
/// saturates instead of wrapping to a small buffer: the device refuses it as a validation error.
#[test]
fn grow_buffer_past_the_largest_power_of_two_saturates() {
    let Some((device, _queue)) = gpu() else { return };
    let mut grow = GrowBuffer::new(&device, "grow test", wgpu::BufferUsages::STORAGE, 16, 4, 64);
    let count = (usize::MAX >> 1) + 2;
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    assert!(grow.ensure(&device, count));
    let err = block_on(scope.pop());
    assert_eq!(grow.capacity(), count);
    assert!(err.is_some(), "a buffer of saturated size is refused");
}

/// `trim_oversized()` trims large 1-2 MiB normal free chunks down to `IDLE_KEEP_CHUNKS` /
/// `IDLE_KEEP_BYTES` (2 chunks, 512 KiB total, keeping the smallest chunks first) so the next
/// small frame still allocates zero chunks, even when a 2 MiB chunk was already sitting in `free`
/// ahead of a returning 128 KiB chunk in `returned`.
#[test]
fn trim_oversized_trims_normal_free_chunks_to_idle_floor_keeping_smallest() {
    let Some((device, queue)) = gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging idle trim buf"),
        size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let big_2m = vec![0xAAu8; 2 << 20];
    let med_256k = vec![0xBBu8; 256 << 10];
    let small_4k = vec![0xCCu8; 4096];

    // Case 1: 2 MiB already in `free`, plus a 128 KiB chunk waiting in `returned`.
    let st = Staging::new(&device, &queue);
    let mut enc1 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &big_2m);
    st.flush(&mut enc1);
    let mut enc2 = device.create_command_encoder(&Default::default());
    st.write_buffer(&buf, 0, &small_4k);
    st.flush(&mut enc2);
    queue.submit([enc1.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    // Move the 2 MiB chunk into `free` before the 128 KiB chunk returns.
    assert_eq!(kept_normal_bytes(&st), 2 << 20);
    queue.submit([enc2.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    st.trim_oversized();
    assert_eq!(kept_normal_bytes(&st), CHUNK, "2 MiB chunk dropped while returning 128 KiB chunk stays warm");
    let before = st.stats().chunks;
    st.write_buffer(&buf, 0, &small_4k);
    flush_and_wait(&device, &queue, &st);
    assert_eq!(st.stats().chunks, before, "next small write reuses warm 128 KiB chunk with 0 allocs");

    // Case 2: three small/medium chunks (128 KiB + 256 KiB + 256 KiB = 640 KiB) trim to the
    // two smallest (128 KiB + 256 KiB = 384 KiB <= IDLE_KEEP_BYTES, 2 <= IDLE_KEEP_CHUNKS).
    let st2 = Staging::new(&device, &queue);
    let mut e1 = device.create_command_encoder(&Default::default());
    st2.write_buffer(&buf, 0, &med_256k);
    st2.flush(&mut e1);
    let mut e2 = device.create_command_encoder(&Default::default());
    st2.write_buffer(&buf, 0, &med_256k);
    st2.flush(&mut e2);
    let mut e3 = device.create_command_encoder(&Default::default());
    st2.write_buffer(&buf, 0, &small_4k);
    st2.flush(&mut e3);
    queue.submit([e1.finish(), e2.finish(), e3.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    st2.trim_oversized();
    let (count, bytes) = {
        let s = st2.lock();
        (s.free.len(), s.free.iter().map(|c| c.buffer.size()).sum::<u64>())
    };
    assert_eq!((count, bytes), (2, CHUNK + (256 << 10)));

    // Case 3: oversized pool is `Pooled` while `free` holds a stale 2 MiB chunk and `returned`
    // holds a 128 KiB warm chunk; evicting oversized must drop the 2 MiB chunk and keep 128 KiB.
    let buf_big = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging idle trim oversized buf"),
        size: 8 << 20,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let big_8m = vec![0xDDu8; 8 << 20];
    let st3 = Staging::new(&device, &queue);
    // Arm oversized pool (`SeenOnce` -> `Pooled` with one 8 MiB chunk retained).
    for _ in 0..2 {
        st3.write_buffer(&buf_big, 0, &big_8m);
        flush_and_wait(&device, &queue, &st3);
    }
    assert_eq!(kept_oversized(&st3), (1, 8 << 20));
    // Encode 2 MiB and 128 KiB separately; park 2 MiB in `free`, then leave 128 KiB in `returned`.
    let mut e_big = device.create_command_encoder(&Default::default());
    st3.write_buffer(&buf, 0, &big_2m);
    st3.flush(&mut e_big);
    let mut e_small = device.create_command_encoder(&Default::default());
    st3.write_buffer(&buf, 0, &small_4k);
    st3.flush(&mut e_small);
    queue.submit([e_big.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    assert_eq!(kept_normal_bytes(&st3), 2 << 20);
    queue.submit([e_small.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    // Pool is active (`IdleCounting`), so `Event::Trim` takes the `Effect::Evict` arm.
    assert!(matches!(st3.lock().oversized, oversized::State::IdleCounting { .. }));

    st3.trim_oversized();
    assert_eq!(kept_oversized(&st3), (0, 0), "oversized chunk evicted");
    assert_eq!(
        kept_normal_bytes(&st3),
        CHUNK,
        "returning 128 KiB chunk survives oversized eviction despite stale 2 MiB chunk in free",
    );

    // Case 4: `returned` holds `[2 MiB, 128 KiB]` in FIFO order with `free` empty; `trim_oversized`
    // drops the 2 MiB chunk directly and preserves the 128 KiB chunk.
    let st4 = Staging::new(&device, &queue);
    let mut f_big = device.create_command_encoder(&Default::default());
    st4.write_buffer(&buf, 0, &big_2m);
    st4.flush(&mut f_big);
    let mut f_small = device.create_command_encoder(&Default::default());
    st4.write_buffer(&buf, 0, &small_4k);
    st4.flush(&mut f_small);
    // Submit sequentially and poll each so FIFO channel order is guaranteed to be [2 MiB, 128 KiB].
    queue.submit([f_big.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    queue.submit([f_small.finish()]);
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();

    st4.trim_oversized();
    assert_eq!(
        kept_normal_bytes(&st4),
        CHUNK,
        "128 KiB chunk queued behind 2 MiB chunk in returned is preserved",
    );
}

/// Back-to-back `write_texture_rect` calls start at 512-byte aligned buffer offsets
/// (`D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`), even when the prior texture upload is only
/// 256 bytes (one padded row), avoiding temporary D3D12 intermediate copy buffers.
#[test]
fn write_texture_rect_aligns_buffer_offsets_to_512_bytes() {
    let Some((device, queue)) = gpu() else { return };
    let tex = texture(&device, 64, 4);
    let one_row = vec![0x5Au8; 64 * 4]; // 256 bytes (ROW_ALIGN, not 512)
    let st = Staging::new(&device, &queue);
    st.write_texture_rect(&tex, 0, 0, 64, 1, &one_row);
    st.write_texture_rect(&tex, 0, 1, 64, 1, &one_row);
    st.write_texture_rect(&tex, 0, 2, 64, 1, &one_row);
    {
        let s = st.lock();
        assert_eq!(s.pending.len(), 3);
        let offset_of = |p: &Pending| match p {
            Pending::Write { offset, .. } => *offset,
            Pending::CopyTexture { .. } => panic!("expected Write"),
        };
        assert_eq!(offset_of(&s.pending[0]), 0);
        assert_eq!(offset_of(&s.pending[1]), 512);
        assert_eq!(offset_of(&s.pending[2]), 1024);
        for p in &s.pending {
            assert_eq!(offset_of(p) % TEX_OFFSET_ALIGN, 0);
        }
    }
    flush_and_wait(&device, &queue, &st);
}

#[test]
fn copy_texture_rows_preserves_fifo_order_between_staged_writes() {
    let Some((device, queue)) = gpu() else { return };
    let make_copyable = |h: u32| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("copyable staging texture"),
            size: wgpu::Extent3d { width: 64, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let old = make_copyable(2);
    let grown = make_copyable(4);
    let st = Staging::new(&device, &queue);
    let row0 = vec![0xAAu8; 64 * 4];
    let row1 = vec![0xBBu8; 64 * 4];
    let row2 = vec![0xCCu8; 64 * 4];
    st.write_texture_rect(&old, 0, 0, 64, 1, &row0);
    st.write_texture_rect(&old, 0, 1, 64, 1, &row1);
    st.copy_texture_rows(&old, &grown, 2);
    st.write_texture_rect(&grown, 0, 2, 64, 1, &row2);
    {
        let s = st.lock();
        assert!(s.has_pending_texture(&old));
        assert!(s.has_pending_texture(&grown));
    }
    flush_and_wait(&device, &queue, &st);

    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("copy_texture_rows readback"),
        size: 64 * 4 * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        grown.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None },
        },
        wgpu::Extent3d { width: 64, height: 4, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = readback.slice(..);
    slice.map_async(wgpu::MapMode::Read, |_| {});
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let got = slice.get_mapped_range().expect("mapped readback");
    assert_eq!(&got[0..256], &row0[..]);
    assert_eq!(&got[256..512], &row1[..]);
    assert_eq!(&got[512..768], &row2[..]);
    assert_eq!(&got[768..1024], &[0u8; 256]);
}

#[test]
fn copy_only_record_clears_busy_and_tracks_dropped_encoder_loss() {
    let Some((device, queue)) = gpu() else { return };
    let make_copyable = |h: u32| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: Some("copy-only staging test"),
            size: wgpu::Extent3d { width: 64, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    };
    let old = make_copyable(2);
    let grown = make_copyable(4);
    let st = Staging::new(&device, &queue);
    st.copy_texture_rows(&old, &grown, 2);
    assert!(st.busy());

    let before_lost = st.lost();
    {
        let mut enc = device.create_command_encoder(&Default::default());
        st.record(&mut enc);
        assert!(!st.busy(), "copy-only record must clear busy once pending is drained");
        // Drop encoder without submitting: LostGuard must increment `lost()`.
    }
    assert_eq!(st.lost(), before_lost + 1, "dropped unsubmitted copy-only record must increment lost()");

    // Verify flush() with empty pending & active clears a stale busy flag safely.
    let mut enc = device.create_command_encoder(&Default::default());
    st.flush(&mut enc);
    assert!(!st.busy());
}

#[test]
fn grow_buffer_shrink_if_oversized_recreates_at_4x_hysteresis() {
    let Some((device, _queue)) = gpu() else { return };
    let stride = 128usize;
    let min_bytes = 256 * stride as u64;
    let mut buf = GrowBuffer::new(
        &device,
        "shrink test",
        wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        stride,
        256,
        0,
    );
    assert_eq!(buf.capacity(), 256);
    assert!(!buf.shrink_if_oversized(&device, 0, min_bytes), "already at floor");

    assert!(buf.ensure(&device, 16_000));
    assert_eq!(buf.capacity(), 16_384);
    assert_eq!(buf.buffer().size(), 16_384 * 128);

    // Within 4x hysteresis (5000 items = 640 KiB, 4x = 2.5 MiB > 2 MiB): no shrink.
    assert!(!buf.shrink_if_oversized(&device, 5_000 * 128, min_bytes));
    assert_eq!(buf.capacity(), 16_384);

    // Active usage drops to 2000 items (256_000 B, 4x <= 2 MiB): shrinks to 2048 items (256 KiB).
    assert!(buf.shrink_if_oversized(&device, 2_000 * 128, min_bytes));
    assert_eq!(buf.capacity(), 2_048);
    assert_eq!(buf.buffer().size(), 2_048 * 128);
    // Repeated call at the same usage does not thrash.
    assert!(!buf.shrink_if_oversized(&device, 2_000 * 128, min_bytes));

    // Empty usage shrinks down to the 256-item (32 KiB) floor.
    assert!(buf.shrink_if_oversized(&device, 0, min_bytes));
    assert_eq!(buf.capacity(), 256);
    assert_eq!(buf.buffer().size(), min_bytes);
}

/// Active normal-ring hysteresis trims excess burst chunks down to `ACTIVE_SMALL_KEEP_BYTES`
/// (1 MiB) after 4 consecutive `<= 128 KiB` flushes, resets on `> 128 KiB`, and keeps `IDLE_KEEP_BYTES`.
#[test]
fn active_small_flushes_trim_normal_ring_after_hysteresis() {
    let Some((device, queue)) = gpu() else { return };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("staging active small trim buf"), size: 2 << 20,
        usage: wgpu::BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let (s4k, s256k, s512k, s1m) = (vec![1u8; 4096], vec![2u8; 256 << 10], vec![3u8; 512 << 10], vec![4u8; 1 << 20]);
    let st = Staging::new(&device, &queue);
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
    assert_eq!(kept_normal_bytes(&st), burst_bytes);
    let run = |data: &[u8]| { st.write_buffer(&buf, 0, data); flush_and_wait(&device, &queue, &st); };
    // 3 small flushes keep 2 MiB headroom; an interleaved > 128 KiB flush resets the counter.
    for _ in 0..(ring::ACTIVE_SMALL_FLUSHES - 1) { run(&s4k); }
    assert_eq!(kept_normal_bytes(&st), burst_bytes);
    run(&s256k);
    for _ in 0..(ring::ACTIVE_SMALL_FLUSHES - 1) { run(&s4k); }
    assert_eq!(kept_normal_bytes(&st), burst_bytes, "interleaved > 128 KiB flush resets counter");
    // 4th consecutive small flush drops the 1 MiB chunk and keeps [512 KiB, 128 KiB] <= 1 MiB.
    run(&s4k);
    assert_eq!(kept_normal_bytes(&st), (512 << 10) + CHUNK);
    let chunks_warm = st.stats().chunks;
    run(&s4k);
    assert_eq!(st.stats().chunks, chunks_warm, "smallest-fitting 128 KiB chunk reused with 0 allocs");
    st.trim_oversized();
    assert_eq!(kept_normal_bytes(&st), CHUNK, "trim_oversized still enforces IDLE_KEEP_BYTES");
}
