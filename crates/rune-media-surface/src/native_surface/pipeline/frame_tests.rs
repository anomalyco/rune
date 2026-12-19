use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, Offscreen, bgra_ramp, draw, pixel, render};
use super::super::*;
use super::frame::{UNIFORM_BYTES, UniformCache, color_uniform, surface_draw_visible};
use super::TIMING_SLOTS;

fn solid_bgra(width: u32, height: u32, bgra: [u8; 4]) -> ByteFrame {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        plane.extend_from_slice(&bgra);
    }
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [plane, Vec::new()],
    }
}

fn render_with_staging(
    gpu: &Gpu,
    renderer: &mut SurfaceRenderer,
    staging: &rune_staging::Staging,
    draws: &[SurfaceDraw],
    size: (u32, u32),
    layer_bounds: Option<[f32; 4]>,
) -> Vec<u8> {
    renderer.prepare(&gpu.device, &gpu.queue, draws, size);
    if let Some(bounds) = layer_bounds {
        for i in 0..renderer.len() {
            renderer.target(&gpu.queue, i, bounds);
        }
    }
    let target = Offscreen::new(&gpu.device, size.0, size.1);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    staging.flush(&mut encoder);
    {
        let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
            color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                view: &target.view,
                depth_slice: None,
                resolve_target: None,
                ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
            })],
            timestamp_writes: renderer.timestamp_writes(),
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
fn uniform_cache_skips_identical_writes_and_detects_single_byte_changes() {
    let mut a = [0u8; UNIFORM_BYTES];
    for (i, b) in a.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(7);
    }
    let mut cache = UniformCache::initialized(a, 0);
    assert!(!cache.update_full(a, 0), "identical bytes with same staging_lost skip upload");

    let mut b = a;
    b[UNIFORM_BYTES - 1] ^= 1;
    assert!(cache.update_full(b, 0), "single bit flip must trigger upload");
    assert!(!cache.update_full(b, 0), "repeating updated bytes skips upload");

    cache.invalidate();
    assert!(cache.update_full(b, 0), "invalidated cache forces upload");
    assert!(!cache.update_full(b, 0));
}

#[test]
fn uniform_cache_target_viewport_coherence_and_staging_lost_recovery() {
    let mut full = [0u8; UNIFORM_BYTES];
    let win_vp: [u8; 16] = bytemuck::cast([16.0f32, 8.0, 0.0, 0.0]);
    let layer_vp: [u8; 16] = bytemuck::cast([16.0f32, 8.0, 4.0, 2.0]);
    full[..16].copy_from_slice(&win_vp);
    full[16..].fill(0x5a);

    let mut cache = UniformCache::initialized(full, 0);
    assert!(!cache.update_viewport(win_vp, 0), "matching viewport in target() skips upload");
    assert!(cache.update_viewport(layer_vp, 0), "changed layer viewport uploads");
    assert!(!cache.update_viewport(layer_vp, 0), "unchanged layer viewport skips upload");

    // Leaving isolated layer restores window viewport via prepare(): must upload full uniforms.
    assert!(cache.update_full(full, 0), "prepare() after shifted target() must re-upload");
    assert!(!cache.update_full(full, 0));

    // Staging::lost() increments: target() must upload its 16 bytes, AND the next prepare()
    // must still re-upload all UNIFORM_BYTES (160) bytes (not treat staging_lost as synced by a partial write).
    assert!(cache.update_viewport(win_vp, 1), "target() must re-upload after staging.lost() grew");
    assert!(cache.update_full(full, 1), "prepare() must still resend full uniforms after staging.lost()");
    assert!(!cache.update_full(full, 1), "steady after full resend at new staging_lost");
}

