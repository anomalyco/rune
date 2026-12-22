use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, draw, pixel};
use super::super::*;

fn make_bgra_grid(width: u32, height: u32, bg: [u8; 4]) -> Vec<u8> {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        plane.extend_from_slice(&bg);
    }
    plane
}

fn paint_bgra_rect(plane: &mut [u8], stride_px: u32, rect: [u32; 4], bgra: [u8; 4]) {
    let [rx, ry, rw, rh] = rect;
    for y in ry..ry + rh {
        for x in rx..rx + rw {
            let idx = ((y * stride_px + x) * 4) as usize;
            plane[idx..idx + 4].copy_from_slice(&bgra);
        }
    }
}

fn render_unobserved(
    gpu: &Gpu,
    renderer: &mut SurfaceRenderer,
    staging: Option<&rune_staging::Staging>,
    draws: &[SurfaceDraw],
    size: (u32, u32),
) -> Vec<u8> {
    renderer.prepare(&gpu.device, &gpu.queue, draws, size);
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    if let Some(s) = staging {
        s.flush(&mut encoder);
    }
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations {
                    load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT),
                    store: rune_gpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        for i in 0..renderer.len() {
            renderer.draw(&mut pass, i);
        }
    }
    target.copy(&mut encoder);
    renderer.submit(&gpu.queue, encoder);
    target.read(&gpu.device)
}

#[test]
fn byte_frame_builders_preserve_5_field_literal_layout_and_owned_dirty_delta() {
    let literal = ByteFrame {
        width: 4,
        height: 4,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 64], Vec::new()],
    };
    let ByteFrame {
        width,
        height,
        format,
        color,
        planes,
    } = literal;

    let rects: Arc<[[u32; 4]]> = Arc::from([[1, 2, 2, 1]][..].to_vec());
    let built = ByteFrame::new(width, height, format, color, planes)
        .with_dirty_rects(rects.clone())
        .with_predecessor_frame_id(41);
    assert_eq!(built.dirty_rects(), Some(&rects));
    assert_eq!(built.predecessor_frame_id(), Some(41));

    // Dropping an unsubmitted DirtyByteFrame leaves zero global state behind.
    let cleared = built
        .with_optional_dirty_rects(None)
        .with_optional_predecessor_frame_id(None);
    assert_eq!(cleared.dirty_rects(), None);
    assert_eq!(cleared.predecessor_frame_id(), None);
    assert!(cleared.delta.is_none());
}

