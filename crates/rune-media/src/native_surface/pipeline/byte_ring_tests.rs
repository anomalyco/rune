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