#[test]
fn uniform_updates_apply_for_every_mutating_property_and_target_round_trip() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let staging = rune_staging::Staging::new(&gpu.device, &gpu.queue);
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_staging(staging.clone());

    let surface = NativeSurface::new();
    let (ramp, src) = bgra_ramp(8, 4);
    surface.push_bytes(ramp, 1).unwrap();

    // 1. Baseline draw at [0, 0, 8, 4] inside 16x8 viewport.
    let mut d = draw(&surface, [0.0, 0.0, 8.0, 4.0]);
    let p0 = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert_eq!(pixel(&p0, 16, 0, 0), src[0]);
    assert_eq!(pixel(&p0, 16, 8, 0), [0, 0, 0, 0]);

    // 2. Moving rect must re-upload uniforms and move pixels.
    d.rect = [8.0, 4.0, 8.0, 4.0];
    let p1 = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert_eq!(pixel(&p1, 16, 0, 0), [0, 0, 0, 0]);
    assert_eq!(pixel(&p1, 16, 8, 4), src[0]);

    // 3. Reprojecting via target() into a shifted layer origin [8, 4, 16, 8] places the
    //    node at [0, 0] of the layer target; leaving the layer on the next frame (without
    //    calling target()) must restore the window viewport so the node returns to [8, 4].
    let p_layer = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), Some([8.0, 4.0, 16.0, 8.0]));
    assert_eq!(pixel(&p_layer, 16, 0, 0), src[0], "target() must shift viewport origin");
    assert_eq!(pixel(&p_layer, 16, 8, 4), [0, 0, 0, 0]);

    let p_back = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert_eq!(pixel(&p_back, 16, 8, 4), src[0], "leaving isolated layer must restore window viewport");
    assert_eq!(pixel(&p_back, 16, 0, 0), [0, 0, 0, 0]);

    // 4. Opacity change must take effect on an otherwise identical frame.
    d.opacity = 0.5;
    let p_half = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert!(pixel(&p_half, 16, 8, 4)[3].abs_diff(128) <= 2, "opacity change must re-upload");

    // 5. Mirroring the same frame must take effect.
    d.opacity = 1.0;
    surface.set_mirrored(true);
    let p_mirrored = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert_eq!(pixel(&p_mirrored, 16, 8, 4), src[7], "mirror toggle must re-upload");

    // 6. Dropped unsubmitted encoder increments Staging::lost(): next prepare with identical
    //    uniforms must still resend so the GPU buffer receives the lost update.
    surface.set_mirrored(false);
    surface.push_bytes(solid_bgra(8, 4, [255, 0, 0, 255]), 2).unwrap();
    d.rect = [0.0, 0.0, 8.0, 4.0];
    let p_blue = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    assert_eq!(pixel(&p_blue, 16, 0, 0), [0, 0, 255, 255]);

    // Stage a move to [8, 0, 8, 4], flush into an encoder, and DROP that encoder unsubmitted.
    d.rect = [8.0, 0.0, 8.0, 4.0];
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    let mut dropped_enc = gpu.device.create_command_encoder(&Default::default());
    let was_staged = staging.busy();
    staging.flush(&mut dropped_enc);
    let lost_before = staging.lost();
    drop(dropped_enc);
    // On UMA direct-write backends (e.g. Apple Silicon Metal), writes land directly in shared
    // memory without queuing a staged blit chunk.
    if was_staged {
        assert!(staging.lost() > lost_before, "dropped unsubmitted encoder must increment staging.lost()");
    }

    // Now render the exact same rect [8, 0, 8, 4]: the renderer must detect staging.lost()
    // and resend uniforms so the blue rect actually appears at [8, 0].
    let p_recovered = render_with_staging(&gpu, &mut renderer, &staging, &[d], (16, 8), None);
    assert_eq!(pixel(&p_recovered, 16, 8, 0), [0, 0, 255, 255], "uniforms must resend after Staging::lost()");
    assert_eq!(pixel(&p_recovered, 16, 0, 0), [0, 0, 0, 0]);
}

fn unchanged_frames_skip_redundant_uniform_writes_on(gpu: Gpu) {
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    surface.push_bytes(solid_bgra(8, 4, [0, 255, 0, 255]), 1).unwrap();

    // Direct queue path (no Staging): initial prepare uses create_buffer_init (0 write_buffer calls).
    let mut d = draw(&surface, [0.0, 0.0, 8.0, 4.0]);
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    assert_eq!(renderer.uniform_writes(), 0, "initial prepare initializes buffer directly");

    // Repeated prepares with same frame AND with new frames of identical dimensions/format/color
    // must skip every redundant uniform write.
    for id in 2..=8u64 {
        surface.push_bytes(solid_bgra(8, 4, [0, 200, (id * 20) as u8, 255]), id).unwrap();
        renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
        // Calling target() with the already-active window bounds also skips writing.
        renderer.target(&gpu.queue, 0, [0.0, 0.0, 16.0, 8.0]);
    }
    assert_eq!(renderer.uniform_writes(), 0, "unchanged uniforms must skip write_buffer");

    // Mutating opacity triggers exactly one uniform write; repeating skips again.
    d.opacity = 0.75;
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    assert_eq!(renderer.uniform_writes(), 1);
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    assert_eq!(renderer.uniform_writes(), 1);

    // Mutating target() to a shifted layer triggers one write; repeating same target skips;
    // next prepare without target() restores window viewport with one write.
    renderer.target(&gpu.queue, 0, [4.0, 2.0, 16.0, 8.0]);
    assert_eq!(renderer.uniform_writes(), 2);
    renderer.target(&gpu.queue, 0, [4.0, 2.0, 16.0, 8.0]);
    assert_eq!(renderer.uniform_writes(), 2);
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    assert_eq!(renderer.uniform_writes(), 3);
    renderer.prepare(&gpu.device, &gpu.queue, &[d.clone()], (16, 8));
    assert_eq!(renderer.uniform_writes(), 3);

    // Staging path: set_staging invalidates cached uniforms so the next prepare stages uniforms
    // once, then steady-state frames stage zero additional uniform writes while texture bytes stage
    // via ByteRingPool.
    let staging = rune_staging::Staging::new(&gpu.device, &gpu.queue);
    renderer.set_staging(staging.clone());
    let uniforms_before_staging = renderer.uniform_writes();
    let _ = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
    let uniforms_after_first = renderer.uniform_writes();
    assert_eq!(
        uniforms_after_first,
        uniforms_before_staging + 1,
        "first frame after set_staging uploads uniforms once"
    );

    for id in 9..=15u64 {
        surface
            .push_bytes(solid_bgra(8, 4, [(id * 10) as u8, 128, 64, 255]), id)
            .unwrap();
        let p = render_with_staging(&gpu, &mut renderer, &staging, &[d.clone()], (16, 8), None);
        assert!(pixel(&p, 16, 0, 0)[3].abs_diff(191) <= 2);
    }
    assert_eq!(
        renderer.uniform_writes(),
        uniforms_after_first,
        "steady frames must stage zero uniform writes"
    );
}