#[test]
fn byte_ring_reuses_two_textures_evicts_binds_on_trim_and_sub_uploads_dirty_rects() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let staging = rune_staging::Staging::new(&gpu.device, &gpu.queue);
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_staging(staging.clone());

    let surface = NativeSurface::new();
    let (w, h) = (32u32, 32u32);
    let base_bg = [20u8, 40, 200, 255]; // BGRA
    let mut canvas = make_bgra_grid(w, h, base_bg);

    // Frame 1: initial full-frame upload into slot 0.
    surface
        .push_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [canvas.clone(), Vec::new()],
            ),
            1,
        )
        .unwrap();
    let px1 = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(pixel(&px1, w, 0, 0)[3], 255);
    assert_eq!(
        surface.counts(),
        (1, 1),
        "unobserved draw still delivers callback-observed GPU completion after device poll"
    );
    let t1 = surface.timing().unwrap();
    assert!(t1.completed_at.unwrap() >= t1.submitted_at);

    // Frame 2: sequential dirty rect into slot 1 (cold slot 1 initializes full, records delta 1->2).
    let patch_a = [4u32, 4, 4, 4];
    paint_bgra_rect(&mut canvas, w, patch_a, [255, 0, 0, 255]); // pure blue in BGRA
    surface
        .push_dirty_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [canvas.clone(), Vec::new()],
            )
            .with_predecessor_frame_id(1)
            .with_dirty_rects(vec![patch_a]),
            2,
        )
        .unwrap();
    let px2 = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(pixel(&px2, w, 5, 5), [0, 0, 255, 255]);
    assert_eq!(renderer.active_damage_rects(), &[[3, 3, 9, 9]]);

    // Frames 3..=10: sequential small dirty rects cycle the 2-slot ring with zero new texture
    // allocations, <= 2 cached bind groups, and sub-rect uploads carrying forward prior slot deltas.
    let alloc_before = renderer.byte_ring_pool().unwrap().allocated_textures;
    assert_eq!(
        alloc_before, 2,
        "2-slot steady ring allocates exactly 2 textures"
    );
    let texels_before = renderer.byte_ring_pool().unwrap().uploaded_luma_texels;

    for step in 3..=10u64 {
        let x = ((step - 3) as u32 * 3) % 24;
        let rect = [x, 16, 2, 2];
        let green = [0u8, 255, 0, 255];
        paint_bgra_rect(&mut canvas, w, rect, green);
        surface
            .push_bytes_with_delta(
                ByteFrame::new(
                    w,
                    h,
                    Format::Bgra,
                    ColorInfo::default(),
                    [canvas.clone(), Vec::new()],
                ),
                ByteFrameDelta::new(step - 1, vec![rect]),
                step,
            )
            .unwrap();
        let px = render_unobserved(
            &gpu,
            &mut renderer,
            Some(&staging),
            &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
            (w, h),
        );
        assert_eq!(
            pixel(&px, w, x, 16),
            [0, 255, 0, 255],
            "step {step} new patch"
        );
        assert_eq!(
            pixel(&px, w, 5, 5),
            [0, 0, 255, 255],
            "step {step} frame-2 patch retained"
        );
        assert_eq!(
            pixel(&px, w, 30, 30),
            pixel(&px1, w, 30, 30),
            "step {step} background retained"
        );
    }

    let pool = renderer.byte_ring_pool().unwrap();
    assert_eq!(
        pool.allocated_textures, 2,
        "no extra textures allocated across 10 frames"
    );
    assert_eq!(
        pool.subrect_uploads, 8,
        "frames 3..=10 must all use sub-rectangle uploads"
    );
    let uploaded_delta = pool.uploaded_luma_texels - texels_before;
    assert!(
        uploaded_delta < u64::from(w * h),
        "8 sub-rect frames uploaded {uploaded_delta} texels, expected << 1 full frame ({})",
        w * h
    );
    assert_eq!(
        renderer.kept_bind_counts(),
        vec![1],
        "Prepared::binds holds the standby ring slot's bind group"
    );

    // Non-sequential predecessor_frame_id (e.g. skipped mailbox frame) falls back to a full upload.
    paint_bgra_rect(&mut canvas, w, [24, 24, 4, 4], [0, 255, 255, 255]);
    let full_before = renderer.byte_ring_pool().unwrap().full_uploads;
    surface
        .push_dirty_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [canvas.clone(), Vec::new()],
            )
            .with_predecessor_frame_id(999)
            .with_dirty_rects(vec![[0, 0, 1, 1]]),
            20,
        )
        .unwrap();
    let px_skip = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(
        renderer.byte_ring_pool().unwrap().full_uploads,
        full_before + 1
    );
    assert_eq!(pixel(&px_skip, w, 25, 25), [255, 255, 0, 255]);

    // Advancing one idle frame and calling trim_unused shrinks the standby ring slot 2 -> 1 AND
    // evicts the trimmed texture's bind group from `Prepared::binds`.
    let _ = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(
        renderer.active_damage_rects(),
        &[] as &[[u32; 4]],
        "stationary surface emits 0 dirty rects"
    );
    renderer.trim_unused();
    assert_eq!(
        renderer.byte_ring_pool().unwrap().slot_counts(),
        vec![(surface.key(), 1)],
        "trim_unused must shrink idle ByteRing down to 1 slot"
    );
    assert_eq!(
        renderer.kept_bind_counts(),
        vec![0],
        "trim_unused must evict trimmed textures from Prepared::binds"
    );
}

