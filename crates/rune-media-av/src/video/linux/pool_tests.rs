use super::caps::{
    GstPixelFormat, NegotiatedCaps, PlaneLayout, unpack_video_frame, unpack_video_frame_pooled,
};
use crate::frame::plane_pool::{
    FramePoolKey, MAX_OVERSIZE_FACTOR, MAX_POOLED_BYTES, MAX_POOLED_PLANES, PlaneBufferPool,
};
use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, NativeSurface, Transfer};

fn nv12_caps(width: u32, height: u32) -> NegotiatedCaps {
    NegotiatedCaps {
        width,
        height,
        format: GstPixelFormat::Nv12,
        full_range: false,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        frame_duration: None,
    }
}

fn bgra_caps(width: u32, height: u32, format: GstPixelFormat) -> NegotiatedCaps {
    NegotiatedCaps {
        width,
        height,
        format,
        full_range: true,
        color: ColorInfo::default(),
        frame_duration: None,
    }
}

fn fill_pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len).map(|i| seed.wrapping_add((i.wrapping_mul(31)) as u8)).collect()
}

fn make_nv12_buffer(
    w: usize,
    h: usize,
    offset: usize,
    y_stride: usize,
    uv_stride: usize,
    seed: u8,
) -> (Vec<u8>, [PlaneLayout; 2], Vec<u8>, Vec<u8>) {
    let uv_h = h / 2;
    let y_tight = fill_pattern(w * h, seed);
    let uv_tight = fill_pattern(w * uv_h, seed.wrapping_add(101));
    let y_offset = offset;
    let uv_offset = y_offset + y_stride * h;
    let mut raw = vec![0xEEu8; uv_offset + uv_stride * uv_h];
    for row in 0..h {
        let dst = y_offset + row * y_stride;
        raw[dst..dst + w].copy_from_slice(&y_tight[row * w..(row + 1) * w]);
    }
    for row in 0..uv_h {
        let dst = uv_offset + row * uv_stride;
        raw[dst..dst + w].copy_from_slice(&uv_tight[row * w..(row + 1) * w]);
    }
    let layouts = [
        PlaneLayout { offset: y_offset, stride: y_stride },
        PlaneLayout { offset: uv_offset, stride: uv_stride },
    ];
    (raw, layouts, y_tight, uv_tight)
}

#[test]
fn steady_state_reuse_preserves_pointer_and_capacity_across_frames_and_stride_changes() {
    assert_eq!(MAX_POOLED_PLANES, 8);
    assert_eq!(MAX_POOLED_BYTES, 64 * 1024 * 1024);
    assert_eq!(MAX_OVERSIZE_FACTOR, 2);

    let pool = PlaneBufferPool::new();
    let caps = nv12_caps(16, 8);
    let (raw0, layouts0, y0, uv0) = make_nv12_buffer(16, 8, 0, 16, 16, 1);
    let f0 = unpack_video_frame_pooled(&caps, &raw0, &layouts0, &pool).unwrap();
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(f0.as_frame().planes[0], y0);
    assert_eq!(f0.as_frame().planes[1], uv0);
    let y_ptr = f0.as_frame().planes[0].as_ptr().addr();
    let y_cap = f0.as_frame().planes[0].capacity();
    let uv_ptr = f0.as_frame().planes[1].as_ptr().addr();
    let uv_cap = f0.as_frame().planes[1].capacity();
    assert_ne!(y_ptr, uv_ptr);
    drop(f0);
    assert_eq!(pool.pooled_planes(), 2);
    assert_eq!(pool.pooled_bytes(), y_cap + uv_cap);

    // Alternating tight and padded strides (with non-zero offsets) at the same resolution reuse the
    // exact same packed Y and UV allocations and match unpooled output byte-for-byte.
    for i in 1u8..=20 {
        let padded = (i & 1) == 1;
        let offset = if padded { 7 } else { 0 };
        let y_stride = if padded { 32 } else { 16 };
        let uv_stride = if padded { 24 } else { 16 };
        let (raw, layouts, y_exp, uv_exp) =
            make_nv12_buffer(16, 8, offset, y_stride, uv_stride, i.wrapping_mul(17));
        let pooled = unpack_video_frame_pooled(&caps, &raw, &layouts, &pool).unwrap();
        let unpooled = unpack_video_frame(&caps, &raw, &layouts).unwrap();
        assert_eq!(pooled.as_frame().planes[0].as_ptr().addr(), y_ptr);
        assert_eq!(pooled.as_frame().planes[0].capacity(), y_cap);
        assert_eq!(pooled.as_frame().planes[1].as_ptr().addr(), uv_ptr);
        assert_eq!(pooled.as_frame().planes[1].capacity(), uv_cap);
        assert_eq!(pooled.as_frame().planes[0], y_exp);
        assert_eq!(pooled.as_frame().planes[1], uv_exp);
        assert_eq!(pooled.as_frame().planes, unpooled.planes);
        assert_eq!(pool.pooled_planes(), 0);
        drop(pooled);
        assert_eq!(pool.pooled_planes(), 2);
        assert_eq!(pool.pooled_bytes(), y_cap + uv_cap);
    }
}