#[test]
fn unchanged_frames_skip_redundant_uniform_writes() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    unchanged_frames_skip_redundant_uniform_writes_on(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn unchanged_frames_skip_redundant_uniform_writes_on_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    unchanged_frames_skip_redundant_uniform_writes_on(gpu);
}

fn timing_pool_reuses_resolve_and_readback_buffers_on(gpu: Gpu) {
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    surface.push_bytes(solid_bgra(8, 8, [0, 255, 0, 255]), 1).unwrap();

    // 1. Unobserved surfaces never acquire timing slots or allocate resolve/readback buffers.
    let target = Offscreen::new(&gpu.device, 8, 8);
    for _ in 0..5 {
        renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                timestamp_writes: renderer.timestamp_writes(),
                ..Default::default()
            });
            renderer.draw(&mut pass, 0);
        }
        target.copy(&mut encoder);
        renderer.submit(&gpu.queue, encoder);
        let _ = target.read(&gpu.device);
    }
    assert_eq!(renderer.timing_buffer_allocations(), 0, "unobserved surfaces must allocate 0 timing buffers");

    // 2. Unsubmitted prepare() followed by 12 synchronous observed timed frames reuses a single
    //    (resolve, readback) buffer pair across all 12 frames.
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
    let has_ts = gpu.device.features().contains(rune_gpu::Features::TIMESTAMP_QUERY);
    for frame in 0..12u64 {
        let p = render(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
        assert_eq!(pixel(&p, 8, 0, 0), [0, 255, 0, 255]);
        let timing = surface.timing().expect("timing recorded");
        assert!(timing.completed_at.is_some());
        if has_ts {
            let start = timing.gpu_start_seconds.unwrap_or_else(|| panic!("frame {frame}: missing gpu_start_seconds"));
            let end = timing.gpu_end_seconds.unwrap_or_else(|| panic!("frame {frame}: missing gpu_end_seconds"));
            assert!(end >= start && end > 0.0, "frame {frame}: invalid GPU timestamps {start}..{end}");
        }
    }
    if has_ts {
        assert_eq!(
            renderer.timing_buffer_allocations(),
            1,
            "12 synchronous timed frames must reuse 1 resolve/readback buffer pair"
        );
        assert_eq!(renderer.pooled_timing_buffers(), 1, "completed buffer pair must return to pool");
    }

    // 3. Queuing a burst larger than TIMING_SLOTS keeps total allocations bounded to <= TIMING_SLOTS.
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    surface.set_observer(Arc::new(move |t| {
        if t.completed_at.is_some() {
            done_tx.send(t).ok();
        }
    }));
    let burst = (TIMING_SLOTS as usize) * 3;
    for _ in 0..burst {
        renderer.prepare(&gpu.device, &gpu.queue, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: &target.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations { load: rune_gpu::LoadOp::Clear(rune_gpu::Color::TRANSPARENT), store: rune_gpu::StoreOp::Store },
                })],
                timestamp_writes: renderer.timestamp_writes(),
                ..Default::default()
            });
            renderer.draw(&mut pass, 0);
        }
        renderer.submit(&gpu.queue, encoder);
    }
    let mut timed = 0usize;
    for _ in 0..burst {
        let t = gpu
            .wait(&done_rx, std::time::Duration::from_secs(10))
            .expect("burst frame completion");
        if let Some((start, end)) = t.gpu_start_seconds.zip(t.gpu_end_seconds) {
            assert!(end >= start && end > 0.0, "invalid burst timestamps: {t:?}");
            timed += 1;
        }
    }
    if has_ts {
        assert!(timed > 0, "burst frames must still produce GPU timestamps");
        assert!(
            renderer.timing_buffer_allocations() <= TIMING_SLOTS as usize,
            "allocations ({}) must never exceed TIMING_SLOTS ({TIMING_SLOTS})",
            renderer.timing_buffer_allocations()
        );
        assert!(renderer.pooled_timing_buffers() >= 1 && renderer.pooled_timing_buffers() <= TIMING_SLOTS as usize);
    }
}

#[test]
fn repeated_timed_frames_produce_valid_gpu_timestamps() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    timing_pool_reuses_resolve_and_readback_buffers_on(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn repeated_timed_frames_reuse_timing_buffers_on_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    timing_pool_reuses_resolve_and_readback_buffers_on(gpu);
}

#[test]
fn oversized_frame_still_reports_device_limit_error() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    if max_dim >= 16384 {
        // NativeSurface::push_bytes caps dimensions at 16384 before reaching the importer.
        return;
    }
    let mut importer = SurfaceImporter::new(&gpu.device);
    let surface = NativeSurface::new();
    let too_wide = max_dim + 2;
    surface
        .push_bytes(
            ByteFrame {
                width: too_wide,
                height: 2,
                format: Format::Nv12Video,
                color: ColorInfo::default(),
                planes: [vec![16; (too_wide * 2) as usize], vec![128; too_wide as usize]],
            },
            1,
        )
        .unwrap();
    let err = importer.import(&gpu.queue, &surface).unwrap_err();
    assert!(err.contains("texture limit"), "unexpected error: {err}");
    assert_eq!(surface.last_error().as_deref(), Some(err.as_str()));
}