#[test]
fn byte_ring_uploads_distinct_frames_with_duplicate_frame_id_guards_exports_and_recovers_lost_staging()
 {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let staging = rune_staging::Staging::new(&gpu.device, &gpu.queue);
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_staging(staging.clone());

    let surface = NativeSurface::new();
    let (w, h) = (16u32, 16u32);

    // 1. Duplicate producer `frame_id` (both `frame_id = 0`) MUST upload the new pixels rather than
    //    treating a reused `frame_id` as a cache hit.
    surface
        .push_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [make_bgra_grid(w, h, [255, 0, 0, 255]), Vec::new()],
            ),
            0,
        )
        .unwrap();
    let px_blue = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(pixel(&px_blue, w, 0, 0), [0, 0, 255, 255]);

    surface
        .push_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [make_bgra_grid(w, h, [0, 255, 0, 255]), Vec::new()],
            ),
            0,
        )
        .unwrap();
    let px_green = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(
        pixel(&px_green, w, 0, 0),
        [0, 255, 0, 255],
        "new frame with reused frame_id = 0 must upload fresh pixels"
    );

    // 2. Holding 3 `ImportedSurface` handles simultaneously must never overwrite any held texture,
    //    allocating a fresh texture on the 4th push.
    let mut held = Vec::new();
    for i in 0..4u8 {
        surface
            .push_bytes(
                ByteFrame::new(
                    w,
                    h,
                    Format::Bgra,
                    ColorInfo::default(),
                    [make_bgra_grid(w, h, [i * 40, 10, 200, 255]), Vec::new()],
                ),
                100 + u64::from(i),
            )
            .unwrap();
        let imp = renderer
            .surface_texture(&gpu.queue, &surface)
            .unwrap()
            .unwrap();
        // Flush staging for each exported texture so its contents land on the GPU.
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        staging.flush(&mut enc);
        renderer.submit(&gpu.queue, enc);
        held.push(imp);
    }
    for i in 0..held.len() {
        for j in (i + 1)..held.len() {
            assert_ne!(
                held[i].texture(),
                held[j].texture(),
                "concurrently held ImportedSurface #{i} and #{j} must never alias the same texture"
            );
        }
    }
    drop(held);

    // 3. Abandoned `Staging` encoder (`Staging::lost()` increments) must NOT permanently cache
    //    uninitialized/stale pixels when preparing the same frame again.
    surface
        .push_bytes(
            ByteFrame::new(
                w,
                h,
                Format::Bgra,
                ColorInfo::default(),
                [make_bgra_grid(w, h, [255, 0, 255, 255]), Vec::new()],
            ),
            500,
        )
        .unwrap();
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    let lost_before = staging.lost();
    {
        let mut abandoned = gpu.device.create_command_encoder(&Default::default());
        staging.flush(&mut abandoned);
        drop(abandoned);
    }
    assert!(staging.lost() > lost_before);

    // Re-render the exact same `NativeSurface` without pushing a new frame: must re-upload!
    let px_recovered = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&surface, [0.0, 0.0, w as f32, h as f32])],
        (w, h),
    );
    assert_eq!(
        pixel(&px_recovered, w, 4, 4),
        [255, 0, 255, 255],
        "Staging::lost() recovery must re-upload the cached ByteFrame"
    );

    // 4. Odd-aligned NV12 dirty rect `[1, 1, 1, 1]` expands outward to `[0, 0, 2, 2]` (plus 1 px AA
    //    pad -> `[0, 0, 3, 3]` at origin) so shared 2x2 chroma texel `(0, 0)` is fully damaged.
    let nv12_surface = NativeSurface::new();
    let y_plane = vec![128u8; 8 * 8];
    let uv_plane = vec![128u8; 8 * 4];
    nv12_surface
        .push_bytes(
            ByteFrame::new(
                8,
                8,
                Format::Nv12Full,
                ColorInfo::default(),
                [y_plane.clone(), uv_plane.clone()],
            ),
            1,
        )
        .unwrap();
    let _ = render_unobserved(
        &gpu,
        &mut renderer,
        Some(&staging),
        &[draw(&nv12_surface, [4.0, 4.0, 8.0, 8.0])],
        (16, 16),
    );
    let mut uv_next = uv_plane;
    uv_next[0] = 240;
    nv12_surface
        .push_dirty_bytes(
            ByteFrame::new(
                8,
                8,
                Format::Nv12Full,
                ColorInfo::default(),
                [y_plane, uv_next],
            )
            .with_predecessor_frame_id(1)
            .with_dirty_rects(vec![[1, 1, 1, 1]]),
            2,
        )
        .unwrap();
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&nv12_surface, [4.0, 4.0, 8.0, 8.0])],
        (16, 16),
    );
    // `[1, 1, 1, 1]` expands to `[0, 0, 2, 2]` at draw origin `(4, 4)` -> `[4..6, 4..6]`, + 1 px AA
    // pad -> `[3, 3, 7, 7]` (covering pixel `(4, 4)` rather than starting at `4`).
    assert_eq!(renderer.active_damage_rects(), &[[3, 3, 7, 7]]);
}

