use super::*;
use crate::{Color, Cx, El, Env, Runtime, WindowBackdrop, el, text};

fn render_with_damage(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut Runtime<String>,
    size: (u32, u32),
    arm: bool,
) -> (Vec<u8>, Drawn) {
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("damaged-test-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_DST
            | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "damaged-test-readback", size.0, size.1, 4);
    let clear = rt.clear_color();
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    if arm {
        renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, size.0, size.1]], clear, size, OFFSCREEN_FORMAT, true);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    if !(renderer.armed() && renderer.draw_armed(&mut encoder, &view)) {
        renderer.draw_timed(&mut encoder, &view, clear, None);
    }
    let drawn = renderer.damage_drawn();
    readback.copy_from(&mut encoder, &texture);
    renderer.submit(&gpu.queue, encoder);
    (readback.read(&gpu.device), drawn)
}

#[test]
fn transparent_window_with_active_backdrop_does_not_ghost_previous_text_under_damage() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (240u32, 80u32);
    #[allow(clippy::ptr_arg, reason = "the view's state type is the signature's, by reference")]
    fn view(label: &String, cx: &mut Cx<String>) -> El {
        let bg = if cx.window_backdrop().is_active() {
            Color::TRANSPARENT
        } else {
            Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(bg)
            .child(text(label.as_str()).color(Color::WHITE))
    }

    let mut rt = Runtime::new("MicaAlt".to_owned(), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.core_mut().transparent = true;
    rt.set_window_backdrop(WindowBackdrop::Mica);
    rt.frame(0.0);
    assert_eq!(rt.clear_color(), [0.0; 4]);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    // Frame 0 primes direct; frame 1 allocates & catches up the retained transparent texture whole.
    assert_eq!(render_with_damage(&gpu, &mut renderer, &mut rt, size, true).1, Ok(KeptDraw::Whole));
    let (frame1, drawn1) = render_with_damage(&gpu, &mut renderer, &mut rt, size, true);
    assert_eq!(drawn1, Ok(KeptDraw::Whole), "second transparent damage frame catches up whole");
    assert!(frame1.as_chunks::<4>().0.iter().any(|px| px[3] > 0), "frame 1 must draw visible glyphs");

    // Frame 2 replaces the text with shorter "Mica" over the transparent root: the non-blending
    // transparent clear pipeline must erase the old glyphs completely with zero ghosting.
    rt.update(|s, tx| {
        *s = "Mica".to_owned();
        tx.instant();
    });
    rt.frame(0.0);
    let (frame2, drawn2) = render_with_damage(&gpu, &mut renderer, &mut rt, size, true);
    assert_eq!(drawn2, Ok(KeptDraw::Partial), "transparent [0; 4] partial damage succeeds via non-blending clear");

    // Non-zero translucent clears (0 < alpha < 1) still decline partial damage.
    renderer.arm_damage(&gpu.device, &gpu.queue, &[[0, 0, size.0, size.1]], [0.0, 0.0, 0.0, 0.5], size, OFFSCREEN_FORMAT, true);
    assert_eq!(renderer.damage_drawn(), Err("clear"), "non-zero translucent clear must still decline partial damage");

    // Compare against a fresh render of the same "Mica" tree into a clean transparent target.
    let mut fresh_rt = Runtime::new("Mica".to_owned(), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    fresh_rt.core_mut().transparent = true;
    fresh_rt.set_window_backdrop(WindowBackdrop::Mica);
    fresh_rt.frame(0.0);
    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (fresh, _) = render_with_damage(&gpu, &mut fresh_renderer, &mut fresh_rt, size, false);
    assert!(fresh.as_chunks::<4>().0.iter().any(|px| px[3] > 0), "fresh render must draw visible glyphs");
    assert_ne!(frame1, fresh, "MicaAlt and Mica must differ in rendered pixels");

    assert_eq!(
        frame2, fresh,
        "transparent window with active backdrop must not retain previous frame's text pixels",
    );

    // Opaque window (clear[3] == 1.0) still takes partial damage cleanly and matches a fresh render.
    let mut opaque_rt = Runtime::new("MicaAlt".to_owned(), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    opaque_rt.frame(0.0);
    assert_eq!(opaque_rt.clear_color()[3], 1.0);
    let mut opaque_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    assert_eq!(render_with_damage(&gpu, &mut opaque_renderer, &mut opaque_rt, size, true).1, Ok(KeptDraw::Whole));
    let (_, op1) = render_with_damage(&gpu, &mut opaque_renderer, &mut opaque_rt, size, true);
    assert_eq!(op1, Ok(KeptDraw::Whole), "kept catch-up frame draws whole and must present whole");
    opaque_rt.update(|s, tx| {
        *s = "Mica".to_owned();
        tx.instant();
    });
    opaque_rt.frame(0.0);
    let (opaque_frame2, op2) = render_with_damage(&gpu, &mut opaque_renderer, &mut opaque_rt, size, true);
    assert_eq!(op2, Ok(KeptDraw::Partial), "opaque partial damage must succeed on frame 2");
    let mut opaque_fresh_rt = Runtime::new("Mica".to_owned(), view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    opaque_fresh_rt.frame(0.0);
    let mut opaque_fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (opaque_fresh, _) = render_with_damage(&gpu, &mut opaque_fresh_renderer, &mut opaque_fresh_rt, size, false);
    assert_eq!(opaque_frame2, opaque_fresh, "opaque partial damage must match fresh render");
}

#[cfg(all(not(target_arch = "wasm32"), feature = "media"))]
#[test]
fn surface_to_empty_surface_catchup_requests_whole_present() {
    use crate::native_surface::{ByteFrame, ColorInfo, Format, NativeSurface, SurfaceFit};

    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (120u32, 80u32);
    fn view(surface: &NativeSurface, _: &mut Cx<NativeSurface>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 })
            .child(el().w_full().h_full().native_surface(surface, SurfaceFit::Fill))
    }

    let loaded = NativeSurface::new();
    let mut bgra = Vec::with_capacity((size.0 * size.1 * 4) as usize);
    for _ in 0..(size.0 * size.1) {
        bgra.extend_from_slice(&[0, 0, 255, 255]); // opaque red in BGRA
    }
    loaded
        .push_bytes(ByteFrame { width: size.0, height: size.1, format: Format::Bgra, color: ColorInfo::default(), planes: [bgra, vec![]] }, 1)
        .unwrap();
    let empty = NativeSurface::new();

    let mut rt = Runtime::new(loaded, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    let mut step = |rt: &mut Runtime<NativeSurface>, rect: [u32; 4]| -> Drawn {
        rt.frame(0.0);
        let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
            label: Some("damaged-surface-test-target"),
            size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: rune_gpu::TextureDimension::D2,
            format: OFFSCREEN_FORMAT,
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let clear = rt.clear_color();
        renderer.set_fade_stops(rt.fade_stops());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.prepare_surfaces(&gpu.device, &gpu.queue, &rt.surfaces, size);
        renderer.arm_damage(&gpu.device, &gpu.queue, &[rect], clear, size, OFFSCREEN_FORMAT, true);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        if !(renderer.armed() && renderer.draw_armed(&mut encoder, &view)) {
            renderer.draw_timed(&mut encoder, &view, clear, None);
        }
        let drawn = renderer.damage_drawn();
        renderer.submit(&gpu.queue, encoder);
        drawn
    };

    // Frame 1: active NativeSurface draws whole and leaves the kept frame behind.
    assert_eq!(step(&mut rt, [0, 0, 16, 16]), Err("surface"));

    // Frame 2: switching to a new tab whose NativeSurface has no frame yet catches up the kept
    // frame by drawing whole; Windows must present the whole window, not just the 16x16 rect.
    rt.update(|s, tx| {
        *s = empty;
        tx.instant();
    });
    for _ in 0..2 { assert_eq!(step(&mut rt, [0, 0, 16, 16]), Ok(KeptDraw::Whole)); }
    // Kept frame is now current and synced with the last whole present, so partial redraw resumes.
    assert_eq!(step(&mut rt, [0, 0, 16, 16]), Ok(KeptDraw::Partial));
}

fn render_target_with_usage(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut Runtime<u8>,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    rects: Option<&[[u32; 4]]>,
    copy_dst: bool,
) -> (Vec<u8>, Drawn) {
    let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
        | rune_gpu::TextureUsages::COPY_SRC
        | if copy_dst { rune_gpu::TextureUsages::COPY_DST } else { rune_gpu::TextureUsages::empty() };
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("damaged-mode-test-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let readback = rune_staging::Readback::new(&gpu.device, "damaged-mode-test-readback", size.0, size.1, 4);
    let clear = rt.clear_color();
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    if let Some(rects) = rects {
        renderer.arm_damage(&gpu.device, &gpu.queue, rects, clear, size, format, copy_dst);
    }
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &view, clear);
    let drawn = renderer.damage_drawn();
    readback.copy_from(&mut encoder, &texture);
    renderer.submit(&gpu.queue, encoder);
    (readback.read(&gpu.device), drawn)
}

#[test]
fn non_copy_dst_blit_fallback_and_copy_path_match_fresh_and_clip_to_damage_rect() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let size = (160u32, 80u32);
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let left = if *phase == 0 {
            Color { r: 0.9, g: 0.1, b: 0.1, a: 1.0 }
        } else {
            Color { r: 0.1, g: 0.9, b: 0.1, a: 1.0 }
        };
        let right = if *phase == 0 {
            Color { r: 0.1, g: 0.2, b: 0.9, a: 1.0 }
        } else {
            Color { r: 0.95, g: 0.85, b: 0.1, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.1, g: 0.1, b: 0.12, a: 1.0 })
            .child(el().absolute(10.0, 16.0).size(40.0, 40.0).fill(left))
            .child(el().absolute(100.0, 16.0).size(40.0, 40.0).fill(right))
    }

    for (format, srgb_blend) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
        for copy_dst in [true, false] {
            let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            rt.core_mut().set_srgb_blend(srgb_blend);
            rt.frame(0.0);

            let mut renderer = Renderer::new(&gpu.device, format);
            // Frame 0 primes direct; frame 1 allocates & catches up whole and copies or blits to target.
            assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size, format, Some(&[[100, 16, 40, 40]]), copy_dst).1, Ok(KeptDraw::Whole));
            let (frame1, d1) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, format, Some(&[[100, 16, 40, 40]]), copy_dst);
            assert_eq!(d1, Ok(KeptDraw::Whole), "catch-up frame must draw whole ({format:?}, copy_dst={copy_dst})");

            let mut fresh1_rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            fresh1_rt.core_mut().set_srgb_blend(srgb_blend);
            fresh1_rt.frame(0.0);
            let mut fresh_renderer = Renderer::new(&gpu.device, format);
            let (fresh1, _) = render_target_with_usage(&gpu, &mut fresh_renderer, &mut fresh1_rt, size, format, None, copy_dst);
            assert_eq!(frame1, fresh1, "frame 1 must match fresh render ({format:?}, copy_dst={copy_dst})");

            // Frame 2: change both boxes in the scene, but arm only the right box.
            // Scissor clipping must update the right box and keep the left box from frame 1.
            rt.update(|p, tx| {
                *p = 1;
                tx.instant();
            });
            rt.frame(0.0);
            let (clipped, d2) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, format, Some(&[[96, 12, 48, 48]]), copy_dst);
            assert_eq!(d2, Ok(KeptDraw::Partial), "frame 2 must redraw partially ({format:?}, copy_dst={copy_dst})");

            let px = |buf: &[u8], x: u32, y: u32| -> [u8; 4] {
                let at = ((y * size.0 + x) * 4) as usize;
                [buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]
            };
            assert_eq!(
                px(&clipped, 30, 36),
                px(&frame1, 30, 36),
                "pixels outside the armed rect must keep frame 1 content ({format:?}, copy_dst={copy_dst})",
            );
            assert_ne!(
                px(&clipped, 120, 36),
                px(&frame1, 120, 36),
                "pixels inside the armed rect must update to frame 2 content ({format:?}, copy_dst={copy_dst})",
            );

            // Frame 3: arm both boxes so retained matches a fresh phase-1 render byte-for-byte.
            let (frame3, d3) = render_target_with_usage(
                &gpu,
                &mut renderer,
                &mut rt,
                size,
                format,
                Some(&[[8, 12, 48, 48], [96, 12, 48, 48]]),
                copy_dst,
            );
            assert_eq!(d3, Ok(KeptDraw::Partial));
            let mut fresh2_rt = Runtime::new(1u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
            fresh2_rt.core_mut().set_srgb_blend(srgb_blend);
            fresh2_rt.frame(0.0);
            let (fresh2, _) = render_target_with_usage(&gpu, &mut fresh_renderer, &mut fresh2_rt, size, format, None, copy_dst);
            assert_eq!(frame3, fresh2, "full damage update must match fresh render ({format:?}, copy_dst={copy_dst})");
        }
    }
}