fn checkerboard_bgra(width: u32, height: u32) -> ByteFrame {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let v = if (x + y) % 2 == 0 { 0u8 } else { 255u8 };
            plane.extend_from_slice(&[v, v, v, 255]);
        }
    }
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [plane, Vec::new()],
    }
}

fn image_filter_nearest_upscale_downscale_and_dynamic_toggle_on(gpu: Gpu) {
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let surface = NativeSurface::new();
    surface.push_bytes(checkerboard_bgra(2, 2), 1).unwrap();

    let assert_crisp_8x = |px: &[u8], stride: u32, x_off: u32, label: &str| {
        let mut levels = std::collections::BTreeSet::new();
        for y in 0..16u32 {
            for x in 0..16u32 {
                let p = pixel(px, stride, x_off + x, y);
                let expected = if ((x / 8) + (y / 8)) % 2 == 0 { 0u8 } else { 255u8 };
                assert_eq!(p, [expected, expected, expected, 255], "{label}: mismatch at ({x}, {y})");
                levels.insert(p[0]);
            }
        }
        assert_eq!(levels.len(), 2, "{label}: Nearest must produce exactly 2 levels");
    };
    let assert_blurred_8x = |px: &[u8], stride: u32, x_off: u32, label: &str| {
        let mut levels = std::collections::BTreeSet::new();
        for y in 0..16u32 {
            for x in 0..16u32 {
                levels.insert(pixel(px, stride, x_off + x, y)[0]);
            }
        }
        assert!(levels.len() > 2, "{label}: Linear must blend into intermediate levels, got {levels:?}");
    };

    // Explicit per-draw place/filter on SurfaceDraw; with_image_filter updates `filter`.
    let linear_draw = SurfaceDraw {
        surface: surface.clone(),
        fit: SurfaceFit::Fill,
        place: SurfacePlace::CENTRED,
        filter: ImageFilter::Linear,
        before_instance: 0,
        rect: [0.0, 0.0, 16.0, 16.0],
        radii: [0.0; 4],
        clip: [-1e6, -1e6, 1e6, 1e6],
        fade: [0; 4],
        opacity: 1.0,
    };
    assert_eq!(linear_draw.filter, ImageFilter::Linear);
    assert_eq!(linear_draw.image_filter(), ImageFilter::Linear);
    let nearest_draw = linear_draw.clone().with_image_filter(ImageFilter::Nearest);
    assert_eq!(nearest_draw.filter, ImageFilter::Nearest);
    assert_eq!(nearest_draw.image_filter(), ImageFilter::Nearest);

    // Dynamic filter toggle on the same renderer & unchanged frame: Linear -> Nearest -> Linear.
    let p_lin1 = render(&gpu, &mut renderer, std::slice::from_ref(&linear_draw), (16, 16));
    assert_blurred_8x(&p_lin1, 16, 0, "initial Linear");

    let p_near = render(&gpu, &mut renderer, &[nearest_draw], (16, 16));
    assert_crisp_8x(&p_near, 16, 0, "toggled to Nearest");

    let p_lin2 = render(&gpu, &mut renderer, &[linear_draw], (16, 16));
    assert_blurred_8x(&p_lin2, 16, 0, "toggled back to Linear");

    // Same NativeSurface drawn twice in one frame: Linear on the left, Nearest on the right,
    // sharing one cached GPU import without duplicating textures.
    let left = draw(&surface, [0.0, 0.0, 16.0, 16.0]);
    let right = draw(&surface, [16.0, 0.0, 16.0, 16.0]).with_image_filter(ImageFilter::Nearest);
    let p_both = render(&gpu, &mut renderer, &[left.clone(), right.clone()], (32, 16));
    assert_eq!(renderer.draws.len(), 2);
    assert!(
        Arc::ptr_eq(&renderer.draws[0].imported, &renderer.draws[1].imported),
        "two draws of one NativeSurface must share one imported GPU frame"
    );
    assert_eq!(renderer.draws[0].filter, ImageFilter::Linear);
    assert_eq!(renderer.draws[1].filter, ImageFilter::Nearest);
    assert_blurred_8x(&p_both, 32, 0, "same frame Linear");
    assert_crisp_8x(&p_both, 32, 16, "same frame Nearest");

    // Swapping filters across reused Prepared slots updates each slot independently.
    let left_near = left.with_image_filter(ImageFilter::Nearest);
    let right_lin = right.with_image_filter(ImageFilter::Linear);
    let p_swapped = render(&gpu, &mut renderer, &[left_near, right_lin], (32, 16));
    assert!(Arc::ptr_eq(&renderer.draws[0].imported, &renderer.draws[1].imported));
    assert_eq!(renderer.draws[0].filter, ImageFilter::Nearest);
    assert_eq!(renderer.draws[1].filter, ImageFilter::Linear);
    assert_crisp_8x(&p_swapped, 32, 0, "swapped slot 0 Nearest");
    assert_blurred_8x(&p_swapped, 32, 16, "swapped slot 1 Linear");

    // Downscaling (8x8 checkerboard -> 4x4): Nearest point-samples without multi-tap averaging,
    // whereas Linear averages taps into intermediate grey values.
    let small = NativeSurface::new();
    small.push_bytes(checkerboard_bgra(8, 8), 2).unwrap();
    let down_lin = draw(&small, [0.0, 0.0, 4.0, 4.0]);
    let down_near = draw(&small, [0.0, 0.0, 4.0, 4.0]).with_image_filter(ImageFilter::Nearest);

    let p_down_lin = render(&gpu, &mut renderer, &[down_lin], (4, 4));
    let mut lin_mid = 0usize;
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = pixel(&p_down_lin, 4, x, y)[0];
            if v > 10 && v < 245 {
                lin_mid += 1;
            }
        }
    }
    assert_eq!(lin_mid, 16, "Linear downscale must average checkerboard into grey");

    let p_down_near = render(&gpu, &mut renderer, &[down_near], (4, 4));
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = pixel(&p_down_near, 4, x, y)[0];
            assert!(v == 0 || v == 255, "Nearest downscale must stay unblended at ({x}, {y}), got {v}");
        }
    }
}