#[test]
fn byte_ring_trim_drops_unshown_to_zero_while_shown_keeps_one() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let mut pool = super::byte_ring::ByteRingPool::default();
    let upload = |pool: &mut super::byte_ring::ByteRingPool,
                  surface: &NativeSurface,
                  gen_id: u64,
                  color: [u8; 4]| {
        surface
            .push_bytes(
                ByteFrame::new(
                    8,
                    8,
                    Format::Bgra,
                    ColorInfo::default(),
                    [make_bgra_grid(8, 8, color), Vec::new()],
                ),
                gen_id,
            )
            .unwrap();
        let frame = surface.latest().expect("pushed frame");
        #[allow(irrefutable_let_patterns)]
        let Source::Bytes(b) = &frame.source else {
            unreachable!();
        };
        pool.upload_frame(
            &gpu.device,
            &gpu.queue,
            None,
            gen_id,
            surface.key(),
            &frame,
            b,
            None,
            false,
        )
        .expect("upload_frame")
    };

    let shown = NativeSurface::new();
    let unshown_one = NativeSurface::new();
    let unshown_two = NativeSurface::new();

    // Shown surface with 2 idle slots -> shrinks to 1 warm standby slot.
    let s1 = upload(&mut pool, &shown, 1, [255, 0, 0, 255]);
    let s2 = upload(&mut pool, &shown, 2, [0, 255, 0, 255]);
    drop((s1, s2));

    // Unshown uncached surfaces (1-slot and 2-slot) -> drop to 0 slots and remove rings.
    let u1 = upload(&mut pool, &unshown_one, 1, [0, 0, 255, 255]);
    drop(u1);
    let u2a = upload(&mut pool, &unshown_two, 1, [255, 255, 0, 255]);
    let u2b = upload(&mut pool, &unshown_two, 2, [0, 255, 255, 255]);
    drop((u2a, u2b));

    assert_eq!(
        pool.slot_counts(),
        vec![(shown.key(), 2), (unshown_one.key(), 1), (unshown_two.key(), 2)]
    );

    let mut evicted = Vec::new();
    pool.trim_unused(10, |key| key == shown.key(), |_| false, &mut evicted);
    assert_eq!(
        pool.slot_counts(),
        vec![(shown.key(), 1)],
        "shown surface keeps 1 warm slot while unshown uncached rings drop to 0"
    );
    assert_eq!(evicted.len(), 4);
}