#[test]
fn format_switch_and_resize_invalidate_retained_damage_on_blit_path() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let color = if *phase == 0 {
            Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }
        } else {
            Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.12, g: 0.12, b: 0.14, a: 1.0 })
            .child(el().absolute(12.0, 12.0).size(48.0, 32.0).fill(color))
    }

    let size1 = (120u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size1.0 as f32, size1.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // Prime, catch-up whole, then partial on Rgba8Unorm without COPY_DST.
    for _ in 0..2 { assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size1, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), false).1, Ok(KeptDraw::Whole)); }
    assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size1, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), false).1, Ok(KeptDraw::Partial));

    // Blend/format switch invalidates retained texture and blit pipeline -> primes, catches up, resumes partial.
    renderer.set_format(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    rt.core_mut().set_srgb_blend(false);
    rt.frame(0.0);
    assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size1, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false).1, Ok(KeptDraw::Whole));
    let (after_fmt, d3) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size1, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false);
    assert_eq!(d3, Ok(KeptDraw::Whole), "format switch must invalidate retained damage texture");
    let (_, d4) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size1, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false);
    assert_eq!(d4, Ok(KeptDraw::Partial), "partial redraw resumes after format-switch catch-up");

    let mut fresh_rt = Runtime::new(0u8, view, (size1.0 as f32, size1.1 as f32), Env::new(true, 1.0));
    fresh_rt.core_mut().set_srgb_blend(false);
    fresh_rt.frame(0.0);
    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT_LINEAR);
    let (fresh_fmt, _) = render_target_with_usage(&gpu, &mut fresh_renderer, &mut fresh_rt, size1, OFFSCREEN_FORMAT_LINEAR, None, false);
    assert_eq!(after_fmt, fresh_fmt, "format-switch catch-up must match fresh render");

    // Resize invalidates retained texture -> must catch up whole, then resume partial.
    let size2 = (160u32, 96u32);
    rt.set_viewport((size2.0 as f32, size2.1 as f32), 1.0);
    rt.update(|p, tx| {
        *p = 1;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size2, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false).1, Ok(KeptDraw::Whole));
    let (after_resize, d5) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size2, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false);
    assert_eq!(d5, Ok(KeptDraw::Whole), "resize must invalidate retained damage texture");
    let (_, d6) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size2, OFFSCREEN_FORMAT_LINEAR, Some(&[[10, 10, 52, 36]]), false);
    assert_eq!(d6, Ok(KeptDraw::Partial), "partial redraw resumes at new size");

    let mut fresh_resized = Runtime::new(1u8, view, (size2.0 as f32, size2.1 as f32), Env::new(true, 1.0));
    fresh_resized.core_mut().set_srgb_blend(false);
    fresh_resized.frame(0.0);
    let (fresh_r, _) = render_target_with_usage(&gpu, &mut fresh_renderer, &mut fresh_resized, size2, OFFSCREEN_FORMAT_LINEAR, None, false);
    assert_eq!(after_resize, fresh_r, "resized catch-up must match fresh render");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_unseen_drops_retained_damage_texture_and_wakes_cleanly() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(phase: &u8, _: &mut Cx<u8>) -> El {
        let color = if *phase == 0 {
            Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }
        } else {
            Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 }
        };
        el().w_full()
            .h_full()
            .fill(Color { r: 0.12, g: 0.12, b: 0.14, a: 1.0 })
            .child(el().absolute(12.0, 12.0).size(48.0, 32.0).fill(color))
    }

    let size = (120u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("baseline poll");

    #[cfg(feature = "test-gpu-counters")]
    let base_textures = gpu.device.get_internal_counters().hal.textures.read();

    // First armed frame primes without allocating; second allocates & catches up; third is partial.
    assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true).1, Ok(KeptDraw::Whole));
    assert!(!renderer.has_retained_damage());
    assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true).1, Ok(KeptDraw::Whole));
    let (before_hide, d2) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true);
    assert_eq!(d2, Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());
    #[cfg(feature = "test-gpu-counters")]
    assert_eq!(gpu.device.get_internal_counters().hal.textures.read(), base_textures + 1);

    // Periodic active soft trim (trim_unused) keeps the retained damage texture warm.
    {
        let core = rt.core_mut();
        renderer.trim_unused(&mut core.text.atlas.resident_caches, &core.images);
    }
    assert!(renderer.has_retained_damage(), "trim_unused keeps retained damage texture");

    // Visible idle rest (`give_back(false)`) and out-of-sight rest (`give_back(true)`) both drop
    // the retained damage texture across all platforms; wake cleanly re-primes in two frames.
    for all in [false, true] {
        { let core = rt.core_mut(); renderer.give_back(all, &mut core.text.atlas.resident_caches, &core.images); }
        gpu.queue.submit(std::iter::empty());
        gpu.device.poll(rune_gpu::PollType::wait_indefinitely()).expect("rest retire poll");
        assert!(!renderer.has_retained_damage(), "give_back({all}) drops retained damage texture");
        #[cfg(feature = "test-gpu-counters")]
        assert_eq!(gpu.device.get_internal_counters().hal.textures.read(), base_textures, "give_back({all}) frees HAL texture");
        let (after_prime, d_prime) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true);
        assert_eq!((d_prime, after_prime == before_hide, renderer.has_retained_damage()), (Ok(KeptDraw::Whole), true, false));
        let (after_wake, d_wake) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true);
        assert_eq!((d_wake, after_wake == before_hide, renderer.has_retained_damage()), (Ok(KeptDraw::Whole), true, true));
    }

    rt.update(|p, tx| {
        *p = 1;
        tx.instant();
    });
    rt.frame(0.0);
    let (partial_after_wake, d4) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(&[[10, 10, 52, 36]]), true);
    assert_eq!(d4, Ok(KeptDraw::Partial), "partial redraw resumes cleanly after wake catch-up");

    let mut fresh_rt = Runtime::new(1u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    fresh_rt.frame(0.0);
    let mut fresh_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (fresh, _) = render_target_with_usage(&gpu, &mut fresh_renderer, &mut fresh_rt, size, OFFSCREEN_FORMAT, None, true);
    assert_eq!(partial_after_wake, fresh, "partial redraw after wake matches fresh render");
}