#[test]
fn pooled_unpack_is_byte_exact_for_bgra_bgrx_rgba_rgbx_p010_and_odd_nv12() {
    for fmt in [
        GstPixelFormat::Bgra,
        GstPixelFormat::Bgrx,
        GstPixelFormat::Rgba,
        GstPixelFormat::Rgbx,
    ] {
        let pool = PlaneBufferPool::new();
        let caps = bgra_caps(4, 3, fmt);
        // Tight stride = 16, padded stride = 24, offset = 5.
        let tight = fill_pattern(16 * 3 + 5, 11);
        let tight_layout = [PlaneLayout { offset: 5, stride: 16 }];
        let mut padded = vec![0xAAu8; 5 + 24 * 3];
        for row in 0..3 {
            padded[5 + row * 24..5 + row * 24 + 16]
                .copy_from_slice(&tight[5 + row * 16..5 + (row + 1) * 16]);
        }
        let padded_layout = [PlaneLayout { offset: 5, stride: 24 }];

        let f_tight = unpack_video_frame_pooled(&caps, &tight, &tight_layout, &pool).unwrap();
        let ref_tight = unpack_video_frame(&caps, &tight, &tight_layout).unwrap();
        assert_eq!(f_tight.as_frame().planes[0], ref_tight.planes[0]);
        assert!(f_tight.as_frame().planes[1].is_empty());
        let ptr = f_tight.as_frame().planes[0].as_ptr().addr();
        let cap = f_tight.as_frame().planes[0].capacity();
        drop(f_tight);

        let f_padded = unpack_video_frame_pooled(&caps, &padded, &padded_layout, &pool).unwrap();
        assert_eq!(f_padded.as_frame().planes[0].as_ptr().addr(), ptr);
        assert_eq!(f_padded.as_frame().planes[0].capacity(), cap);
        assert_eq!(f_padded.as_frame().planes[0], ref_tight.planes[0]);
        drop(f_padded);
        assert_eq!(pool.pooled_planes(), 1);
    }

    // P010 tight vs padded reuse (row_bytes = width * 2 = 8).
    let p010_pool = PlaneBufferPool::new();
    let p010_caps = NegotiatedCaps {
        width: 4,
        height: 4,
        format: GstPixelFormat::P010,
        full_range: true,
        color: ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 },
        frame_duration: None,
    };
    let y_bytes = fill_pattern(8 * 4, 3);
    let uv_bytes = fill_pattern(8 * 2, 77);
    let mut p010_padded = vec![0xCCu8; 16 * 4 + 16 * 2];
    for r in 0..4 {
        p010_padded[r * 16..r * 16 + 8].copy_from_slice(&y_bytes[r * 8..(r + 1) * 8]);
    }
    for r in 0..2 {
        p010_padded[64 + r * 16..64 + r * 16 + 8].copy_from_slice(&uv_bytes[r * 8..(r + 1) * 8]);
    }
    let p010_layouts = [PlaneLayout { offset: 0, stride: 16 }, PlaneLayout { offset: 64, stride: 16 }];
    let p1 = unpack_video_frame_pooled(&p010_caps, &p010_padded, &p010_layouts, &p010_pool).unwrap();
    assert_eq!(p1.as_frame().format, Format::P010Full);
    assert_eq!(p1.as_frame().planes[0], y_bytes);
    assert_eq!(p1.as_frame().planes[1], uv_bytes);
    let (py, puv) = (p1.as_frame().planes[0].as_ptr().addr(), p1.as_frame().planes[1].as_ptr().addr());
    drop(p1);
    let mut p010_tight = Vec::new();
    p010_tight.extend_from_slice(&y_bytes);
    p010_tight.extend_from_slice(&uv_bytes);
    let tight_layouts = [PlaneLayout { offset: 0, stride: 8 }, PlaneLayout { offset: 32, stride: 8 }];
    let p2 = unpack_video_frame_pooled(&p010_caps, &p010_tight, &tight_layouts, &p010_pool).unwrap();
    assert_eq!(p2.as_frame().planes[0].as_ptr().addr(), py);
    assert_eq!(p2.as_frame().planes[1].as_ptr().addr(), puv);
    assert_eq!(p2.as_frame().planes[0], y_bytes);
    assert_eq!(p2.as_frame().planes[1], uv_bytes);
    drop(p2);

    // Odd NV12 -> packed BGRA reuse.
    let odd_pool = PlaneBufferPool::new();
    let odd_caps = nv12_caps(3, 3);
    let odd_raw = vec![200u8; 4 * 3 + 4 * 2];
    let odd_layouts = [PlaneLayout { offset: 0, stride: 4 }, PlaneLayout { offset: 12, stride: 4 }];
    let o1 = unpack_video_frame_pooled(&odd_caps, &odd_raw, &odd_layouts, &odd_pool).unwrap();
    let o_ref = unpack_video_frame(&odd_caps, &odd_raw, &odd_layouts).unwrap();
    assert_eq!(o1.as_frame().planes, o_ref.planes);
    let o_ptr = o1.as_frame().planes[0].as_ptr().addr();
    drop(o1);
    let o2 = unpack_video_frame_pooled(&odd_caps, &odd_raw, &odd_layouts, &odd_pool).unwrap();
    assert_eq!(o2.as_frame().planes[0].as_ptr().addr(), o_ptr);
    assert_eq!(o2.as_frame().planes, o_ref.planes);
}