#[test]
fn strided_byte_frame_validation_and_layout_bounds() {
    assert_eq!(Format::Rgbx.packed_bpp(), Some(4));
    assert_eq!(Format::Bgrx.packed_bpp(), Some(4));
    assert_eq!(Format::Rgbx.biplanar_bpc(), None);
    assert_eq!(Format::Bgrx.biplanar_bpc(), None);

    let surface = NativeSurface::new();
    let make = |w: u32, h: u32, format: Format, len: usize, p1_len: usize| ByteFrame {
        width: w,
        height: h,
        format,
        color: ColorInfo::default(),
        planes: [vec![0u8; len], vec![0u8; p1_len]],
    };

    // Tight stride (3 * 4 = 12, 2 rows = 24 bytes).
    for fmt in [Format::Rgbx, Format::Bgrx, Format::Bgra] {
        surface
            .push_strided_bytes(make(3, 2, fmt, 24, 0).with_stride_bytes(12), 1)
            .expect("tight stride accepted");
        // Padded 16-byte rows: exact boundary (2 - 1) * 16 + 12 = 28, full 32, and oversized 64.
        for len in [28, 32, 64] {
            surface
                .push_strided_bytes(StridedByteFrame::new(make(3, 2, fmt, len, 0), 16), 2)
                .unwrap_or_else(|e| panic!("{fmt:?} len={len} should succeed: {e}"));
        }
        // 1-byte-short buffer rejected.
        assert!(
            surface
                .push_strided_bytes(make(3, 2, fmt, 27, 0).with_stride_bytes(16), 3)
                .is_err(),
            "{fmt:?} 1-byte-short must be rejected"
        );
        // Undersized stride (< width * 4) rejected.
        for bad_stride in [0usize, 1, 11] {
            assert!(
                surface
                    .push_strided_bytes(make(3, 2, fmt, 64, 0).with_stride_bytes(bad_stride), 4)
                    .is_err(),
                "{fmt:?} stride={bad_stride} must be rejected"
            );
        }
    }

    // Single-row padded stride requires only width * 4 bytes.
    surface
        .push_strided_bytes(make(3, 1, Format::Rgbx, 12, 0).with_stride_bytes(16), 5)
        .expect("single-row exact boundary");
    assert!(
        surface
            .push_strided_bytes(make(3, 1, Format::Rgbx, 11, 0).with_stride_bytes(16), 6)
            .is_err()
    );

    // Zero dimensions, non-empty plane 1, and biplanar formats rejected.
    assert!(
        surface
            .push_strided_bytes(make(0, 2, Format::Rgbx, 32, 0).with_stride_bytes(16), 7)
            .is_err()
    );
    assert!(
        surface
            .push_strided_bytes(make(3, 0, Format::Rgbx, 32, 0).with_stride_bytes(16), 8)
            .is_err()
    );
    assert!(
        surface
            .push_strided_bytes(make(3, 2, Format::Rgbx, 32, 1).with_stride_bytes(16), 9)
            .is_err()
    );
    assert!(
        surface
            .push_strided_bytes(
                ByteFrame::new(2, 2, Format::Nv12Video, ColorInfo::default(), [vec![0; 4], vec![0; 2]])
                    .with_stride_bytes(2),
                10,
            )
            .is_err()
    );

    // Overflow in checked_mul and checked_add rejected cleanly without wrapping.
    assert!(
        surface
            .push_strided_bytes(make(1, 2, Format::Rgbx, 16, 0).with_stride_bytes(usize::MAX), 11)
            .is_err()
    );
    assert!(
        surface
            .push_strided_bytes(
                make(1, 3, Format::Rgbx, 16, 0).with_stride_bytes((usize::MAX / 2) + 1),
                12,
            )
            .is_err()
    );
    assert!(super::super::types::checked_strided_plane_len(1, 0, 4, 4).is_err());
    assert!(super::super::types::checked_strided_plane_len(1, 2, 4, usize::MAX).is_err());
    assert!(
        super::super::types::checked_strided_plane_len(1, 3, 4, (usize::MAX / 2) + 1).is_err()
    );
    assert_eq!(super::super::types::checked_strided_plane_len(3, 2, 4, 16), Ok(28));

    // Uniform format code and external texture descriptor treat Rgbx/Bgrx as single-plane RGB.
    for fmt in [Format::Rgbx, Format::Bgrx] {
        assert_eq!(super::frame::color_uniform(fmt, ColorInfo::default(), false, 1.0)[0], 0.0);
        let desc = external_texture_descriptor(
            [3, 2],
            fmt,
            ColorInfo::default(),
            Orient::UP,
            false,
            ExternalTextureOptions::default(),
            None,
        )
        .expect("external texture descriptor");
        assert_eq!(desc.format, rune_gpu::ExternalTextureFormat::Rgba);
    }
}