#[test]
fn image_filter_nearest_upscale_downscale_and_dynamic_toggle() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    image_filter_nearest_upscale_downscale_and_dynamic_toggle_on(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn image_filter_nearest_upscale_downscale_and_dynamic_toggle_on_metal() {
    let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) else { return };
    image_filter_nearest_upscale_downscale_and_dynamic_toggle_on(gpu);
}

#[test]
fn rgba16float_and_linear_color_uniform_mapping() {
    let bt601_srgb = ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let bt709_p3 = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 };
    let linear_srgb = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::Srgb };

    // Existing SDR format/transfer codes remain bit-identical.
    assert_eq!(color_uniform(Format::Bgra, bt601_srgb, false, 1.0), [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(color_uniform(Format::Bgra, bt601_srgb, true, 0.5), [0.0, 0.0, 2.0, 0.5]);
    assert_eq!(color_uniform(Format::Nv12Video, bt709_p3, false, 1.0), [1.0, 3.0, 1.0, 1.0]);
    assert_eq!(color_uniform(Format::Nv12Full, bt709_p3, true, 0.75), [2.0, 3.0, 3.0, 0.75]);

    // Rgba16Float uses single-plane RGB format code 0.0; Transfer::Linear uses 4.0 (linear) / 5.0 (srgb_blend).
    assert_eq!(color_uniform(Format::Rgba16Float, linear_srgb, false, 1.0), [0.0, 1.0, 4.0, 1.0]);
    assert_eq!(color_uniform(Format::Rgba16Float, linear_srgb, true, 0.25), [0.0, 1.0, 5.0, 0.25]);
    assert_eq!(color_uniform(Format::Rgba16Float, bt601_srgb, false, 1.0), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn p010_bt2020_pq_and_hlg_color_uniform_mapping() {
    let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    let bt601_srgb = ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let bt2020_p3 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 };
    let pq_2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Pq, gamut: ColorGamut::Bt2020 };
    let hlg_2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Hlg, gamut: ColorGamut::Bt2020 };

    // P010Video/P010Full map to 3.0/4.0; Matrix::Bt2020 sets bit 2 (4.0); ColorGamut::Bt2020 sets bit 3 (8.0).
    assert_eq!(color_uniform(Format::P010Video, bt2020, false, 1.0), [3.0, 12.0, 1.0, 1.0]);
    assert_eq!(color_uniform(Format::P010Full, bt2020, true, 0.5), [4.0, 12.0, 3.0, 0.5]);
    assert_eq!(color_uniform(Format::P010Video, bt601_srgb, false, 1.0), [3.0, 0.0, 0.0, 1.0]);
    assert_eq!(color_uniform(Format::Nv12Video, bt2020_p3, false, 1.0), [1.0, 6.0, 1.0, 1.0]);

    // PQ uses transfer codes 6.0 (linear) / 7.0 (srgb_blend); HLG uses 8.0 (linear) / 9.0 (srgb_blend).
    assert_eq!(color_uniform(Format::P010Video, pq_2020, false, 1.0), [3.0, 12.0, 6.0, 1.0]);
    assert_eq!(color_uniform(Format::P010Video, pq_2020, true, 1.0), [3.0, 12.0, 7.0, 1.0]);
    assert_eq!(color_uniform(Format::P010Video, hlg_2020, false, 0.5), [3.0, 12.0, 8.0, 0.5]);
    assert_eq!(color_uniform(Format::P010Full, hlg_2020, true, 0.5), [4.0, 12.0, 9.0, 0.5]);
}

#[test]
fn smart_invert_flag_in_color_uniform_and_video_shader() {
    let bt601_srgb = ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb };
    let bt709_p3 = ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::DisplayP3 };

    assert_eq!(SURFACE_FLAG_INVERT, 64);
    assert_eq!(color_uniform(Format::Bgra, bt601_srgb, false, -1.0), [0.0, 64.0, 0.0, 1.0]);
    assert_eq!(color_uniform(Format::Bgra, bt601_srgb, true, -0.5), [0.0, 64.0, 2.0, 0.5]);
    assert_eq!(color_uniform(Format::Nv12Video, bt709_p3, true, -0.75), [1.0, 67.0, 3.0, 0.75]);

    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let surface = NativeSurface::new();
    // BGRA [102, 51, 204, 255] = RGB (204, 51, 102) -> Smart Invert pre-inversion yields (51, 204, 153).
    surface.push_bytes(solid_bgra(8, 8, [102, 51, 204, 255]), 1).unwrap();
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let plain = draw(&surface, [0.0, 0.0, 8.0, 8.0]);
    let inverted = plain.clone().with_invert_colors(true);
    assert!(!plain.invert_colors());
    assert!(inverted.invert_colors());

    let p_plain = render(&gpu, &mut renderer, &[plain], (8, 8));
    let px_plain = pixel(&p_plain, 8, 4, 4);
    assert!(
        px_plain[0].abs_diff(204) <= 1 && px_plain[1].abs_diff(51) <= 1 && px_plain[2].abs_diff(102) <= 1 && px_plain[3] == 255,
        "plain video pixel: {px_plain:?}",
    );

    let p_inv = render(&gpu, &mut renderer, &[inverted], (8, 8));
    let px_inv = pixel(&p_inv, 8, 4, 4);
    assert!(
        px_inv[0].abs_diff(51) <= 1 && px_inv[1].abs_diff(204) <= 1 && px_inv[2].abs_diff(153) <= 1 && px_inv[3] == 255,
        "pre-inverted video pixel: {px_inv:?}",
    );
}