#[test]
fn native_surface_recycles_only_after_last_video_frame_handle_drops_and_on_error() {
    let pool = PlaneBufferPool::new();
    let surface = NativeSurface::new();
    let caps = nv12_caps(8, 4);

    let (raw1, layouts1, y1, _) = make_nv12_buffer(8, 4, 0, 8, 8, 10);
    let f1 = unpack_video_frame_pooled(&caps, &raw1, &layouts1, &pool).unwrap();
    let y1_ptr = f1.as_frame().planes[0].as_ptr().addr();
    let y1_cap = f1.as_frame().planes[0].capacity();
    let uv1_ptr = f1.as_frame().planes[1].as_ptr().addr();
    let uv1_cap = f1.as_frame().planes[1].capacity();
    f1.push_to(&surface, 1).unwrap();
    assert_eq!(pool.pooled_planes(), 0);

    let pinned = surface.latest_video_frame().unwrap();
    let (raw2, layouts2, _, _) = make_nv12_buffer(8, 4, 0, 8, 8, 20);
    let f2 = unpack_video_frame_pooled(&caps, &raw2, &layouts2, &pool).unwrap();
    assert_ne!(f2.as_frame().planes[0].as_ptr().addr(), y1_ptr);
    let y2_cap = f2.as_frame().planes[0].capacity();
    let uv2_cap = f2.as_frame().planes[1].capacity();
    f2.push_to(&surface, 2).unwrap();
    // Replaced in mailbox, but `pinned` still holds the `Arc<Frame>`.
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pinned.as_bytes().unwrap().planes[0], y1);

    drop(pinned);
    assert_eq!(pool.pooled_planes(), 2);
    assert_eq!(pool.pooled_bytes(), y1_cap + uv1_cap);

    let (raw3, layouts3, y3, uv3) = make_nv12_buffer(8, 4, 0, 8, 8, 30);
    let f3 = unpack_video_frame_pooled(&caps, &raw3, &layouts3, &pool).unwrap();
    assert_eq!(f3.as_frame().planes[0].as_ptr().addr(), y1_ptr);
    assert_eq!(f3.as_frame().planes[0].capacity(), y1_cap);
    assert_eq!(f3.as_frame().planes[1].as_ptr().addr(), uv1_ptr);
    assert_eq!(f3.as_frame().planes[1].capacity(), uv1_cap);
    assert_eq!(f3.as_frame().planes[0], y3);
    assert_eq!(f3.as_frame().planes[1], uv3);
    drop(f3);
    drop(surface);
    assert_eq!(pool.pooled_planes(), 4);
    assert_eq!(pool.pooled_bytes(), y1_cap + uv1_cap + y2_cap + uv2_cap);

    // Rejected push still returns its plane buffers to the pool.
    let err_pool = PlaneBufferPool::new();
    let err_surface = NativeSurface::new();
    let key = FramePoolKey { width: 2, height: 2, format: Format::Bgra };
    let ([mut p0, p1], recycler) = err_pool.acquire_frame(key, [16, 0]);
    p0.resize(4, 0); // wrong length for 2x2 BGRA (expects 16)
    let bad = ByteFrame {
        width: 2,
        height: 2,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [p0, p1],
    };
    let bad_cap = bad.planes[0].capacity();
    assert!(err_surface.push_bytes_with_recycler(bad, 99, recycler).is_err());
    assert_eq!(err_pool.pooled_planes(), 1);
    assert_eq!(err_pool.pooled_bytes(), bad_cap);
}