#[test]
fn pack_rows_transformed_forces_opaque_swizzles_and_skips_padding() {
    let sentinel = [0xDE, 0xAD, 0xBE, 0xEF];
    let mut padded = Vec::new();
    padded.extend_from_slice(&[10, 20, 30, 0x00, 40, 50, 60, 0x42, 70, 80, 90, 0x7F]);
    padded.extend_from_slice(&sentinel);
    padded.extend_from_slice(&[11, 22, 33, 0x01, 44, 55, 66, 0x00, 77, 88, 99, 0xFE]);

    let mut out = Vec::new();
    rune_staging::pack_rows_transformed(
        &mut out,
        &padded,
        16,
        12,
        2,
        rune_staging::RowTransform::ForceOpaqueAlpha,
    );
    assert_eq!(
        out,
        vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255,
            11, 22, 33, 255, 44, 55, 66, 255, 77, 88, 99, 255,
        ]
    );

    rune_staging::pack_rows_transformed(
        &mut out,
        &padded,
        16,
        12,
        2,
        rune_staging::RowTransform::SwapRbForceOpaqueAlpha,
    );
    assert_eq!(
        out,
        vec![
            30, 20, 10, 255, 60, 50, 40, 255, 90, 80, 70, 255,
            33, 22, 11, 255, 66, 55, 44, 255, 99, 88, 77, 255,
        ]
    );

    rune_staging::pack_rows_transformed(
        &mut out,
        &padded,
        16,
        12,
        2,
        rune_staging::RowTransform::SwapRb,
    );
    assert_eq!(
        out,
        vec![
            30, 20, 10, 0x00, 60, 50, 40, 0x42, 90, 80, 70, 0x7F,
            33, 22, 11, 0x01, 66, 55, 44, 0x00, 99, 88, 77, 0xFE,
        ]
    );

    // Row wider than the 4 KiB internal transform chunk with padded stride.
    let wide_row = 1030 * 4;
    let wide_stride = wide_row + 32;
    let mut wide = vec![0xAA; wide_stride * 2];
    for r in 0..2 {
        for x in 0..1030 {
            let i = r * wide_stride + x * 4;
            wide[i..i + 4].copy_from_slice(&[(x & 0xFF) as u8, (x >> 8) as u8, r as u8, 0x00]);
        }
    }
    rune_staging::pack_rows_transformed(
        &mut out,
        &wide,
        wide_stride,
        wide_row,
        2,
        rune_staging::RowTransform::ForceOpaqueAlpha,
    );
    assert_eq!(out.len(), wide_row * 2);
    for r in 0..2 {
        for x in 0..1030 {
            let i = (r * 1030 + x) * 4;
            assert_eq!(&out[i..i + 4], &[(x & 0xFF) as u8, (x >> 8) as u8, r as u8, 255]);
        }
    }
}