/// A frame that panicked while it held the damage state poisons its lock; the frames after it still
/// arm, redraw the kept frame and report how, as a fresh renderer's do.
#[test]
fn a_poisoned_damage_lock_still_arms_draws_and_reports() {
    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full().h_full().fill(Color { r: 0.12, g: 0.12, b: 0.14, a: 1.0 })
            .child(el().absolute(12.0, 12.0).size(48.0, 32.0).fill(Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 }))
    }
    let size = (120u32, 64u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let poisoned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _held = renderer.damage.lock();
        panic!("a frame panicked holding the damage state");
    }));
    assert!(poisoned.is_err() && renderer.damage.is_poisoned());
    assert!(!renderer.armed(), "nothing is armed");
    assert!(!renderer.damage.is_poisoned(), "and the lock is whole again");
    assert_eq!(renderer.damage_drawn(), Err("not armed"));
    let rects: &[[u32; 4]] = &[[10, 10, 52, 36]];
    for _ in 0..2 { assert_eq!(render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(rects), true).1, Ok(KeptDraw::Whole)); }
    let (partial, second) = render_target_with_usage(&gpu, &mut renderer, &mut rt, size, OFFSCREEN_FORMAT, Some(rects), true);
    assert_eq!(second, Ok(KeptDraw::Partial));
    assert!(renderer.has_retained_damage());
    let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let (whole, _) = render_target_with_usage(&gpu, &mut fresh, &mut rt, size, OFFSCREEN_FORMAT, None, true);
    assert_eq!(partial, whole, "the partial redraw matches a fresh whole frame");
}