#[test]
fn pool_caps_bound_plane_count_and_total_bytes() {
    // Plane-count cap: 4 planes (2 NV12 frames).
    let count_pool = PlaneBufferPool::with_limits(4, 1024 * 1024);
    let caps = nv12_caps(8, 4);
    let (raw, layouts, _, _) = make_nv12_buffer(8, 4, 0, 8, 8, 1);
    let frames: Vec<_> = (0..5)
        .map(|_| unpack_video_frame_pooled(&caps, &raw, &layouts, &count_pool).unwrap())
        .collect();
    assert_eq!(count_pool.pooled_planes(), 0);
    drop(frames);
    assert_eq!(count_pool.pooled_planes(), 4);

    // Byte cap: 4x4 BGRA = 64 bytes/plane; cap at 128 bytes holds at most 2 planes.
    let byte_pool = PlaneBufferPool::with_limits(8, 128);
    let b_caps = bgra_caps(4, 4, GstPixelFormat::Bgra);
    let b_raw = vec![7u8; 64];
    let b_layout = [PlaneLayout { offset: 0, stride: 16 }];
    let b_frames: Vec<_> = (0..5)
        .map(|_| unpack_video_frame_pooled(&b_caps, &b_raw, &b_layout, &byte_pool).unwrap())
        .collect();
    drop(b_frames);
    assert!(byte_pool.pooled_planes() >= 1);
    assert!(byte_pool.pooled_planes() <= 2);
    assert!(byte_pool.pooled_bytes() <= 128);

    // A single plane exceeding `max_bytes` is never retained.
    let tiny_pool = PlaneBufferPool::with_limits(8, 32);
    let huge = unpack_video_frame_pooled(&b_caps, &b_raw, &b_layout, &tiny_pool).unwrap();
    drop(huge);
    assert_eq!(tiny_pool.pooled_planes(), 0);
    assert_eq!(tiny_pool.pooled_bytes(), 0);
}