#[test]
fn rgbx_and_bgrx_strided_frames_render_opaque_and_preserve_bgra_alpha() {
    let Some(gpu) = Gpu::headless_wgpu() else {
        return;
    };
    let expected: [[[u8; 4]; 3]; 2] = [
        [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]],
        [[255, 255, 255, 255], [0, 0, 0, 255], [0, 255, 255, 255]],
    ];
    let x_bytes: [[u8; 3]; 2] = [[0x00, 0x42, 0x00], [0x01, 0x00, 0x7F]];
    let build_plane = |bgr: bool, stride: usize, trailing_pad: bool| {
        let len = if trailing_pad { stride * 2 } else { stride + 12 };
        let mut buf = vec![0xDEu8; len];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = [0xDE, 0xAD, 0xBE, 0xEF][i % 4];
        }
        for y in 0..2 {
            for x in 0..3 {
                let [r, g, b, _] = expected[y][x];
                let px = if bgr { [b, g, r, x_bytes[y][x]] } else { [r, g, b, x_bytes[y][x]] };
                let off = y * stride + x * 4;
                buf[off..off + 4].copy_from_slice(&px);
            }
        }
        buf
    };

    for use_staging in [true, false] {
        let staging = use_staging.then(|| rune_staging::Staging::new(&gpu.device, &gpu.queue));
        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        if let Some(s) = &staging {
            renderer.set_staging(s.clone());
        }
        let surface = NativeSurface::new();
        let mut frame_id = 1u64;

        for (fmt, bgr) in [(Format::Rgbx, false), (Format::Bgrx, true)] {
            for (stride, trailing_pad) in [(16, true), (16, false), (12, false)] {
                let data = build_plane(bgr, stride, trailing_pad);
                let frame = ByteFrame::new(3, 2, fmt, ColorInfo::default(), [data, Vec::new()])
                    .with_stride_bytes(stride);
                surface.push_strided_bytes(frame, frame_id).expect("push strided");
                let out = render_unobserved(
                    &gpu,
                    &mut renderer,
                    staging.as_ref(),
                    &[draw(&surface, [0.0, 0.0, 3.0, 2.0])],
                    (3, 2),
                );
                for y in 0..2 {
                    for x in 0..3 {
                        assert_eq!(
                            pixel(&out, 3, x as u32, y as u32),
                            expected[y][x],
                            "staging={use_staging} fmt={fmt:?} stride={stride} pad={trailing_pad} ({x},{y})"
                        );
                    }
                }
                frame_id += 1;
            }
        }

        // Dirty-rect sub-upload on a padded Rgbx frame replaces only (2, 1) with opaque alpha.
        let mut dirty_data = build_plane(false, 16, true);
        dirty_data[16 + 8..16 + 12].copy_from_slice(&[255, 0, 255, 0x00]);
        let pred = frame_id;
        frame_id += 1;
        surface
            .push_strided_bytes(
                ByteFrame::new(3, 2, Format::Rgbx, ColorInfo::default(), [build_plane(false, 16, true), Vec::new()])
                    .with_stride_bytes(16),
                pred,
            )
            .expect("push base");
        let _ = render_unobserved(
            &gpu,
            &mut renderer,
            staging.as_ref(),
            &[draw(&surface, [0.0, 0.0, 3.0, 2.0])],
            (3, 2),
        );
        let dirty_id = frame_id;
        surface
            .push_strided_bytes(
                ByteFrame::new(3, 2, Format::Rgbx, ColorInfo::default(), [dirty_data.clone(), Vec::new()])
                    .with_stride_bytes(16)
                    .with_predecessor_frame_id(pred)
                    .with_dirty_rects(vec![[2, 1, 1, 1]]),
                dirty_id,
            )
            .expect("push dirty");
        let out = render_unobserved(
            &gpu,
            &mut renderer,
            staging.as_ref(),
            &[draw(&surface, [0.0, 0.0, 3.0, 2.0])],
            (3, 2),
        );
        assert_eq!(pixel(&out, 3, 2, 1), [255, 0, 255, 255]);
        assert_eq!(pixel(&out, 3, 0, 0), [255, 0, 0, 255]);
        frame_id += 1;

        // Third sequential frame reuses slot 0 and replays both 1x1 rects via sub-rect upload.
        let subrects_before = renderer.byte_ring_pool().unwrap().subrect_uploads;
        dirty_data[4..8].copy_from_slice(&[255, 255, 0, 0x00]);
        surface
            .push_strided_bytes(
                ByteFrame::new(3, 2, Format::Rgbx, ColorInfo::default(), [dirty_data, Vec::new()])
                    .with_stride_bytes(16)
                    .with_predecessor_frame_id(dirty_id)
                    .with_dirty_rects(vec![[1, 0, 1, 1]]),
                frame_id,
            )
            .expect("push dirty 2");
        let out = render_unobserved(
            &gpu,
            &mut renderer,
            staging.as_ref(),
            &[draw(&surface, [0.0, 0.0, 3.0, 2.0])],
            (3, 2),
        );
        assert_eq!(renderer.byte_ring_pool().unwrap().subrect_uploads, subrects_before + 1);
        assert_eq!(pixel(&out, 3, 2, 1), [255, 0, 255, 255]);
        assert_eq!(pixel(&out, 3, 1, 0), [255, 255, 0, 255]);
        assert_eq!(pixel(&out, 3, 0, 0), [255, 0, 0, 255]);
        frame_id += 1;

        // BGRA retains alpha blending for unaligned 14-byte and exact 16-byte padded-pitch rows.
        for (stride, len) in [(14usize, 26usize), (16, 28)] {
            let mut bgra = vec![0xAAu8; len];
            bgra[0..12].copy_from_slice(&[0, 0, 255, 0x00, 0, 0, 255, 0x80, 255, 0, 0, 0xFF]);
            bgra[stride..stride + 12]
                .copy_from_slice(&[0, 255, 0, 0xFF, 255, 255, 255, 0xFF, 0, 255, 0, 0x00]);
            surface
                .push_strided_bytes(
                    ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [bgra, Vec::new()])
                        .with_stride_bytes(stride),
                    frame_id,
                )
                .expect("push strided bgra");
            let out = render_unobserved(
                &gpu,
                &mut renderer,
                staging.as_ref(),
                &[draw(&surface, [0.0, 0.0, 3.0, 2.0])],
                (3, 2),
            );
            assert_eq!(pixel(&out, 3, 0, 0), [0, 0, 0, 0]);
            let half = pixel(&out, 3, 1, 0);
            assert!((i16::from(half[3]) - 128).abs() <= 2, "expected ~128 alpha, got {half:?}");
            assert_eq!(pixel(&out, 3, 2, 0), [0, 0, 255, 255]);
            assert_eq!(pixel(&out, 3, 0, 1), [0, 255, 0, 255]);
            assert_eq!(pixel(&out, 3, 1, 1), [255, 255, 255, 255]);
            assert_eq!(pixel(&out, 3, 2, 1), [0, 0, 0, 0]);
            frame_id += 1;
        }
    }

    // Standalone SurfaceImporter imports strided Rgbx/Bgrx into single-plane RGB textures.
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    for (fmt, bgr, expected_tex_fmt, id) in [
        (Format::Rgbx, false, rune_gpu::TextureFormat::Rgba8Unorm, 1),
        (Format::Bgrx, true, rune_gpu::TextureFormat::Bgra8Unorm, 2),
    ] {
        surface
            .push_strided_bytes(
                ByteFrame::new(3, 2, fmt, ColorInfo::default(), [build_plane(bgr, 16, false), Vec::new()])
                    .with_stride_bytes(16),
                id,
            )
            .expect("push strided");
        let imported = importer.import(&gpu.queue, &surface).expect("import").expect("frame");
        assert_eq!(imported.planes().len(), 1);
        assert!(imported.chroma().is_none());
        assert_eq!(imported.texture().format(), expected_tex_fmt);
    }

    // Oversized stride (131_072 > 65_536 for 4-byte BGRA) packs tightly into scratch, whereas
    // stride 16 stays on the direct-pitch path without touching scratch.
    let (textures, _) = super::byte_ring::create_byte_textures(
        &gpu.device,
        3,
        2,
        [rune_gpu::TextureFormat::Bgra8Unorm, rune_gpu::TextureFormat::Bgra8Unorm],
        false,
    );
    let r0 = [1u8, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255];
    let r1 = [10u8, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255];
    let mut direct_buf = vec![0xAAu8; 28];
    direct_buf[..12].copy_from_slice(&r0);
    direct_buf[16..28].copy_from_slice(&r1);
    let direct_frame = ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [direct_buf, Vec::new()]);
    let mut scratch = Vec::new();
    super::byte_ring::write_byte_frame_rect(
        &gpu.queue, None, &mut scratch, &textures, &direct_frame, Some(16),
        rune_staging::RowTransform::Copy, [0, 0, 3, 2],
    );
    assert!(scratch.is_empty());

    let mut wide_buf = vec![0xBBu8; 131_072 + 12];
    wide_buf[..12].copy_from_slice(&r0);
    wide_buf[131_072..131_072 + 12].copy_from_slice(&r1);
    let wide_frame = ByteFrame::new(3, 2, Format::Bgra, ColorInfo::default(), [wide_buf, Vec::new()]);
    super::byte_ring::write_byte_frame_rect(
        &gpu.queue, None, &mut scratch, &textures, &wide_frame, Some(131_072),
        rune_staging::RowTransform::Copy, [0, 0, 3, 2],
    );
    assert_eq!(scratch.len(), 24);
    assert_eq!(&scratch[..12], &r0);
    assert_eq!(&scratch[12..24], &r1);
}