/// Loop-only frames (`Runtime::loop_step` + `Damage::can_patch_loop` + `Renderer::arm_loop`)
/// update only the loop rect in the retained texture and copy or blit the full kept image into
/// fresh swapchain drawables without leaving stale pixels, on both `COPY_DST` and blit-fallback
/// surfaces, and fall back to full damage after a swapchain reset.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_loop_partial_redraw_presents_full_drawable_across_copy_and_blit_paths() {
    use crate::window::damage::{Damage, GlyphAtlas, Plan};
    use crate::Cycle;

    let Some(gpu) = Gpu::test_headless() else { return };
    const STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 })
            .child(
                el().absolute(10.0, 10.0)
                    .size(40.0, 20.0)
                    .fill(Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 }),
            )
            .child(
                el().key("spin")
                    .absolute(70.0, 14.0)
                    .size(20.0, 20.0)
                    .fill(Color { r: 0.95, g: 0.85, b: 0.2, a: 1.0 })
                    .a11y_hidden()
                    .cycle(Cycle { period: 1.0, phase: 0.0, stops: STOPS, still: 0.5, fps: Cycle::DISPLAY_RATE }),
            )
    }

    let size = (128u32, 64u32);
    for copy_dst in [true, false] {
        let start = crate::time::now();
        let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.wall_start = Some(start);
        rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut damage = Damage::default();
        let swap = 1u64;

        let draw_once = |renderer: &mut Renderer, damage: &mut Damage, rt: &mut Runtime<u8>, looped: Option<&Vec<u32>>, swap: u64| -> (Vec<u8>, Drawn, bool) {
            let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | if copy_dst { rune_gpu::TextureUsages::COPY_DST } else { rune_gpu::TextureUsages::empty() };
            // Fresh texture each frame models an uninitialized swapchain backbuffer (Metal/Vulkan).
            let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("arm-loop-drawable"),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let tex_view = texture.create_view(&Default::default());
            let readback = rune_staging::Readback::new(&gpu.device, "arm-loop-readback", size.0, size.1, 4);
            let clear = rt.clear_color();
            renderer.set_fade_stops(rt.fade_stops());
            renderer.next_instances(rt.core().paint_count(), looped.cloned(), &rt.instances);
            let atlas = GlyphAtlas::of(&rt.text.atlas);
            let mut used_arm_loop = false;
            if let Some(p) = looped
                && damage.can_patch_loop(renderer.last_instances(), &rt.instances, p, size, clear, swap, atlas, rt.fade_stops()).is_ok()
                && renderer.arm_loop(&gpu.device, &gpu.queue, rt.core().paint_count(), &rt.instances, p, clear, size, OFFSCREEN_FORMAT, copy_dst).is_ok()
            {
                used_arm_loop = true;
            } else if let Plan::Part { draw, .. } = damage.plan(renderer.last_instances(), &rt.instances, size, clear, swap, atlas, rt.fade_stops(), true) {
                renderer.arm_damage(&gpu.device, &gpu.queue, &draw, clear, size, OFFSCREEN_FORMAT, copy_dst);
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            if !(renderer.armed() && renderer.draw_armed(&mut encoder, &tex_view)) {
                renderer.draw_timed(&mut encoder, &tex_view, clear, None);
            }
            let drawn = renderer.damage_drawn();
            readback.copy_from(&mut encoder, &texture);
            renderer.submit(&gpu.queue, encoder);
            (readback.read(&gpu.device), drawn, used_arm_loop)
        };

        // Frame 1: ordinary frame seeds held_instances and Damage::last.
        let (_, d1, used1) = draw_once(&mut renderer, &mut damage, &mut rt, None, swap);
        assert!(!used1);
        assert!(d1.is_err(), "first ordinary frame draws whole");

        // Frames 2..3: first loop-only step primes direct, second allocates & catches up retained (KeptDraw::Whole).
        for ms in [125, 250] {
            rt.wall_start = Some(start - std::time::Duration::from_millis(ms));
            let p = rt.core_mut().loop_step(1.0 / 60.0).expect("loop_step");
            let (_, d, used) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p), swap);
            assert!(used && d == Ok(KeptDraw::Whole), "ms={ms} (copy_dst={copy_dst})");
        }

        // Frame 3: steady loop-only step draws only the spinner rect into kept and copies/blits
        // the full image into a fresh drawable (KeptDraw::Partial).
        rt.wall_start = Some(start - std::time::Duration::from_millis(500));
        let p3 = rt.core_mut().loop_step(1.0 / 60.0).expect("frame 3 loop_step");
        let (px3, d3, used3) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p3), swap);
        assert!(used3, "frame 3 uses arm_loop (copy_dst={copy_dst})");
        assert_eq!(d3, Ok(KeptDraw::Partial), "steady loop frame takes KeptDraw::Partial");

        // Pixel-for-pixel match against a fresh whole render of the exact same instances.
        let mut fresh = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let (whole3, _) = render_target_with_usage(&gpu, &mut fresh, &mut rt, size, OFFSCREEN_FORMAT, None, copy_dst);
        assert_eq!(px3, whole3, "arm_loop partial frame must match fresh whole frame (copy_dst={copy_dst})");

        // New swapchain generation forces can_patch_loop to decline and fall back to whole draw.
        damage.reset();
        rt.wall_start = Some(start - std::time::Duration::from_millis(750));
        let p4 = rt.core_mut().loop_step(1.0 / 60.0).expect("frame 4 loop_step");
        let (px4, d4, used4) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p4), swap + 1);
        assert!(!used4, "new swapchain must decline arm_loop");
        assert!(d4.is_err(), "new swapchain falls back to whole draw");
        let mut fresh4 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let (whole4, _) = render_target_with_usage(&gpu, &mut fresh4, &mut rt, size, OFFSCREEN_FORMAT, None, copy_dst);
        assert_eq!(px4, whole4, "fallback whole frame after swapchain reset must match fresh render");
    }
}