#[test]
fn surface_damage_tracker_matches_inline_and_spilled_prev_lists() {
    let make_draw = |key: usize, draw_index: usize, before_instance: u32, revision: u64, x: u32| {
        let rect = [x as f32, 0.0, 10.0, 10.0];
        let clip = [0.0, 0.0, 1000.0, 100.0];
        super::damage::TrackedSurfaceDraw {
            key,
            draw_index,
            before_instance,
            enclosing_scope: 0,
            in_plain_scope: true,
            revision,
            frame_id: revision,
            geom: super::damage::SurfaceGeomStamp {
                place: SurfacePlace::CENTRED,
                filter: ImageFilter::Linear,
                fit: SurfaceFit::Fit,
                rect: rect.map(f32::to_bits),
                radii: [0.0f32; 4].map(f32::to_bits),
                clip: clip.map(f32::to_bits),
                fade: [0; 4],
                opacity: 1.0f32.to_bits(),
                upright_size: [10, 10],
                crop_bits: [0.0f32, 0.0, 10.0, 10.0].map(f32::to_bits),
                orient: Orient::UP,
                mirrored: false,
                format_tag: 0,
                color: ColorInfo::default(),
                hdr_peak_bits: u32::MAX,
                punch: false,
            },
            rect,
            clip,
            image_rect: [0.0, 0.0, 10.0, 10.0],
            coded_size: [10, 10],
            biplanar: false,
            is_full_crop: true,
            exact: true,
            screen_bounds: Some([x, 0, x + 10, 10]),
            byte_delta: None,
        }
    };

    let mut tracker = super::damage::SurfaceDamageTracker::default();
    assert!(tracker.update(Vec::new(), false, 1.0, (1000, 100)));
    tracker.mark_committed();

    // Exactly at the inline capacity (16).
    let inline_draws: Vec<_> =
        (0..16).map(|i| make_draw(i, i, (i + 1) as u32, 1, (i * 12) as u32)).collect();
    assert!(!tracker.update(inline_draws.clone(), false, 1.0, (1000, 100)));
    tracker.mark_committed();
    assert!(tracker.update(inline_draws, false, 1.0, (1000, 100)));
    assert!(tracker.active_rects().is_empty());
    assert!(tracker.removed_rects().is_empty());
    assert!(tracker.changed_befores().is_empty());

    // Spilled past 16 (20 committed draws), including duplicate key 77 at indices 3 and 18.
    let make_spilled = |rev_a: u64, rev_b: u64| -> Vec<_> {
        (0..20)
            .map(|i| {
                let key = if i == 3 || i == 18 { 77 } else { 100 + i };
                let rev = if i == 3 {
                    rev_a
                } else if i == 18 {
                    rev_b
                } else {
                    1
                };
                make_draw(key, i, (i + 1) as u32, rev, (i * 12) as u32)
            })
            .collect()
    };
    tracker.mark_committed();
    assert!(!tracker.update(make_spilled(1, 1), false, 1.0, (1000, 100)));
    tracker.mark_committed();
    assert!(tracker.update(make_spilled(1, 1), false, 1.0, (1000, 100)));

    // Only the second duplicate entry (index 18, before_instance 19) bumped its revision.
    assert!(!tracker.update(make_spilled(1, 2), false, 1.0, (1000, 100)));
    assert_eq!(tracker.changed_befores(), &[19]);
    assert_eq!(tracker.active_rects(), &[[216, 0, 226, 10]]);
    assert!(tracker.removed_rects().is_empty());
    assert!(!tracker.force_whole());

    // Dropping index 18 forces fallback scan matching for index 19 and removes only index 18.
    let mut trimmed = make_spilled(1, 1);
    trimmed.remove(18);
    assert!(!tracker.update(trimmed, false, 1.0, (1000, 100)));
    assert_eq!(tracker.changed_befores(), &[19]);
    assert!(tracker.active_rects().is_empty());
    assert_eq!(tracker.removed_rects(), &[[216, 0, 226, 10]]);
    assert!(!tracker.force_whole());
}