#[test]
fn resolution_shrink_oversize_threshold_clear_close_and_error_isolation() {
    let pool = PlaneBufferPool::new();
    let large_caps = nv12_caps(32, 32); // Y = 1024, UV = 512
    let (large_raw, large_layouts, _, _) = make_nv12_buffer(32, 32, 0, 32, 32, 1);
    let large_in_flight =
        unpack_video_frame_pooled(&large_caps, &large_raw, &large_layouts, &pool).unwrap();
    let large_idle =
        unpack_video_frame_pooled(&large_caps, &large_raw, &large_layouts, &pool).unwrap();
    drop(large_idle);
    assert_eq!(pool.pooled_planes(), 2);

    // Malformed frame fails before touching the pool.
    let bad_caps = nv12_caps(8, 8);
    assert!(
        unpack_video_frame_pooled(
            &bad_caps,
            &[0u8; 4],
            &[PlaneLayout { offset: 0, stride: 8 }, PlaneLayout { offset: 64, stride: 8 }],
            &pool,
        )
        .is_err()
    );
    assert_eq!(pool.pooled_planes(), 2);

    // Resolution shrink clears idle buffers immediately (even when UV would equal 2x new Y).
    let small_caps = nv12_caps(16, 16); // Y = 256, UV = 128
    let (small_raw, small_layouts, _, _) = make_nv12_buffer(16, 16, 0, 16, 16, 2);
    let small = unpack_video_frame_pooled(&small_caps, &small_raw, &small_layouts, &pool).unwrap();
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // Late-dropping in-flight large frame is discarded rather than retained.
    drop(large_in_flight);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // Dropping the small frame populates the pool with only small buffers.
    let small_y_cap = small.as_frame().planes[0].capacity();
    let small_uv_cap = small.as_frame().planes[1].capacity();
    drop(small);
    assert_eq!(pool.pooled_planes(), 2);
    assert_eq!(pool.pooled_bytes(), small_y_cap + small_uv_cap);

    // Same-generation oversize guard (> 2x max_plane_bytes discarded, <= 2x retained).
    pool.clear();
    assert_eq!(pool.pooled_planes(), 0);
    let ok_buf = Vec::with_capacity(256 * MAX_OVERSIZE_FACTOR);
    let ok_cap = ok_buf.capacity();
    pool.return_plane(ok_buf);
    if ok_cap <= 256 * MAX_OVERSIZE_FACTOR {
        assert_eq!(pool.pooled_planes(), 1);
        assert_eq!(pool.pooled_bytes(), ok_cap);
    }
    pool.clear();
    let too_big = Vec::with_capacity(256 * MAX_OVERSIZE_FACTOR + 64);
    assert!(too_big.capacity() > 256 * MAX_OVERSIZE_FACTOR);
    pool.return_plane(too_big);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // `close()` clears idle buffers and rejects subsequent returns from in-flight frames.
    let live = unpack_video_frame_pooled(&small_caps, &small_raw, &small_layouts, &pool).unwrap();
    let idle = unpack_video_frame_pooled(&small_caps, &small_raw, &small_layouts, &pool).unwrap();
    drop(idle);
    assert_eq!(pool.pooled_planes(), 2);
    pool.close();
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
    drop(live);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // Dropping the pool while a frame is still alive lets the frame drop cleanly later.
    let ephemeral = PlaneBufferPool::new();
    let survivor =
        unpack_video_frame_pooled(&small_caps, &small_raw, &small_layouts, &ephemeral).unwrap();
    drop(ephemeral);
    drop(survivor);
}

