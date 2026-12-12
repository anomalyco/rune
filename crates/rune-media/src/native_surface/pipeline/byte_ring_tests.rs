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
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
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
fn byte_frame_builders_preserve_5_field_literal_layout_and_round_trip_dirty_meta() {
    let literal = ByteFrame {
        width: 4,
        height: 4,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 64], Vec::new()],
    };
    assert_eq!(literal.dirty_rects(), None);
    assert_eq!(literal.predecessor_frame_id(), None);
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
    assert_eq!(built.dirty_rects(), Some(rects.clone()));
    assert_eq!(built.predecessor_frame_id(), Some(41));

    let cleared = built
        .with_optional_dirty_rects(None)
        .with_optional_predecessor_frame_id(None);
    assert_eq!(cleared.dirty_rects(), None);
    assert_eq!(cleared.predecessor_frame_id(), None);
}

#[test]
fn byte_ring_reuses_two_textures_and_bind_groups_and_sub_uploads_dirty_rects() {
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
        "unobserved submit updates counts synchronously"
    );
    assert!(surface.timing().unwrap().completed_at.is_some());

    // Frame 2: sequential dirty rect into slot 1 (cold slot 1 initializes full, records delta 1->2).
    let patch_a = [4u32, 4, 4, 4];
    paint_bgra_rect(&mut canvas, w, patch_a, [255, 0, 0, 255]); // pure blue in BGRA
    surface
        .push_bytes(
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
    assert_eq!(alloc_before, 2, "2-slot ring allocates exactly 2 textures");
    let texels_before = renderer.byte_ring_pool().unwrap().uploaded_luma_texels;

    for step in 3..=10u64 {
        let x = ((step - 3) as u32 * 3) % 24;
        let rect = [x, 16, 2, 2];
        let green = [0u8, 255, 0, 255];
        paint_bgra_rect(&mut canvas, w, rect, green);
        surface
            .push_bytes(
                ByteFrame::new(
                    w,
                    h,
                    Format::Bgra,
                    ColorInfo::default(),
                    [canvas.clone(), Vec::new()],
                )
                .with_predecessor_frame_id(step - 1)
                .with_dirty_rects(vec![rect]),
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
        // Both the newly painted rect AND patch_a from frame 2 must remain intact on both ring slots.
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
    assert!(
        renderer.kept_bind_counts()[0] <= 2,
        "Prepared::binds must reuse the 2 ring bind groups"
    );

    // Non-sequential predecessor_frame_id (e.g. skipped mailbox frame) falls back to a full upload.
    paint_bgra_rect(&mut canvas, w, [24, 24, 4, 4], [0, 255, 255, 255]);
    let full_before = renderer.byte_ring_pool().unwrap().full_uploads;
    surface
        .push_bytes(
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

    // Advancing one idle frame and calling trim_unused shrinks the standby ring slot 2 -> 1.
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
        "trim_unused must shrink idle 2-slot ByteRing down to 1 slot"
    );
}