#[test]
fn collect_dedup_sampled_surfaces_preserves_order_and_deduplicates_pairs() {
    use std::num::NonZeroU64;

    let id = |n: u64| NativeSurfaceId::from_non_zero(NonZeroU64::new(n).unwrap());
    let s1_a = SampledSurfaceFrame { surface_id: id(1), frame_id: 10 };
    let s1_b = SampledSurfaceFrame { surface_id: id(1), frame_id: 20 };
    let s2_a = SampledSurfaceFrame { surface_id: id(2), frame_id: 10 };

    let mut out = Vec::new();
    super::submit::collect_dedup_sampled_surfaces(std::iter::empty(), &mut out);
    assert!(out.is_empty());
    assert_eq!(out.capacity(), 0, "empty sample collection must not allocate");

    super::submit::collect_dedup_sampled_surfaces([s1_a, s2_a, s1_a, s1_b, s2_a], &mut out);
    assert_eq!(out, vec![s1_a, s2_a, s1_b]);

    super::submit::collect_dedup_sampled_surfaces(std::iter::empty(), &mut out);
    assert!(out.is_empty(), "subsequent collection must clear stale entries");
}

#[test]
fn collect_sampled_surfaces_tracks_drawn_latched_frames_without_timestamp_queries() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut out = Vec::new();

    let encode_and_submit = |renderer: &mut SurfaceRenderer, draws: &[SurfaceDraw], draw_count: usize, after_prepare: &dyn Fn()| {
        renderer.prepare(&gpu.device, &gpu.queue, draws, (16, 16));
        assert!(renderer.timestamp_writes().is_none(), "sampling must not enable GPU timestamp queries");
        let target = Offscreen::new(&gpu.device, 16, 16);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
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
                timestamp_writes: renderer.timestamp_writes(),
                ..Default::default()
            });
            for i in 0..draw_count {
                renderer.draw(&mut pass, i);
            }
        }
        after_prepare();
        renderer.submit(&gpu.queue, encoder);
    };

    // Sampling stays off and allocation-free until `set_collect_sampled_surfaces(true)`.
    let disabled = NativeSurface::new();
    disabled.push_bytes(solid_bgra(4, 4, [5, 5, 5, 255]), 7).unwrap();
    encode_and_submit(&mut renderer, &[draw(&disabled, [0.0, 0.0, 8.0, 8.0])], 1, &|| {});
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty());
    assert_eq!(out.capacity(), 0);

    renderer.set_collect_sampled_surfaces(true);

    // Frameless surface and zero-sized rect produce no sampled entries and zero allocation.
    let empty = NativeSurface::new();
    let zero = NativeSurface::new();
    zero.push_bytes(solid_bgra(4, 4, [1, 2, 3, 255]), 99).unwrap();
    let skipped_draws = [draw(&empty, [0.0, 0.0, 8.0, 8.0]), draw(&zero, [0.0, 0.0, 0.0, 8.0])];
    encode_and_submit(&mut renderer, &skipped_draws, 0, &|| {});
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty());
    assert_eq!(out.capacity(), 0);

    // Publish A (10) then B (20) before prepare; draw s1 twice (deduped), s2 once, leave s3 undrawn.
    let s1 = NativeSurface::new();
    let s2 = NativeSurface::new();
    let s3 = NativeSurface::new();
    s1.push_bytes(solid_bgra(4, 4, [10, 0, 0, 255]), 10).unwrap();
    s1.push_bytes(solid_bgra(4, 4, [20, 0, 0, 255]), 20).unwrap();
    s2.push_bytes(solid_bgra(4, 4, [0, 30, 0, 255]), 30).unwrap();
    s3.push_bytes(solid_bgra(4, 4, [0, 0, 40, 255]), 40).unwrap();

    // Push C (30) onto s1 after prepare; the submitted draw must still report latched B (20).
    let draws = [
        draw(&s1, [0.0, 0.0, 8.0, 8.0]),
        draw(&s1, [8.0, 0.0, 8.0, 8.0]),
        draw(&s2, [0.0, 8.0, 8.0, 8.0]),
        draw(&s3, [8.0, 8.0, 8.0, 8.0]),
    ];
    encode_and_submit(&mut renderer, &draws, 3, &|| {
        s1.push_bytes(solid_bgra(4, 4, [30, 0, 0, 255]), 30).unwrap();
    });
    renderer.collect_sampled_surfaces(&mut out);
    assert_eq!(
        out,
        vec![
            SampledSurfaceFrame { surface_id: s1.id(), frame_id: 20 },
            SampledSurfaceFrame { surface_id: s2.id(), frame_id: 30 },
        ]
    );
    assert_eq!(renderer.timing_buffer_allocations(), 0);

    // Next draw with no surfaces clears the collected slice.
    encode_and_submit(&mut renderer, &[], 0, &|| {});
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty());
}