#[test]
fn arm_cycle_shares_arc_runs_and_clear_retained_resets_state() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let insts = [
        Instance {
            rect: [4.0, 4.0, 16.0, 16.0],
            radii: [0.0; 4],
            fill: [1.0, 0.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        },
        Instance {
            rect: [40.0, 20.0, 12.0, 12.0],
            radii: [0.0; 4],
            fill: [0.0, 1.0, 0.0, 1.0],
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        },
    ];
    let clear = [0.1, 0.1, 0.1, 1.0];
    let size = (80, 48);
    renderer.arm_cycle(&gpu.device, &gpu.queue, 7, &insts, &[0], clear, size, OFFSCREEN_FORMAT, false).expect("first arm_cycle");
    let first_runs = lock(&renderer.damage).runs.clone().expect("runs populated");
    assert!(lock(&renderer.damage).blit.is_none(), "first priming arm_cycle defers blit pipeline");
    lock(&renderer.damage).retained.step(RetainedEvent::FinishDraw { partial: false });

    renderer.arm_cycle(&gpu.device, &gpu.queue, 7, &insts, &[0], clear, size, OFFSCREEN_FORMAT, false).expect("cached arm_cycle");
    let second_runs = lock(&renderer.damage).runs.clone().expect("runs populated on cache hit");
    assert!(lock(&renderer.damage).blit.is_some(), "second consecutive arm_cycle prepares blit pipeline");
    assert!(std::sync::Arc::ptr_eq(&first_runs, &second_runs), "cached arm_cycle shares Arc<Vec<Vec<Range<u32>>>> without deep cloning");

    #[cfg(not(target_arch = "wasm32"))]
    {
        renderer.release_damage_retained();
        let d = lock(&renderer.damage);
        assert!(matches!(d.retained, RetainedState::Cold) && d.armed.is_empty() && d.runs.is_none() && d.drawn.is_none());
        assert!(d.blit.is_some(), "release_damage_retained preserves blit pipeline");
    }

    renderer.arm_cycle(&gpu.device, &gpu.queue, 8, &insts, &[1], clear, size, OFFSCREEN_FORMAT, false).expect("new paint arm_cycle");
    let third_runs = lock(&renderer.damage).runs.clone().expect("runs populated on new paint");
    assert!(!std::sync::Arc::ptr_eq(&first_runs, &third_runs), "new paint key computes fresh Cull");

    renderer.invalidate_damage();
    let d = lock(&renderer.damage);
    assert!(matches!(d.retained, RetainedState::Cold) && d.blit.is_none() && d.armed.is_empty() && d.runs.is_none() && d.drawn.is_none());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn changed_group_partial_redraw_updates_shadow_overflowing_child_nested_and_lifecycle() {
    use crate::window::damage::{Damage, GlyphAtlas, Plan};

    let Some(gpu) = Gpu::test_headless() else { return };
    #[derive(Clone, Copy)]
    struct Case {
        label: &'static str,
        opacity: f32,
        overflow_child: bool,
        nested_opacity: Option<f32>,
    }
    const CASES: &[Case] = &[
        Case { label: "initial", opacity: 0.5, overflow_child: false, nested_opacity: None },
        Case { label: "opacity 0.5 -> 0.6 with shadow", opacity: 0.6, overflow_child: false, nested_opacity: None },
        Case { label: "group disappears (0.6 -> 1.0)", opacity: 1.0, overflow_child: false, nested_opacity: None },
        Case { label: "group appears (1.0 -> 0.5)", opacity: 0.5, overflow_child: false, nested_opacity: None },
        Case { label: "add overflowing child", opacity: 0.5, overflow_child: true, nested_opacity: None },
        Case { label: "opacity 0.5 -> 0.6 with overflowing child", opacity: 0.6, overflow_child: true, nested_opacity: None },
        Case { label: "add nested opacity group", opacity: 0.6, overflow_child: true, nested_opacity: Some(0.5) },
        Case { label: "outer opacity 0.6 -> 0.4 over nested group", opacity: 0.4, overflow_child: true, nested_opacity: Some(0.5) },
        Case { label: "nested opacity 0.5 -> 0.8 inside unchanged outer", opacity: 0.4, overflow_child: true, nested_opacity: Some(0.8) },
        Case { label: "outer group disappears over nested group", opacity: 1.0, overflow_child: true, nested_opacity: Some(0.8) },
    ];
    fn view(idx: &u8, _: &mut Cx<u8>) -> El {
        let s = CASES[*idx as usize];
        let grey = |v: f32| Color { r: v, g: v, b: v, a: 1.0 };
        let mut inner = el()
            .size(80.0, 30.0)
            .radius(8.0)
            .fill(grey(0.9))
            .shadow(0.0, 24.0, Color { r: 0.0, g: 0.0, b: 0.0, a: 0.8 })
            .opacity(s.opacity)
            .child(el().size(20.0, 20.0).fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }))
            .child(el().size(20.0, 20.0).fill(Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }));
        if s.overflow_child {
            inner = inner.child(
                el().absolute(110.0, 10.0)
                    .size(24.0, 24.0)
                    .fill(Color { r: 0.0, g: 0.85, b: 0.25, a: 1.0 }),
            );
        }
        if let Some(nested) = s.nested_opacity {
            inner = inner.child(
                el().absolute(95.0, 45.0)
                    .size(28.0, 20.0)
                    .fill(Color { r: 0.95, g: 0.6, b: 0.1, a: 1.0 })
                    .shadow(0.0, 10.0, Color { r: 0.1, g: 0.0, b: 0.2, a: 0.7 })
                    .opacity(nested)
                    .child(el().size(10.0, 10.0).fill(Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 }))
                    .child(el().size(10.0, 10.0).fill(Color { r: 0.0, g: 1.0, b: 1.0, a: 1.0 })),
            );
        }
        el().w_full().h_full().fill(grey(0.5)).padding(40.0).child(inner)
    }

    let size = (240u32, 160u32);
    let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut damage = Damage::default();
    let mut draw_step = |rt: &mut Runtime<u8>| {
        rt.frame(0.0);
        let plan = damage.plan(renderer.last_instances(), &rt.instances, size, rt.clear_color(), 1, GlyphAtlas::of(&rt.text.atlas), rt.fade_stops(), true);
        let rects = match &plan {
            Plan::Part { draw, .. } => Some(&draw[..]),
            Plan::All(_) => None,
            #[cfg(not(target_arch = "wasm32"))]
            Plan::ScrollBlit { .. } => None,
        };
        render_target_with_usage(&gpu, &mut renderer, rt, size, OFFSCREEN_FORMAT, rects, true)
    };

    assert!(draw_step(&mut rt).1.is_err(), "first frame draws whole");
    for _ in 0..2 { assert_eq!(draw_step(&mut rt).1, Ok(KeptDraw::Whole), "prime & catch up"); }

    for next in 1..CASES.len() as u8 {
        let label = CASES[next as usize].label;
        rt.update(|s, tx| {
            *s = next;
            tx.instant();
        });
        let (kept, drawn) = draw_step(&mut rt);
        assert_eq!(drawn, Ok(KeptDraw::Partial), "{label}: expected partial redraw");

        let mut fresh = Runtime::new(next, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        fresh.frame(0.0);
        let (whole, _) = render_target_with_usage(
            &gpu,
            &mut Renderer::new(&gpu.device, OFFSCREEN_FORMAT),
            &mut fresh,
            size,
            OFFSCREEN_FORMAT,
            None,
            true,
        );
        let stale = kept.as_chunks::<4>().0.iter().zip(whole.as_chunks::<4>().0).filter(|(a, b)| a != b).count();
        assert_eq!(stale, 0, "{label}: partial redraw left {stale} stale pixels");
    }
}