#[test]
fn external_frame_transition_bumps_generation_drains_idle_and_discards_stale_frames() {
    let pool = PlaneBufferPool::new();
    assert_eq!(pool.generation(), 0);
    pool.on_external_frame();
    assert_eq!(pool.generation(), 0);
    assert_eq!(pool.pooled_planes(), 0);

    let caps = nv12_caps(32, 32);
    let (raw, layouts, _, _) = make_nv12_buffer(32, 32, 0, 32, 32, 5);
    let in_flight = unpack_video_frame_pooled(&caps, &raw, &layouts, &pool).unwrap();
    let idle = unpack_video_frame_pooled(&caps, &raw, &layouts, &pool).unwrap();
    drop(idle);
    let gen_cpu = pool.generation();
    assert_eq!(pool.pooled_planes(), 2);
    assert!(pool.pooled_bytes() > 0);

    // Switching to dmabuf bumps generation and drains idle buffers immediately.
    pool.on_external_frame();
    let gen_ext = pool.generation();
    assert_eq!(gen_ext, gen_cpu.wrapping_add(1));
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // Steady-state external frames are a no-op (no further generation bump).
    pool.on_external_frame();
    assert_eq!(pool.generation(), gen_ext);

    // Stale in-flight CPU frame from the prior generation is discarded on drop.
    drop(in_flight);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);

    // Returning to CPU playback resumes pooling; even with zero idle buffers, a subsequent
    // external-frame transition still invalidates an in-flight CPU frame.
    let resumed = unpack_video_frame_pooled(&caps, &raw, &layouts, &pool).unwrap();
    let gen_resumed = pool.generation();
    assert_eq!(gen_resumed, gen_ext.wrapping_add(1));
    drop(resumed);
    assert_eq!(pool.pooled_planes(), 2);

    let in_flight_only = unpack_video_frame_pooled(&caps, &raw, &layouts, &pool).unwrap();
    assert_eq!(pool.pooled_planes(), 0);
    pool.on_external_frame();
    assert_eq!(pool.generation(), gen_resumed.wrapping_add(1));
    drop(in_flight_only);
    assert_eq!(pool.pooled_planes(), 0);
    assert_eq!(pool.pooled_bytes(), 0);
}

#[test]
fn mapped_frame_spec_accepts_direct_formats_and_falls_back_for_swizzle_or_odd_nv12() {
    use super::mapped::mapped_frame_spec;
    use crate::native_surface::MappedPlane;

    // Even strided NV12 (video & full range).
    let nv12 = [PlaneLayout { offset: 8, stride: 16 }, PlaneLayout { offset: 80, stride: 16 }];
    let (fmt, planes) = mapped_frame_spec(&nv12_caps(8, 4), 128, &nv12).unwrap().unwrap();
    assert_eq!(fmt, Format::Nv12Video);
    assert_eq!(planes, [MappedPlane { offset: 8, stride: 16 }, MappedPlane { offset: 80, stride: 16 }]);
    let mut full = nv12_caps(8, 4);
    full.full_range = true;
    assert_eq!(mapped_frame_spec(&full, 128, &nv12).unwrap().unwrap().0, Format::Nv12Full);

    // Odd NV12 falls back to pooled BGRA conversion; RGBA falls back to pooled R/B swap.
    assert!(mapped_frame_spec(&nv12_caps(7, 4), 128, &nv12).unwrap().is_none());
    let packed = [PlaneLayout { offset: 0, stride: 32 }];
    assert!(mapped_frame_spec(&bgra_caps(4, 2, GstPixelFormat::Rgba), 64, &packed).unwrap().is_none());

    // BGRA, BGRx, RGBx upload directly with native stride.
    assert_eq!(mapped_frame_spec(&bgra_caps(4, 2, GstPixelFormat::Bgra), 64, &packed).unwrap().unwrap().0, Format::Bgra);
    assert_eq!(mapped_frame_spec(&bgra_caps(4, 2, GstPixelFormat::Bgrx), 64, &packed).unwrap().unwrap().0, Format::Bgrx);
    assert_eq!(mapped_frame_spec(&bgra_caps(4, 2, GstPixelFormat::Rgbx), 64, &packed).unwrap().unwrap().0, Format::Rgbx);

    // P010 even succeeds; odd P010 and truncated/undersized NV12 return errors.
    let mut p010 = nv12_caps(4, 2);
    p010.format = GstPixelFormat::P010;
    assert_eq!(mapped_frame_spec(&p010, 128, &nv12).unwrap().unwrap().0, Format::P010Video);
    p010.width = 3;
    assert!(mapped_frame_spec(&p010, 128, &nv12).is_err());
    assert!(mapped_frame_spec(&nv12_caps(8, 4), 90, &nv12).is_err());
}