#[test]
fn surface_draw_visible_checks_rect_clip_and_viewport_intersection() {
    let vp = [0.0, 0.0, 16.0, 16.0];
    let full = [-1e6, -1e6, 1e6, 1e6];
    assert!(surface_draw_visible([0.0, 0.0, 8.0, 8.0], full, vp));
    assert!(surface_draw_visible([15.5, 0.0, 8.0, 8.0], full, vp));
    assert!(surface_draw_visible([-4.0, -4.0, 8.0, 8.0], full, vp));
    assert!(surface_draw_visible([20.0, 20.0, 4.0, 4.0], full, [18.0, 18.0, 8.0, 8.0]));
    // Offscreen or zero-area touching edges.
    assert!(!surface_draw_visible([16.0, 0.0, 8.0, 8.0], full, vp));
    assert!(!surface_draw_visible([24.0, 0.0, 8.0, 8.0], full, vp));
    assert!(!surface_draw_visible([-8.0, 0.0, 8.0, 8.0], full, vp));
    assert!(!surface_draw_visible([0.0, 16.0, 8.0, 8.0], full, vp));
    assert!(!surface_draw_visible([0.0, 0.0, 0.0, 8.0], full, vp));
    assert!(!surface_draw_visible([0.0, 0.0, 8.0, 8.0], full, [0.0, 0.0, 0.0, 16.0]));
    // Disjoint/empty clip and empty triple intersection (rect ∩ vp and rect ∩ clip non-empty).
    assert!(!surface_draw_visible([0.0, 0.0, 8.0, 8.0], [8.0, 0.0, 16.0, 8.0], vp));
    assert!(!surface_draw_visible([0.0, 0.0, 8.0, 8.0], [4.0, 2.0, 4.0, 6.0], vp));
    assert!(!surface_draw_visible([0.0, 0.0, 24.0, 8.0], [16.0, 0.0, 24.0, 8.0], vp));
    assert!(!surface_draw_visible([f32::NAN, 0.0, 8.0, 8.0], full, vp));
    assert!(!surface_draw_visible([0.0, 0.0, 8.0, 8.0], [0.0, 0.0, f32::INFINITY, 8.0], vp));
}

#[test]
fn collect_sampled_surfaces_skips_offscreen_and_preserves_multi_prepare_order() {
    let Some(gpu) = Gpu::headless_wgpu() else { return };
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.set_collect_sampled_surfaces(true);
    let target = Offscreen::new(&gpu.device, 16, 16);
    let mut out = Vec::new();
    let make = |id: u64| {
        let s = NativeSurface::new();
        s.push_bytes(solid_bgra(4, 4, [1, 2, 3, 255]), id).unwrap();
        s
    };
    let s1 = make(1);
    let s2 = make(2);
    let s3 = make(3);
    let draw_indices = |r: &SurfaceRenderer, enc: &mut rune_gpu::CommandEncoder, ids: &[usize]| {
        let mut pass = enc.begin_render_pass(&rune_gpu::RenderPassDescriptor {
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
        for &i in ids {
            r.draw(&mut pass, i);
        }
    };

    // Offscreen and clipped-away draws produce no samples; `target()` updates visibility.
    let mut clipped = draw(&s2, [0.0, 0.0, 8.0, 8.0]);
    clipped.clip = [10.0, 0.0, 16.0, 8.0];
    let mut clipped_outside_vp = draw(&s3, [0.0, 0.0, 24.0, 8.0]);
    clipped_outside_vp.clip = [16.0, 0.0, 24.0, 8.0];
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&s1, [20.0, 0.0, 8.0, 8.0]), clipped, clipped_outside_vp],
        (16, 16),
    );
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    draw_indices(&renderer, &mut enc, &[0, 1, 2]);
    renderer.submit(&gpu.queue, enc);
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty(), "offscreen/clipped draws must not record samples: {out:?}");
    renderer.target(&gpu.queue, 0, [16.0, 0.0, 16.0, 16.0]);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    draw_indices(&renderer, &mut enc, &[0]);
    renderer.submit(&gpu.queue, enc);
    renderer.collect_sampled_surfaces(&mut out);
    assert_eq!(out, vec![SampledSurfaceFrame { surface_id: s1.id(), frame_id: 1 }]);

    // Reverse draw order plus intermediate re-prepare (e.g. scaled pass) and trailing empty prepare
    // keep all earlier visible samples in first-drawn order until submit.
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.prepare(
        &gpu.device,
        &gpu.queue,
        &[draw(&s1, [0.0, 0.0, 8.0, 8.0]), draw(&s2, [0.0, 0.0, 8.0, 8.0])],
        (16, 16),
    );
    draw_indices(&renderer, &mut enc, &[1, 0]);
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&s3, [0.0, 0.0, 8.0, 8.0])], (16, 16));
    draw_indices(&renderer, &mut enc, &[0]);
    s1.push_bytes(solid_bgra(4, 4, [9, 9, 9, 255]), 11).unwrap();
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&s1, [0.0, 0.0, 8.0, 8.0])], (16, 16));
    draw_indices(&renderer, &mut enc, &[0]);
    renderer.prepare(&gpu.device, &gpu.queue, &[], (16, 16));
    renderer.submit(&gpu.queue, enc);
    renderer.collect_sampled_surfaces(&mut out);
    assert_eq!(
        out,
        vec![
            SampledSurfaceFrame { surface_id: s2.id(), frame_id: 2 },
            SampledSurfaceFrame { surface_id: s1.id(), frame_id: 1 },
            SampledSurfaceFrame { surface_id: s3.id(), frame_id: 3 },
            SampledSurfaceFrame { surface_id: s1.id(), frame_id: 11 },
        ]
    );

    // Aborted (unsubmitted) draw is discarded when the next frame starts, and turning off clears.
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.prepare(&gpu.device, &gpu.queue, &[draw(&s3, [0.0, 0.0, 8.0, 8.0])], (16, 16));
    draw_indices(&renderer, &mut enc, &[0]);
    drop(enc);
    renderer.set_collect_sampled_surfaces(true);
    let enc = gpu.device.create_command_encoder(&Default::default());
    renderer.submit(&gpu.queue, enc);
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty());
    renderer.set_collect_sampled_surfaces(false);
    renderer.collect_sampled_surfaces(&mut out);
    assert!(out.is_empty());
}