/// Transparent overlay loop-only frames (`clear == [0.0; 4]`) with a `LoopSpec::rotation` icon
/// clear only the icon's rect with the non-blending transparent clear pipeline and redraw the new
/// angle with zero ghosting of prior rotation angles, across both `COPY_DST` and blit-fallback
/// swapchain paths.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn arm_loop_transparent_overlay_rotating_icon_matches_fresh_across_copy_and_blit_paths() {
    use crate::window::damage::{Damage, GlyphAtlas};
    use crate::LoopSpec;

    const SPINNER_ICON: crate::Icon = crate::Icon {
        name: "overlay-spinner",
        view: 16.0,
        body: r#"<path d="M8 2 A6 6 0 1 1 2 8" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round"/>"#,
    };

    let Some(gpu) = Gpu::test_headless() else { return };
    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().absolute(8.0, 8.0)
                    .size(44.0, 44.0)
                    .radius(10.0)
                    .fill(Color { r: 0.12, g: 0.16, b: 0.22, a: 0.85 }),
            )
            .child(
                crate::icon(&SPINNER_ICON, 24.0)
                    .key("spin")
                    .absolute(72.0, 16.0)
                    .color(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
    }

    let size = (128u32, 64u32);
    for copy_dst in [true, false] {
        let start = crate::time::now();
        let mut rt = Runtime::new(0u8, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
        rt.core_mut().transparent = true;
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(start);
        assert!(rt.frame(0.0), "rotating icon animates");
        assert_eq!(rt.clear_color(), [0.0; 4]);

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let mut damage = Damage::default();
        let swap = 1u64;

        let draw_once = |renderer: &mut Renderer, damage: &mut Damage, rt: &mut Runtime<u8>, looped: Option<&Vec<u32>>, swap: u64| -> (Vec<u8>, Drawn, bool) {
            let usage = rune_gpu::TextureUsages::RENDER_ATTACHMENT
                | rune_gpu::TextureUsages::COPY_SRC
                | if copy_dst { rune_gpu::TextureUsages::COPY_DST } else { rune_gpu::TextureUsages::empty() };
            let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
                label: Some("overlay-arm-loop-drawable"),
                size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: rune_gpu::TextureDimension::D2,
                format: OFFSCREEN_FORMAT,
                usage,
                view_formats: &[],
            });
            let tex_view = texture.create_view(&Default::default());
            let readback = rune_staging::Readback::new(&gpu.device, "overlay-arm-loop-readback", size.0, size.1, 4);
            let clear = [0.0; 4];
            renderer.set_fade_stops(rt.fade_stops());
            renderer.next_instances(rt.core().paint_count(), looped.cloned(), &rt.instances);
            let atlas = GlyphAtlas::of(&rt.text.atlas);
            let mut used_arm_loop = false;
            if let Some(p) = looped
                && damage.can_patch_loop(renderer.last_instances(), &rt.instances, p, size, clear, swap, atlas, rt.fade_stops()).is_ok()
                && renderer.arm_loop(&gpu.device, &gpu.queue, rt.core().paint_count(), &rt.instances, p, clear, size, OFFSCREEN_FORMAT, copy_dst).is_ok()
            {
                used_arm_loop = true;
            } else {
                let _ = damage.plan(renderer.last_instances(), &rt.instances, size, clear, swap, atlas, rt.fade_stops(), true);
            }
            renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            renderer.draw(&mut encoder, &tex_view, clear);
            let drawn = renderer.damage_drawn();
            readback.copy_from(&mut encoder, &texture);
            renderer.submit(&gpu.queue, encoder);
            (readback.read(&gpu.device), drawn, used_arm_loop)
        };

        // Frame 1: ordinary frame seeds held_instances and Damage baseline with clear == [0; 4].
        let (_, d1, used1) = draw_once(&mut renderer, &mut damage, &mut rt, None, swap);
        assert!(!used1);
        assert!(d1.is_err(), "first ordinary overlay frame draws whole");

        // Frames 2..3: first loop step primes direct, second catches up the retained transparent texture whole.
        let p2a = rt.core_mut().loop_step(0.05).expect("prime loop_step");
        let (_, d2a, u2a) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p2a), swap);
        assert!(u2a && d2a == Ok(KeptDraw::Whole));
        let p2 = rt.core_mut().loop_step(0.15).expect("frame 2 loop_step");
        let (px2, d2, used2) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p2), swap);
        assert!(used2 && d2 == Ok(KeptDraw::Whole), "frame 2 (copy_dst={copy_dst})");

        // Frame 3 & 4: steady loop-only steps rotate further; non-blending transparent clear must
        // erase the previous angle's pixels inside the icon rect with zero ghosting.
        let p3 = rt.core_mut().loop_step(0.15).expect("frame 3 loop_step");
        let (px3, d3, used3) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p3), swap);
        assert!(used3, "frame 3 uses arm_loop (copy_dst={copy_dst})");
        assert_eq!(d3, Ok(KeptDraw::Partial), "steady transparent overlay loop frame takes KeptDraw::Partial");
        assert_ne!(px3, px2, "rotating icon pixels must advance between frames");

        let mut fresh3 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        rt.text.atlas.resend_rows();
        let (whole3, _) = render_target_with_usage(&gpu, &mut fresh3, &mut rt, size, OFFSCREEN_FORMAT, None, copy_dst);
        assert_eq!(px3, whole3, "transparent overlay arm_loop partial frame must match fresh whole render byte-for-byte (copy_dst={copy_dst})");

        // New swapchain generation forces fallback to whole draw.
        damage.reset();
        let p4 = rt.core_mut().loop_step(0.15).expect("frame 4 loop_step");
        let (px4, d4, used4) = draw_once(&mut renderer, &mut damage, &mut rt, Some(&p4), swap + 1);
        assert!(!used4, "new swapchain must decline arm_loop");
        assert!(d4.is_err(), "new swapchain falls back to whole draw");
        let mut fresh4 = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        rt.text.atlas.resend_rows();
        let (whole4, _) = render_target_with_usage(&gpu, &mut fresh4, &mut rt, size, OFFSCREEN_FORMAT, None, copy_dst);
        assert_eq!(px4, whole4, "transparent overlay whole fallback after swapchain reset matches fresh render");
    }
}