#[test]
fn unstaged_direct_pitch_bounds_stride_and_falls_back_to_packing() {
    use rune_staging::RowTransform::{Copy, ForceOpaqueAlpha};
    use super::byte_ring::can_use_direct_pitch;

    assert!(can_use_direct_pitch(Copy, 2, 12, 4));
    assert!(can_use_direct_pitch(Copy, 2, 16, 4));
    assert!(can_use_direct_pitch(Copy, 2, 65_536, 4));
    assert!(!can_use_direct_pitch(Copy, 2, 14, 4));
    assert!(!can_use_direct_pitch(Copy, 2, 65_540, 4));
    assert!(!can_use_direct_pitch(Copy, 2, 131_072, 4));
    assert!(!can_use_direct_pitch(Copy, 2, usize::MAX, 4));
    assert!(can_use_direct_pitch(Copy, 2, 131_072, 8));
    assert!(!can_use_direct_pitch(Copy, 2, 131_080, 8));
    assert!(can_use_direct_pitch(Copy, 1, 131_072, 4));
    assert!(!can_use_direct_pitch(ForceOpaqueAlpha, 2, 16, 4));
    assert!(!can_use_direct_pitch(Copy, 0, 16, 4));
    assert!(!can_use_direct_pitch(Copy, 2, 0, 4));
    assert!(!can_use_direct_pitch(Copy, 2, 16, 0));
}

#[path = "byte_ring_strip_tests.rs"]
mod byte_ring_strip_tests;
