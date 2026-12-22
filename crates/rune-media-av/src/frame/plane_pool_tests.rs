//! Cross-platform unit tests for [`PlaneBufferPool`] and [`PooledByteFrame`].

#![forbid(unsafe_code)]

use super::plane_pool::{
    FramePoolKey, MAX_OVERSIZE_FACTOR, MAX_POOLED_BYTES, MAX_POOLED_PLANES, PlaneBufferPool,
    PooledByteFrame,
};
use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, Orient};

fn bgra_key(width: u32, height: u32) -> FramePoolKey {
    FramePoolKey {
        width,
        height,
        format: Format::Bgra,
    }
}

fn make_bgra(pool: &PlaneBufferPool, width: u32, height: u32, fill: u8) -> PooledByteFrame {
    let total = (width as usize) * (height as usize) * 4;
    let ([mut out, _], recycler) = pool.acquire_frame(bgra_key(width, height), [total, 0]);
    out.clear();
    out.resize(total, fill);
    PooledByteFrame::new(
        ByteFrame::new(
            width,
            height,
            Format::Bgra,
            ColorInfo::default(),
            [out, Vec::new()],
        ),
        recycler,
    )
}

#[test]
fn checkout_return_on_drop_and_reuse_preserves_pointer_and_capacity() {
    assert_eq!(MAX_POOLED_PLANES, 8);
    assert_eq!(MAX_POOLED_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_OVERSIZE_FACTOR, 2);

    let pool = PlaneBufferPool::new();
    let f0 = make_bgra(&pool, 8, 4, 0xAA);
    let ptr0 = f0.as_frame().planes[0].as_ptr().addr();
    let cap0 = f0.as_frame().planes[0].capacity();
    assert_eq!(pool.pooled_planes(), 0);
    drop(f0);
    assert_eq!(pool.pooled_planes(), 1);
    assert_eq!(pool.pooled_bytes(), cap0);

    let f1 = make_bgra(&pool, 8, 4, 0x55);
    assert_eq!(f1.as_frame().planes[0].as_ptr().addr(), ptr0);
    assert_eq!(f1.as_frame().planes[0].capacity(), cap0);
    assert!(f1.as_frame().planes[0].iter().all(|&b| b == 0x55));
    assert!(f1.as_frame().planes[1].is_empty());
    drop(f1);
    assert_eq!(pool.pooled_planes(), 1);
}

#[test]
fn capacity_cap_and_resolution_change_evict_old_buffers() {
    let capped = PlaneBufferPool::with_limits(2, 1024);
    let frames: Vec<_> = (0..4).map(|i| make_bgra(&capped, 4, 4, i)).collect();
    assert_eq!(capped.pooled_planes(), 0);
    drop(frames);
    assert_eq!(capped.pooled_planes(), 2);

    let pool = PlaneBufferPool::new();
    let large_in_flight = make_bgra(&pool, 64, 64, 1);
    let large_idle = make_bgra(&pool, 64, 64, 2);
    let large_cap = large_idle.as_frame().planes[0].capacity();
    drop(large_idle);
    assert_eq!(pool.pooled_bytes(), large_cap);

    let small = make_bgra(&pool, 16, 16, 3);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
    drop(large_in_flight);
    assert_eq!(pool.pooled_planes(), 0);
    let small_cap = small.as_frame().planes[0].capacity();
    drop(small);
    assert_eq!(pool.pooled_planes(), 1);
    assert_eq!(pool.pooled_bytes(), small_cap);

    // Format change at identical dimensions resets generation and drops idle buffers.
    let nv12_key = FramePoolKey {
        width: 16,
        height: 16,
        format: Format::Nv12Video,
    };
    let ([mut y, mut uv], recycler) = pool.acquire_frame(nv12_key, [256, 128]);
    assert_eq!(pool.pooled_planes(), 0);
    y.clear();
    y.resize(256, 7);
    uv.clear();
    uv.resize(128, 128);
    drop(PooledByteFrame::new(
        ByteFrame::new(16, 16, Format::Nv12Video, ColorInfo::default(), [y, uv]),
        recycler,
    ));
    assert_eq!(pool.pooled_planes(), 2);

    pool.close();
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
    let after_close = make_bgra(&pool, 4, 4, 9);
    drop(after_close);
    assert_eq!(pool.pooled_planes(), 0);
}

#[test]
fn push_oriented_to_recycles_upright_and_rotated_packed_frames() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();

    for orient in [
        Orient::UP,
        Orient::ROTATE_90_CW,
        Orient::ROTATE_180,
        Orient::ROTATE_270_CW,
    ] {
        let f0 = make_bgra(&pool, 4, 4, 0x11);
        let ptr0 = f0.as_frame().planes[0].as_ptr().addr();
        f0.push_oriented_to(&surface, 1, orient).unwrap();
        assert_eq!(surface.latest().unwrap().orient, orient);
        assert!(surface.latest_video_frame().unwrap().as_bytes().is_some());
        surface.clear();
        assert_eq!(pool.pooled_planes(), 1);

        let f1 = make_bgra(&pool, 4, 4, 0x22);
        assert_eq!(f1.as_frame().planes[0].as_ptr().addr(), ptr0);
        drop(f1);
        assert_eq!(pool.pooled_planes(), 1);
    }

    // Rotated biplanar NV12 preserves `orient` cleanly via the unrecycled oriented fallback.
    let nv12_pool = PlaneBufferPool::new();
    let nv12_key = FramePoolKey {
        width: 4,
        height: 4,
        format: Format::Nv12Video,
    };
    let ([mut y, mut uv], recycler) = nv12_pool.acquire_frame(nv12_key, [16, 8]);
    y.clear();
    y.resize(16, 10);
    uv.clear();
    uv.resize(8, 128);
    let nv12 = PooledByteFrame::new(
        ByteFrame::new(4, 4, Format::Nv12Video, ColorInfo::default(), [y, uv]),
        recycler,
    );
    nv12.push_oriented_to(&surface, 2, Orient::ROTATE_90_CW)
        .unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::ROTATE_90_CW);
    surface.clear();
    assert_eq!(nv12_pool.pooled_planes(), 0);
}