#[test]
fn arm_damage_culled_culls_unrelated_instances_layers_and_populates_pending_caches() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let size = (260u32, 80u32);
    #[derive(Clone, Copy)]
    struct State { right_lit: bool, cache_ver: u8 }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el().w_full().h_full().fill(Color::TRANSPARENT);
        // >16 unrelated instances + isolated layers on the left so `cull_runs` skips them when
        // only the far-right swatch changes.
        for i in 0..20 {
            root = root.child(
                el().absolute(4.0 + (i % 5) as f32 * 8.0, 4.0 + (i / 5) as f32 * 8.0)
                    .size(6.0, 6.0)
                    .fill(Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 }),
            );
        }
        let cached_color = if s.cache_ver == 0 {
            Color { r: 0.3, g: 0.8, b: 0.3, a: 1.0 }
        } else {
            Color { r: 0.8, g: 0.3, b: 0.8, a: 1.0 }
        };
        root = root
            .child(
                el().absolute(4.0, 44.0)
                    .size(40.0, 24.0)
                    .opacity(0.5)
                    .child(el().size(40.0, 24.0).fill(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 })),
            )
            .child(
                el().key("cached-left")
                    .cache()
                    .absolute(50.0, 44.0)
                    .size(32.0, 24.0)
                    .child(el().size(32.0, 24.0).fill(cached_color)),
            )
            .child(
                el().absolute(210.0, 16.0)
                    .size(24.0, 24.0)
                    .fill(if s.right_lit { Color::WHITE } else { Color { r: 0.2, g: 0.2, b: 0.2, a: 1.0 } }),
            );
        root
    }

    let mut rt = Runtime::new(State { right_lit: false, cache_ver: 0 }, view, (size.0 as f32, size.1 as f32), Env::new(true, 1.0));
    rt.core_mut().transparent = true;
    rt.frame(0.0);
    assert_eq!(rt.clear_color(), [0.0; 4]);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("culled-damage-target"),
        size: rune_gpu::Extent3d { width: size.0, height: size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let tex_view = texture.create_view(&Default::default());
    let right_rect = [[206, 12, 32, 32]];
    let left_rect = [[2, 40, 46, 30]];

    // Frames 1..2: prime direct then catch up the retained transparent texture whole and populate cache.
    for _ in 0..2 {
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
        renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &[[0, 0, size.0, size.1]], [0.0; 4], size, OFFSCREEN_FORMAT, true);
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut enc, &tex_view, [0.0; 4]);
        assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Whole));
        renderer.submit(&gpu.queue, enc);
    }
    assert!(!renderer.layers_fx().has_pending_cache_renders(), "whole catch-up populates cache renders");

    // Frame 2: only right_rect changes; left instances and layers are culled out.
    rt.update(|s, tx| { s.right_lit = true; tx.instant(); });
    rt.frame(0.0);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    assert!(!renderer.layers_fx().has_pending_cache_renders(), "cached layer is a hit on frame 2");
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &right_rect, [0.0; 4], size, OFFSCREEN_FORMAT, true);
    {
        let d = renderer.lock_damage();
        let runs = d.runs.as_ref().expect("arm_damage_culled populates runs");
        let drawn_instances: usize = runs[0].iter().map(|r| (r.end - r.start) as usize).sum();
        assert!(drawn_instances < rt.instances.len(), "culled runs ({drawn_instances}) must skip unrelated left instances ({})", rt.instances.len());
        assert!(!d.layers_reached, "disjoint left layers must not be marked reached");
    }
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &tex_view, [0.0; 4]);
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
    renderer.submit(&gpu.queue, enc);

    // Frame 3: left cached layer changes key (pending cache render) while only right_rect is armed;
    // draw_armed must still run encode_layers_timed so the cache texture is populated before frame 4.
    rt.update(|s, tx| { s.cache_ver = 1; s.right_lit = false; tx.instant(); });
    rt.frame(0.0);
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.text.atlas, &rt.instances, size);
    assert!(renderer.layers_fx().has_pending_cache_renders(), "new cache key must mark pending cache render");
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &right_rect, [0.0; 4], size, OFFSCREEN_FORMAT, true);
    assert!(!renderer.lock_damage().layers_reached);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &tex_view, [0.0; 4]);
    assert_eq!(renderer.damage_drawn(), Ok(KeptDraw::Partial));
    assert!(!renderer.layers_fx().has_pending_cache_renders(), "draw_armed must encode pending cache renders even when layers_reached is false");
    renderer.submit(&gpu.queue, enc);

    // arm_damage_culled reaching a layer sets layers_reached, and plain arm_damage resets it.
    renderer.arm_damage_culled(&gpu.device, &gpu.queue, &rt.instances, &left_rect, [0.0; 4], size, OFFSCREEN_FORMAT, true);
    assert!(renderer.lock_damage().layers_reached);
    renderer.arm_damage(&gpu.device, &gpu.queue, &right_rect, [0.0; 4], size, OFFSCREEN_FORMAT, true);
    assert!(!renderer.lock_damage().layers_reached, "arm_damage must reset layers_reached");
    assert_eq!(renderer.damage_drawn(), Err("drawn by the compositor"));
}