#[test]
fn try_acquire_reuses_and_returns_err_on_overflow() {
    let pool = PlaneBufferPool::new();
    let ([p0, empty0], recycler0) = pool.try_acquire(bgra_key(4, 4), [64, 0]).unwrap();
    let ptr0 = p0.as_ptr().addr();
    let cap0 = p0.capacity();
    assert!(cap0 >= 64);
    assert_eq!(empty0.capacity(), 0);
    recycler0.recycle([p0, empty0]);
    assert_eq!(pool.pooled_planes(), 1);

    let ([p1, empty1], recycler1) = pool.try_acquire(bgra_key(4, 4), [64, 0]).unwrap();
    assert_eq!(p1.as_ptr().addr(), ptr0);
    assert_eq!(p1.capacity(), cap0);
    assert_eq!(empty1.capacity(), 0);
    recycler1.recycle([p1, empty1]);

    assert!(pool.try_acquire(bgra_key(4, 4), [usize::MAX, 0]).is_err());
    assert!(pool.try_acquire(bgra_key(4, 4), [0, usize::MAX]).is_err());
    assert!(pool.try_acquire(bgra_key(4, 4), [64, usize::MAX]).is_err());
    assert_eq!(pool.pooled_planes(), 0);
}

#[test]
fn try_acquire_single_plane_bgra_reuses_buffer_and_len_via_push_oriented_to() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();
    let key = FramePoolKey { width: 5, height: 3, format: Format::Bgra };
    let len = 5 * 3 * 4;

    let ([mut p0, empty0], recycler0) = pool.try_acquire(key, [len, 0]).unwrap();
    assert_eq!(p0.len(), 0);
    assert!(p0.capacity() >= len);
    assert_eq!(empty0.capacity(), 0);
    p0.resize(len, 0x3A);
    let ptr0 = p0.as_ptr().addr();
    let cap0 = p0.capacity();
    PooledByteFrame::new(ByteFrame::new(5, 3, Format::Bgra, ColorInfo::default(), [p0, empty0]), recycler0)
        .push_oriented_to(&surface, 1, Orient::ROTATE_90_CW)
        .unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::ROTATE_90_CW);
    surface.clear();
    assert_eq!(pool.pooled_planes(), 1);
    assert_eq!(pool.pooled_bytes(), cap0);

    let ([mut p1, empty1], recycler1) = pool.try_acquire(key, [len, 0]).unwrap();
    assert_eq!(p1.as_ptr().addr(), ptr0);
    assert_eq!(p1.capacity(), cap0);
    assert_eq!(p1.len(), len);
    assert_eq!(empty1.capacity(), 0);
    p1.fill(0xC5);
    PooledByteFrame::new(ByteFrame::new(5, 3, Format::Bgra, ColorInfo::default(), [p1, empty1]), recycler1)
        .push_oriented_to(&surface, 2, Orient::UP)
        .unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::UP);
    assert!(surface.latest_video_frame().unwrap().as_bytes().is_some());
    surface.clear();
    assert_eq!(pool.pooled_planes(), 1);

    pool.close();
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn multi_thread_return_and_reuse() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PlaneBufferPool>();
    assert_send_sync::<PooledByteFrame>();

    let pool = std::sync::Arc::new(PlaneBufferPool::with_limits(4, 64 * 1024));
    // Acquire all four frames before spawning so no worker can recycle a buffer before the next
    // checkout completes.
    let frames: Vec<_> = (0..4u8).map(|i| make_bgra(&pool, 8, 8, i)).collect();
    let ptrs: Vec<_> = frames
        .iter()
        .map(|frame| frame.as_frame().planes[0].as_ptr().addr())
        .collect();
    assert_eq!(pool.pooled_planes(), 0);
    let handles: Vec<_> = frames
        .into_iter()
        .enumerate()
        .map(|(i, frame)| {
            std::thread::spawn(move || {
                assert_eq!(frame.as_frame().planes[0][0], i as u8);
                drop(frame);
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    assert_eq!(pool.pooled_planes(), 4);

    let reused = make_bgra(&pool, 8, 8, 0xFF);
    assert!(ptrs.contains(&reused.as_frame().planes[0].as_ptr().addr()));
    drop(reused);

    // Dropping the pool while a frame lives on another thread leaves cleanup safe and leak-free.
    let survivor = make_bgra(&pool, 8, 8, 0x77);
    drop(pool);
    std::thread::spawn(move || drop(survivor)).join().unwrap();
}
