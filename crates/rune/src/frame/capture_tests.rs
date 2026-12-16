use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use super::*;
use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{Cx, El, Env, Runtime, el, row};

#[test]
fn frame_pixels_to_png_roundtrips_and_rejects_invalid_buffers() {
    let rgba: Vec<u8> = vec![
        255, 0, 0, 255,   0, 255, 0, 255,   0, 0, 255, 255,
        255, 255, 0, 128, 0, 255, 255, 64,  10, 20, 30, 0,
    ];
    let px = FramePixels { width: 3, height: 2, scale: 2.0, rgba: rgba.clone().into() };
    let png_bytes = px.to_png().expect("valid 3x2 FramePixels encodes to PNG");
    assert_eq!(&png_bytes[..8], b"\x89PNG\r\n\x1a\n");

    let decoder = png::Decoder::new(std::io::Cursor::new(&png_bytes));
    let mut reader = decoder.read_info().expect("decode PNG header");
    let mut out = vec![0u8; reader.output_buffer_size().expect("PNG buffer size")];
    let info = reader.next_frame(&mut out).expect("decode PNG frame");
    assert_eq!((info.width, info.height), (3, 2));
    assert_eq!(&out[..info.buffer_size()], rgba.as_slice());

    let empty = FramePixels { width: 0, height: 2, scale: 1.0, rgba: Arc::from([]) };
    assert!(empty.to_png().is_none());
    let short = FramePixels { width: 2, height: 2, scale: 1.0, rgba: Arc::from([0u8; 8]) };
    assert!(short.to_png().is_none());
}

#[test]
fn crop_rect_rounds_out_clamps_and_rejects_empty_or_non_finite() {
    assert_eq!(crop_rect(None, 2.0, (160, 80)), Ok([0, 0, 160, 80]));
    assert_eq!(crop_rect(None, 1.0, (0, 80)), Err(CaptureError::EmptyRect));

    // Fractional point coordinates round outward (floor start, ceil end) in device pixels.
    assert_eq!(crop_rect(Some([1.2, 2.4, 3.1, 4.2]), 2.0, (100, 100)), Ok([2, 4, 7, 10]));
    // Clamps to frame edges.
    assert_eq!(crop_rect(Some([-10.0, 5.0, 20.0, 200.0]), 2.0, (30, 40)), Ok([0, 10, 20, 30]));
    // Completely outside or non-positive or non-finite -> EmptyRect.
    assert_eq!(crop_rect(Some([50.0, 0.0, 10.0, 10.0]), 2.0, (80, 80)), Err(CaptureError::EmptyRect));
    assert_eq!(crop_rect(Some([0.0, 0.0, 0.0, 10.0]), 1.0, (80, 80)), Err(CaptureError::EmptyRect));
    assert_eq!(crop_rect(Some([0.0, 0.0, -5.0, 10.0]), 1.0, (80, 80)), Err(CaptureError::EmptyRect));
    assert_eq!(crop_rect(Some([f32::NAN, 0.0, 10.0, 10.0]), 1.0, (80, 80)), Err(CaptureError::EmptyRect));
    assert_eq!(crop_rect(Some([0.0, 0.0, f32::INFINITY, 10.0]), 1.0, (80, 80)), Err(CaptureError::EmptyRect));
    assert_eq!(crop_rect(Some([0.0, 0.0, 10.0, 10.0]), 0.0, (80, 80)), Err(CaptureError::EmptyRect));
}

#[test]
fn decode_region_handles_all_supported_formats_and_row_padding() {
    // Bgra8Unorm with 16-byte row stride (2 pixels = 8 bytes + 8 bytes padding) and 2 rows.
    // Row 0: [opaque red in BGRA], [50% alpha straight green=(0,200,0) -> premul=(0,100,0) in BGRA]
    // Row 1: [transparent non-zero RGB -> must zero RGB], [opaque blue in BGRA]
    let mut bgra = vec![0u8; 32];
    bgra[0..4].copy_from_slice(&[0, 0, 255, 255]);
    bgra[4..8].copy_from_slice(&[0, 100, 0, 128]);
    bgra[16..20].copy_from_slice(&[99, 88, 77, 0]);
    bgra[20..24].copy_from_slice(&[255, 0, 0, 255]);

    let decoded = decode_region_to_straight_rgba(&bgra, 16, [0, 0, 2, 2], rune_gpu::TextureFormat::Bgra8Unorm).unwrap();
    assert_eq!(&decoded[0..4], &[255, 0, 0, 255]);
    assert_eq!(decoded[4], 0);
    assert!((decoded[5] as i32 - 199).abs() <= 1, "unpremultiplied green {}", decoded[5]);
    assert_eq!(decoded[7], 128);
    assert_eq!(&decoded[8..12], &[0, 0, 0, 0]);
    assert_eq!(&decoded[12..16], &[0, 0, 255, 255]);

    // Sub-region crop [1, 1, 1, 1] -> opaque blue.
    let sub = decode_region_to_straight_rgba(&bgra, 16, [1, 1, 1, 1], rune_gpu::TextureFormat::Bgra8Unorm).unwrap();
    assert_eq!(sub, vec![0, 0, 255, 255]);

    // Bgra8UnormSrgb unpremultiplies in linear light: linear 0.5 * alpha 0.5 = 0.25 -> srgb_encode(0.25) ~= 0.537 (137).
    let premul_srgb = (crate::color::srgb_encode(0.25) * 255.0).round() as u8;
    let srgb_bgra = [0u8, 0, premul_srgb, 128];
    let srgb_out = decode_region_to_straight_rgba(&srgb_bgra, 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Bgra8UnormSrgb).unwrap();
    let expected_straight = (crate::color::srgb_encode(0.5) * 255.0).round() as u8;
    assert!((srgb_out[0] as i32 - expected_straight as i32).abs() <= 2, "got {} expected ~{}", srgb_out[0], expected_straight);
    assert_eq!(srgb_out[3], 128);

    // Rgba16Float: linear premultiplied (0.5, 0.0, 0.25, 0.5) -> straight linear (1.0, 0.0, 0.5, 0.5).
    let mut f16_bytes = Vec::new();
    for v in [0.5_f32, 0.0, 0.25, 0.5] {
        f16_bytes.extend_from_slice(&rune_paint::f32_to_f16_bits(v).to_le_bytes());
    }
    let f16_out = decode_region_to_straight_rgba(&f16_bytes, 8, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(f16_out[0], 255);
    assert_eq!(f16_out[1], 0);
    assert!((f16_out[2] as i32 - expected_straight as i32).abs() <= 2);
    assert_eq!(f16_out[3], 128);

    // Rgb10a2Unorm: r=1023, g=0, b=512, a=3.
    let packed = 1023u32 | (512u32 << 20) | (3u32 << 30);
    let r10_out = decode_region_to_straight_rgba(&packed.to_le_bytes(), 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgb10a2Unorm).unwrap();
    assert_eq!(r10_out[0], 255);
    assert_eq!(r10_out[1], 0);
    assert!((r10_out[2] as i32 - 128).abs() <= 1);
    assert_eq!(r10_out[3], 255);

    // Unsupported format returns UnsupportedFormat.
    assert_eq!(
        decode_region_to_straight_rgba(&[0; 16], 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Depth24Plus),
        Err(CaptureError::UnsupportedFormat)
    );
}

#[derive(Default)]
struct CaptureTestState {
    show_overlay: bool,
    results: Vec<(usize, Result<FramePixels, CaptureError>)>,
}

fn capture_test_view(s: &CaptureTestState, _: &mut Cx<CaptureTestState>) -> El {
    let mut root = row()
        .w_full()
        .h_full()
        .child(el().w(40.0).h(40.0).fill(crate::color::hex("#ff0000").unwrap()))
        .child(el().w(40.0).h(40.0).fill(crate::color::hex("#0000ff").unwrap()));
    if s.show_overlay {
        root = root.child(
            el().absolute(0.0, 0.0)
                .w(80.0)
                .h(40.0)
                .fill(crate::color::hex("#00ff00").unwrap()),
        );
    }
    root
}

fn paint_cpu_and_capture<S: 'static>(rt: &mut Runtime<S>, painter: &mut CpuPainter, buf: &mut [u8], size: (u32, u32)) {
    let core = rt.core_mut();
    painter.fill_masks(&mut core.text.atlas);
    let scene = Scene::new(&core.instances, &core.text.atlas, &core.images, size, core.clear_color())
        .srgb_blend(core.srgb_blend());
    let stride = size.0 as usize * 4;
    painter.paint(&scene, &mut Target::with_stride(buf, size.0, size.1, stride)).expect("CPU paint succeeds");
    let captures = core.take_frame_captures();
    let scale = core.env.scale;
    capture_cpu_buffer(buf, size, stride, scale, captures, &mut |id, res| core.answer_frame_capture(id, res));
}

#[test]
fn runtime_cpu_capture_hides_overlay_in_same_tx_crops_and_handles_multiple_requests() {
    let scale = 2.0_f32;
    let mut rt = Runtime::new(
        CaptureTestState { show_overlay: true, results: Vec::new() },
        capture_test_view,
        (80.0, 40.0),
        Env::new(true, scale),
    );
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 160 * 80 * 4];
    rt.frame(0.0);

    // Record a Presented snapshot of the resting frame before requesting capture.
    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: 160,
        height: 80,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    crate::window::Presented::record(&mut presented, &rt, &cfg, false);
    assert!(presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));

    // In one transaction: hide the green overlay, queue full capture, sub-rect capture, and an out-of-bounds rect.
    // Also chain a 4th capture from inside the 1st callback.
    rt.update(|s, tx| {
        tx.instant();
        s.show_overlay = false;
        tx.capture_frame(|s: &mut CaptureTestState, res, tx| {
            s.results.push((1, res));
            tx.capture_frame_rect([0.0, 0.0, 10.0, 10.0], |s: &mut CaptureTestState, res, _| {
                s.results.push((4, res));
            });
        });
        tx.capture_frame_rect([40.0, 0.0, 40.0, 40.0], |s: &mut CaptureTestState, res, _| {
            s.results.push((2, res));
        });
        tx.capture_frame_rect([500.0, 0.0, 10.0, 10.0], |s: &mut CaptureTestState, res, _| {
            s.results.push((3, res));
        });
    });

    assert!(rt.core().has_pending_frame_captures());
    assert!(!presented.as_ref().unwrap().unchanged(&rt, &cfg, false, None));
    assert!(!crate::window::Presented::settle_core(&mut presented, rt.core(), &cfg, false, None, true, false));

    // Frame 1 renders with show_overlay == false and answers captures 1, 2, 3.
    rt.frame(1.0 / 60.0);
    paint_cpu_and_capture(&mut rt, &mut painter, &mut buf, (160, 80));
    assert!(!rt.core().has_pending_frame_captures());
    assert!(rt.state.results.is_empty(), "callbacks deliver on the next frame, not during render");

    // Frame 2 drains callbacks 1, 2, 3 (which queues chained capture 4) and renders for capture 4.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.results.len(), 3);
    assert_eq!(rt.state.results[0].0, 1);
    assert_eq!(rt.state.results[1].0, 2);
    assert_eq!(rt.state.results[2].0, 3);

    // Check full frame capture (#1): 160x80 @ 2x, left is red (overlay was hidden!), right is blue.
    let full = rt.state.results[0].1.as_ref().expect("full capture succeeded");
    assert_eq!((full.width, full.height, full.scale), (160, 80, 2.0));
    assert_eq!(full.rgba.len(), 160 * 80 * 4);
    let left_px = &full.rgba[(40 * 160 + 20) * 4..(40 * 160 + 20) * 4 + 4];
    let right_px = &full.rgba[(40 * 160 + 120) * 4..(40 * 160 + 120) * 4 + 4];
    assert_eq!(left_px, &[255, 0, 0, 255], "left half must be red without hidden green overlay");
    assert_eq!(right_px, &[0, 0, 255, 255], "right half must be blue");
    assert!(full.to_png().is_some());

    // Check sub-rect capture (#2): right half [40, 0, 40, 40] -> 80x80 all blue.
    let crop = rt.state.results[1].1.as_ref().expect("crop capture succeeded");
    assert_eq!((crop.width, crop.height, crop.scale), (80, 80, 2.0));
    let crop_center = &crop.rgba[(40 * 80 + 40) * 4..(40 * 80 + 40) * 4 + 4];
    assert_eq!(crop_center, &[0, 0, 255, 255]);

    // Check out-of-bounds rect (#3): EmptyRect.
    assert_eq!(rt.state.results[2].1, Err(CaptureError::EmptyRect));

    // Chained capture (#4) was queued during Frame 2's callback; paint & deliver on Frame 3.
    assert!(rt.core().has_pending_frame_captures());
    paint_cpu_and_capture(&mut rt, &mut painter, &mut buf, (160, 80));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.results.len(), 4);
    let chained = rt.state.results[3].1.as_ref().expect("chained capture succeeded");
    assert_eq!((chained.width, chained.height), (20, 20));
    assert_eq!(&chained.rgba[0..4], &[255, 0, 0, 255]);
}

#[test]
fn cancel_frame_captures_answers_pending_and_inflight_once_and_guards_requeue_loops() {
    let mut rt = Runtime::new(
        CaptureTestState::default(),
        capture_test_view,
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Queue #1 and simulate taking it into an in-flight GPU readback without answering yet.
    rt.update(|_, tx| {
        tx.capture_frame(|s: &mut CaptureTestState, res, _| s.results.push((1, res)));
    });
    let inflight = rt.core_mut().take_frame_captures();
    assert_eq!(inflight.len(), 1);

    // Queue #2 (still pending, never rendered).
    rt.update(|_, tx| {
        tx.capture_frame(|s: &mut CaptureTestState, res, _| s.results.push((2, res)));
    });

    // Window closes: both in-flight (#1) and pending (#2) receive WindowClosed immediately.
    {
        let (core, mut app) = rt.split_mut();
        core.cancel_frame_captures(&mut app, CaptureError::WindowClosed);
    }
    assert_eq!(rt.state.results.len(), 2);
    assert_eq!(rt.state.results[0], (1, Err(CaptureError::WindowClosed)));
    assert_eq!(rt.state.results[1], (2, Err(CaptureError::WindowClosed)));

    // Late answer arriving from the cancelled in-flight worker must not fire callback #1 again.
    rt.core_mut().answer_frame_capture(
        inflight[0].id,
        Ok(CapturedData::Srgb8(FramePixels { width: 1, height: 1, scale: 1.0, rgba: Arc::from([1, 2, 3, 255]) })),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.results.len(), 2);

    // Cycle guard: a callback that keeps calling capture_frame during teardown terminates cleanly.
    fn requeue(s: &mut CaptureTestState, res: Result<FramePixels, CaptureError>, tx: &mut Tx) {
        s.results.push((99, res));
        tx.capture_frame(requeue);
    }
    rt.update(|_, tx| tx.capture_frame(requeue));
    {
        let (core, mut app) = rt.split_mut();
        core.cancel_frame_captures(&mut app, CaptureError::DeviceLost);
    }
    assert!(!rt.core().has_pending_frame_captures());
    assert_eq!(rt.core().host.frame_captures.len_callbacks(), 0);
}

#[test]
fn headless_gpu_offscreen_and_async_spawn_native_capture_real_rendered_pixels() {
    use crate::render::{Gpu, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, Renderer};
    let Some(gpu) = Gpu::test_headless() else { return };
    let gpu = Arc::new(gpu);

    for (format, srgb_blend) in [(OFFSCREEN_FORMAT, true), (OFFSCREEN_FORMAT_LINEAR, false)] {
        let mut rt = Runtime::new(
            CaptureTestState { show_overlay: false, results: Vec::new() },
            capture_test_view,
            (80.0, 40.0),
            Env::new(true, 1.0),
        );
        rt.set_srgb_blend(srgb_blend);
        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(srgb_blend);
        let target = Offscreen::with_format(&gpu.device, 80, 40, format);

        rt.update(|_, tx| {
            tx.capture_frame(|s: &mut CaptureTestState, res, _| s.results.push((1, res)));
            tx.capture_frame_rect([40.0, 0.0, 40.0, 40.0], |s: &mut CaptureTestState, res, _| s.results.push((2, res)));
        });
        rt.frame(0.0);
        renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
        rt.frame(1.0 / 60.0);

        assert_eq!(rt.state.results.len(), 2, "format={format:?}");
        let full = rt.state.results[0].1.as_ref().expect("GPU full capture succeeded");
        assert_eq!((full.width, full.height, full.scale), (80, 40, 1.0));
        let left = &full.rgba[(20 * 80 + 10) * 4..(20 * 80 + 10) * 4 + 4];
        let right = &full.rgba[(20 * 80 + 60) * 4..(20 * 80 + 60) * 4 + 4];
        assert_eq!(left, &[255, 0, 0, 255], "format={format:?} left red");
        assert_eq!(right, &[0, 0, 255, 255], "format={format:?} right blue");

        let crop = rt.state.results[1].1.as_ref().expect("GPU crop capture succeeded");
        assert_eq!((crop.width, crop.height), (40, 40));
        assert_eq!(&crop.rgba[(20 * 40 + 20) * 4..(20 * 40 + 20) * 4 + 4], &[0, 0, 255, 255]);
    }

    // Async non-blocking spawn_native + CaptureClient + Waker path on real GPU texture.
    let mut rt = Runtime::new(
        CaptureTestState { show_overlay: false, results: Vec::new() },
        capture_test_view,
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 80, 40);
    let woken = Arc::new((Mutex::new(false), Condvar::new()));
    let woken_cb = Arc::clone(&woken);
    let mut client = CaptureClient::default();
    client.connect(Arc::new(move || {
        let (lock, cv) = &*woken_cb;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }));

    rt.update(|_, tx| {
        tx.capture_frame(|s: &mut CaptureTestState, res, _| s.results.push((10, res)));
        tx.capture_frame_rect([0.0, 0.0, 20.0, 20.0], |s: &mut CaptureTestState, res, _| s.results.push((11, res)));
    });
    rt.frame(0.0);
    {
        let core = rt.core_mut();
        renderer.upload_images(&gpu.device, &gpu.queue, &mut core.images);
        renderer.set_fade_stops(core.fade_stops());
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut core.text.atlas, &core.instances, (80, 40));
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, core.clear_color());
        let captures = core.take_frame_captures();
        let batch = encode_gpu_captures(
            &gpu.device,
            &mut encoder,
            target.texture(),
            true,
            OFFSCREEN_FORMAT,
            true,
            (80, 40),
            1.0,
            captures,
            &mut |id, res| client.send(id, res),
        )
        .expect("GPU batch encoded");
        renderer.submit(&gpu.queue, encoder);
        batch.spawn_native(Arc::clone(&gpu), client.sink());
    }

    let (lock, cv) = &*woken;
    let guard = lock.lock().unwrap();
    let (guard, timeout) = cv
        .wait_timeout_while(guard, Duration::from_secs(10), |done| !*done)
        .unwrap();
    assert!(!timeout.timed_out(), "async GPU capture worker must wake host");
    drop(guard);

    // Wait briefly until both replies arrive on the channel (they are sent sequentially by the worker).
    let deadline = crate::time::now() + Duration::from_secs(2);
    while rt.state.results.len() < 2 && crate::time::now() < deadline {
        if client.receive_core(rt.core_mut()) {
            rt.frame(1.0 / 60.0);
        } else {
            std::thread::yield_now();
        }
    }
    assert_eq!(rt.state.results.len(), 2);
    let full = rt.state.results[0].1.as_ref().expect("async full capture");
    assert_eq!((full.width, full.height), (80, 40));
    assert_eq!(&full.rgba[(20 * 80 + 10) * 4..(20 * 80 + 10) * 4 + 4], &[255, 0, 0, 255]);
    let sub = rt.state.results[1].1.as_ref().expect("async sub capture");
    assert_eq!((sub.width, sub.height), (20, 20));
    assert_eq!(&sub.rgba[0..4], &[255, 0, 0, 255]);

    // Surface without COPY_SRC yields UnsupportedSurface without allocating a readback buffer.
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let mut errors = Vec::new();
    let none = encode_gpu_captures(
        &gpu.device,
        &mut encoder,
        target.texture(),
        false,
        OFFSCREEN_FORMAT,
        true,
        (80, 40),
        1.0,
        vec![PendingCapture { id: 77, rect: None, kind: CaptureKind::Srgb8 }],
        &mut |id, res| errors.push((id, res)),
    );
    assert!(none.is_none());
    assert_eq!(errors, vec![(77, Err(CaptureError::UnsupportedSurface))]);
}
#[test]
fn linear_frame_pixels_accessors_preserve_unclamped_wide_gamut_and_bounds() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);

    let p3_red = crate::Color::p3(1.0, 0.0, 0.0);
    let p3_green = crate::Color::p3(0.0, 1.0, 0.0);
    let hdr = [3.5_f32, 12.0, 0.25, 1.0];
    let px = LinearFramePixels {
        width: 2,
        height: 2,
        scale: 2.0,
        rgba: Arc::from([
            [p3_red.r, p3_red.g, p3_red.b, p3_red.a],
            [p3_green.r, p3_green.g, p3_green.b, p3_green.a],
            hdr,
            [0.0, 0.0, 0.0, 0.0],
        ]),
    };

    assert_eq!(px.pixel(0, 0), Some([p3_red.r, p3_red.g, p3_red.b, 1.0]));
    let red = px.pixel_color(0, 0).expect("p3 red in bounds");
    assert_eq!(red, p3_red);
    assert!(red.r > 1.2 && red.g < -0.04 && red.b < -0.015);
    let p3_rt = red.to_p3();
    assert!((p3_rt[0] - 1.0).abs() < 1e-4 && p3_rt[1].abs() < 1e-4 && p3_rt[2].abs() < 1e-4);

    let green = px.pixel_color(1, 0).expect("p3 green in bounds");
    assert_eq!(green, p3_green);
    assert!(green.r < -0.22 && green.g > 1.04 && green.b < -0.07);

    let bright = px.pixel_color(0, 1).expect("hdr pixel in bounds");
    assert_eq!(bright, crate::Color { r: 3.5, g: 12.0, b: 0.25, a: 1.0 });
    assert_eq!(px.pixel_color(1, 1), Some(crate::Color::TRANSPARENT));

    // Out-of-bounds, overflow, empty, and truncated buffers return None.
    assert_eq!(px.pixel(2, 0), None);
    assert_eq!(px.pixel(0, 2), None);
    assert_eq!(px.pixel_color(u32::MAX, 0), None);
    let empty = LinearFramePixels { width: 0, height: 2, scale: 1.0, rgba: Arc::from([]) };
    assert_eq!(empty.pixel_color(0, 0), None);
    let short = LinearFramePixels { width: 2, height: 2, scale: 1.0, rgba: Arc::from([[1.0; 4]]) };
    assert_eq!(short.pixel(0, 0), Some([1.0; 4]));
    assert_eq!(short.pixel(1, 0), None);
}

#[test]
fn decode_region_linear_preserves_unclamped_f16_wide_gamut_hdr_subnormals_and_negatives() {
    let push_f16 = |buf: &mut Vec<u8>, vals: [u16; 4]| {
        for v in vals {
            buf.extend_from_slice(&v.to_le_bytes());
        }
    };
    let push_f32 = |buf: &mut Vec<u8>, vals: [f32; 4]| {
        push_f16(buf, vals.map(rune_paint::f32_to_f16_bits));
    };

    // Pure Display P3 red opaque and 50%-alpha premultiplied.
    let p3_red = crate::Color::p3(1.0, 0.0, 0.0);
    let mut wide = Vec::new();
    push_f32(&mut wide, [p3_red.r, p3_red.g, p3_red.b, 1.0]);
    push_f32(&mut wide, [p3_red.r * 0.5, p3_red.g * 0.5, p3_red.b * 0.5, 0.5]);
    // HDR > 1.0 opaque and 50%-alpha premultiplied.
    push_f32(&mut wide, [4.0, 12.5, 100.0, 1.0]);
    push_f32(&mut wide, [2.0, 6.25, 50.0, 0.5]);

    let decoded = decode_region_to_straight_linear(&wide, 32, [0, 0, 4, 1], rune_gpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(decoded.len(), 4);
    assert_eq!(
        decoded[0],
        [
            rune_paint::f16_bits_to_f32(rune_paint::f32_to_f16_bits(p3_red.r)),
            rune_paint::f16_bits_to_f32(rune_paint::f32_to_f16_bits(p3_red.g)),
            rune_paint::f16_bits_to_f32(rune_paint::f32_to_f16_bits(p3_red.b)),
            1.0,
        ]
    );
    assert!(decoded[0][0] > 1.2 && decoded[0][1] < -0.04 && decoded[0][2] < -0.015);
    assert!((decoded[1][0] - p3_red.r).abs() < 0.003);
    assert!((decoded[1][1] - p3_red.g).abs() < 0.001);
    assert!((decoded[1][2] - p3_red.b).abs() < 0.001);
    assert_eq!(decoded[1][3], 0.5);
    assert_eq!(decoded[2], [4.0, 12.5, 100.0, 1.0]);
    assert_eq!(decoded[3], [4.0, 12.5, 100.0, 0.5]);

    // Existing sRGB8 readback on the exact same Display P3 red stays clamped & backward compatible.
    let srgb8 = decode_region_to_straight_rgba(&wide, 32, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(srgb8, vec![255, 0, 0, 255]);

    // Subnormal RGB (positive & negative) and subnormal positive alpha.
    let pos_sub = 0x0001_u16; // +2^-24
    let neg_sub = 0x8001_u16; // -2^-24
    let max_sub = 0x03ff_u16; // 1023 * 2^-24
    let neg_two_sub = 0x8002_u16; // -2 * 2^-24
    let one = rune_paint::f32_to_f16_bits(1.0);
    let zero = rune_paint::f32_to_f16_bits(0.0);

    let mut edge = Vec::new();
    push_f16(&mut edge, [pos_sub, neg_sub, max_sub, one]);
    push_f16(&mut edge, [pos_sub, neg_two_sub, zero, pos_sub]);
    // Zero, -0.0, negative normal, negative subnormal, NaN, +inf, -inf alphas -> [0.0; 4].
    for bad_alpha in [
        zero,
        0x8000_u16,
        rune_paint::f32_to_f16_bits(-0.5),
        neg_sub,
        0x7e00_u16, // NaN
        0x7c00_u16, // +inf
        0xfc00_u16, // -inf
    ] {
        push_f16(
            &mut edge,
            [one, rune_paint::f32_to_f16_bits(-0.25), rune_paint::f32_to_f16_bits(8.0), bad_alpha],
        );
    }
    let edge_out = decode_region_to_straight_linear(&edge, edge.len(), [0, 0, 9, 1], rune_gpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(
        edge_out[0],
        [
            rune_paint::f16_bits_to_f32(pos_sub),
            rune_paint::f16_bits_to_f32(neg_sub),
            rune_paint::f16_bits_to_f32(max_sub),
            1.0,
        ]
    );
    assert_eq!(edge_out[1], [1.0, -2.0, 0.0, rune_paint::f16_bits_to_f32(pos_sub)]);
    for (i, px) in edge_out[2..].iter().enumerate() {
        assert_eq!(*px, [0.0; 4], "invalid alpha entry {i} must decode to zero");
    }

    // Row-padded 3x2 Rgba16Float buffer (stride 32 = 24 bytes pixels + 8 bytes padding); crop [1, 1, 2, 1].
    let mut padded = vec![0xaa_u8; 64];
    let write_at = |buf: &mut [u8], off: usize, vals: [f32; 4]| {
        for (i, v) in vals.into_iter().enumerate() {
            buf[off + i * 2..off + i * 2 + 2].copy_from_slice(&rune_paint::f32_to_f16_bits(v).to_le_bytes());
        }
    };
    write_at(&mut padded, 32 + 8, [1.5, -0.25, 0.0, 1.0]);
    write_at(&mut padded, 32 + 16, [-0.5, 2.0, 0.5, 0.5]);
    let sub = decode_region_to_straight_linear(&padded, 32, [1, 1, 2, 1], rune_gpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(sub, vec![[1.5, -0.25, 0.0, 1.0], [-1.0, 4.0, 1.0, 0.5]]);
}

#[test]
fn decode_region_linear_handles_sdr_8bit_and_rgb10a2_formats_and_errors() {
    // Bgra8Unorm with row padding (stride 16, 2x2):
    // (0,0)=red, (1,0)=50% alpha straight sRGB 0.5 green (premul 64/128), (0,1)=transparent garbage, (1,1)=mid gray 128.
    let mut bgra = vec![0u8; 32];
    bgra[0..4].copy_from_slice(&[0, 0, 255, 255]);
    bgra[4..8].copy_from_slice(&[0, 64, 0, 128]);
    bgra[16..20].copy_from_slice(&[99, 88, 77, 0]);
    bgra[20..24].copy_from_slice(&[128, 128, 128, 255]);

    let out = decode_region_to_straight_linear(&bgra, 16, [0, 0, 2, 2], rune_gpu::TextureFormat::Bgra8Unorm).unwrap();
    assert_eq!(out[0], [1.0, 0.0, 0.0, 1.0]);
    assert!((out[1][1] - crate::color::srgb_decode(0.5)).abs() < 1e-6);
    assert!((out[1][3] - 128.0 / 255.0).abs() < 1e-6);
    assert_eq!(out[2], [0.0; 4]);
    let gray_lin = crate::color::srgb_decode(128.0 / 255.0);
    assert!((out[3][0] - gray_lin).abs() < 1e-6 && (out[3][1] - gray_lin).abs() < 1e-6 && (out[3][2] - gray_lin).abs() < 1e-6);

    // Rgba8Unorm overshoot (channel > alpha) clamps cleanly to [0.0, 1.0].
    let rgba_over = [200u8, 0, 100, 100];
    let over_out = decode_region_to_straight_linear(&rgba_over, 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgba8Unorm).unwrap();
    assert_eq!(over_out[0][0], 1.0);
    assert_eq!(over_out[0][2], 1.0);

    // Bgra8UnormSrgb unpremultiplies in linear light without intermediate u8 quantization.
    let a = 128.0_f32 / 255.0;
    let premul_srgb = (crate::color::srgb_encode(0.5 * a) * 255.0).round() as u8;
    let srgb_bgra = [0u8, 0, premul_srgb, 128];
    let srgb_out = decode_region_to_straight_linear(&srgb_bgra, 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Bgra8UnormSrgb).unwrap();
    assert!((srgb_out[0][0] - 0.5).abs() < 0.01, "got {}", srgb_out[0][0]);
    assert_eq!(srgb_out[0][1], 0.0);
    assert!((srgb_out[0][3] - a).abs() < 1e-6);

    // Rgba8UnormSrgb overshoot clamps cleanly to 1.0.
    let srgb_over = [255u8, 0, 0, 200];
    let srgb_over_out = decode_region_to_straight_linear(&srgb_over, 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgba8UnormSrgb).unwrap();
    assert_eq!(srgb_over_out[0][0], 1.0);

    // Rgb10a2Unorm preserves 10-bit precision into linear f32 and zeroes transparent pixels.
    let packed_opaque = 1023u32 | (512u32 << 20) | (3u32 << 30);
    let packed_zero = 1023u32;
    let mut r10 = Vec::new();
    r10.extend_from_slice(&packed_opaque.to_le_bytes());
    r10.extend_from_slice(&packed_zero.to_le_bytes());
    let r10_out = decode_region_to_straight_linear(&r10, 8, [0, 0, 2, 1], rune_gpu::TextureFormat::Rgb10a2Unorm).unwrap();
    assert_eq!(r10_out[0][0], 1.0);
    assert_eq!(r10_out[0][1], 0.0);
    assert!((r10_out[0][2] - crate::color::srgb_decode(512.0 / 1023.0)).abs() < 1e-6);
    assert_eq!(r10_out[0][3], 1.0);
    assert_eq!(r10_out[1], [0.0; 4]);

    // Error paths.
    assert_eq!(
        decode_region_to_straight_linear(&[0; 16], 4, [0, 0, 1, 1], rune_gpu::TextureFormat::Depth24Plus),
        Err(CaptureError::UnsupportedFormat)
    );
    assert_eq!(
        decode_region_to_straight_linear(&[0; 16], 4, [0, 0, 0, 1], rune_gpu::TextureFormat::Rgba8Unorm),
        Err(CaptureError::EmptyRect)
    );
    assert!(matches!(
        decode_region_to_straight_linear(&[0; 4], 8, [0, 0, 1, 1], rune_gpu::TextureFormat::Rgba16Float),
        Err(CaptureError::Failed(_))
    ));
}

#[derive(Default)]
struct MixedCaptureState {
    srgb: Vec<(usize, Result<FramePixels, CaptureError>)>,
    linear: Vec<(usize, Result<LinearFramePixels, CaptureError>)>,
}

fn mixed_capture_view(_: &MixedCaptureState, _: &mut Cx<MixedCaptureState>) -> El {
    row()
        .w_full()
        .h_full()
        .child(el().w(40.0).h(40.0).fill(crate::color::hex("#8040c0").unwrap()))
        .child(el().w(40.0).h(40.0).fill(crate::color::hex("#0000ff").unwrap()))
}

#[test]
fn runtime_cpu_capture_linear_mixed_with_srgb8_crops_and_cancels() {
    let scale = 2.0_f32;
    let mut rt = Runtime::new(
        MixedCaptureState::default(),
        mixed_capture_view,
        (80.0, 40.0),
        Env::new(true, scale),
    );
    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 160 * 80 * 4];
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.capture_frame(|s: &mut MixedCaptureState, res, _| s.srgb.push((1, res)));
        tx.capture_frame_linear(|s: &mut MixedCaptureState, res, _| s.linear.push((2, res)));
        tx.capture_frame_rect_linear([40.0, 0.0, 40.0, 40.0], |s: &mut MixedCaptureState, res, _| {
            s.linear.push((3, res));
        });
        tx.capture_frame_rect_linear([500.0, 0.0, 9.0, 9.0], |s: &mut MixedCaptureState, res, _| {
            s.linear.push((4, res));
        });
    });

    rt.frame(1.0 / 60.0);
    paint_cpu_and_capture(&mut rt, &mut painter, &mut buf, (160, 80));
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.srgb.len(), 1);
    let srgb_full = rt.state.srgb[0].1.as_ref().expect("srgb8 capture");
    let srgb_left = &srgb_full.rgba[(40 * 160 + 20) * 4..(40 * 160 + 20) * 4 + 4];
    assert_eq!(srgb_left, &[0x80, 0x40, 0xc0, 0xff]);

    assert_eq!(rt.state.linear.len(), 3);
    let lin_full = rt.state.linear[0].1.as_ref().expect("linear full capture");
    assert_eq!((lin_full.width, lin_full.height, lin_full.scale), (160, 80, 2.0));
    let want_left = crate::color::hex("#8040c0").unwrap();
    let got_left = lin_full.pixel_color(20, 40).expect("left linear pixel");
    assert!((got_left.r - want_left.r).abs() < 1e-4);
    assert!((got_left.g - want_left.g).abs() < 1e-4);
    assert!((got_left.b - want_left.b).abs() < 1e-4);
    assert_eq!(got_left.a, 1.0);

    let lin_crop = rt.state.linear[1].1.as_ref().expect("linear crop capture");
    assert_eq!((lin_crop.width, lin_crop.height, lin_crop.scale), (80, 80, 2.0));
    assert_eq!(lin_crop.pixel(40, 40), Some([0.0, 0.0, 1.0, 1.0]));

    assert_eq!(rt.state.linear[2], (4, Err(CaptureError::EmptyRect)));

    // Cancelling a pending linear capture delivers WindowClosed once and ignores late replies.
    rt.update(|_, tx| {
        tx.capture_frame_linear(|s: &mut MixedCaptureState, res, _| s.linear.push((5, res)));
    });
    let inflight = rt.core_mut().take_frame_captures();
    {
        let (core, mut app) = rt.split_mut();
        core.cancel_frame_captures(&mut app, CaptureError::WindowClosed);
    }
    assert_eq!(rt.state.linear.len(), 4);
    assert_eq!(rt.state.linear[3], (5, Err(CaptureError::WindowClosed)));
    rt.core_mut().answer_frame_capture(
        inflight[0].id,
        Ok(CapturedData::LinearF32(LinearFramePixels {
            width: 1,
            height: 1,
            scale: 1.0,
            rgba: Arc::from([[1.0, 0.0, 0.0, 1.0]]),
        })),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.linear.len(), 4);
}

#[cfg(not(target_arch = "wasm32"))]
fn encode_display_p3_png_for_capture(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    use image::ImageEncoder;
    let mut plain = Vec::new();
    image::codecs::png::PngEncoder::new(&mut plain)
        .write_image(rgba, w, h, image::ExtendedColorType::Rgba8)
        .unwrap();
    let ihdr_len = u32::from_be_bytes(plain[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let mut out = Vec::with_capacity(plain.len() + 16);
    out.extend_from_slice(&plain[..split]);
    let kind = b"cICP";
    let body = &[12u8, 13, 0, 1];
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut crc = !0u32;
    for &b in kind.iter().chain(body.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
    out.extend_from_slice(&plain[split..]);
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_gpu_rgba16float_linear_capture_preserves_p3_quad_and_p3_png() {
    use crate::render::{Gpu, Offscreen, Renderer};
    use crate::{Color, ColorGamut, ImageCache, ImageFilter};

    let Some(gpu) = Gpu::test_headless() else { return };
    let cache = ImageCache::new(Arc::new(|| {}));
    let p3_png = encode_display_p3_png_for_capture(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255]);
    let p3_img = cache.load(p3_png);
    assert_eq!(p3_img.wait(), Ok([2, 1]));
    assert_eq!(p3_img.gamut(), ColorGamut::DisplayP3);

    struct WideState {
        img: crate::Image,
        srgb_crop: Option<Result<FramePixels, CaptureError>>,
        quad_crop: Option<Result<LinearFramePixels, CaptureError>>,
        png_crop: Option<Result<LinearFramePixels, CaptureError>>,
        full: Option<Result<LinearFramePixels, CaptureError>>,
    }

    let (w, h) = (64u32, 16u32);
    let mut rt = Runtime::new(
        WideState { img: p3_img, srgb_crop: None, quad_crop: None, png_crop: None, full: None },
        |s, _| {
            row()
                .size(64.0, 16.0)
                .child(el().size(16.0, 16.0).fill(Color::p3(1.0, 0.0, 0.0)))
                .child(el().size(16.0, 16.0).fill(Color::p3(0.0, 1.0, 0.0)))
                .child(el().size(32.0, 16.0).pixels(s.img.pixels()).image_filter(ImageFilter::Nearest))
        },
        (w as f32, h as f32),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);

    let format = rune_gpu::TextureFormat::Rgba16Float;
    let mut renderer = Renderer::new(&gpu.device, format);
    assert!(!renderer.srgb_blend());
    let target = Offscreen::with_format(&gpu.device, w, h, format);

    // Queue mixed sRGB8 + linear 9x9 crops and a full linear capture in one shared batch.
    rt.update(|_, tx| {
        tx.capture_frame_rect([3.0, 3.0, 9.0, 9.0], |s: &mut WideState, res, _| s.srgb_crop = Some(res));
        tx.capture_frame_rect_linear([3.0, 3.0, 9.0, 9.0], |s: &mut WideState, res, _| s.quad_crop = Some(res));
        tx.capture_frame_rect_linear([35.0, 3.0, 9.0, 9.0], |s: &mut WideState, res, _| s.png_crop = Some(res));
        tx.capture_frame_linear(|s: &mut WideState, res, _| s.full = Some(res));
    });
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);
    let raw = target.read(&gpu.device);
    let sample_raw = |x: u32, y: u32| -> [f32; 4] {
        let at = ((y * w + x) * 8) as usize;
        [
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([raw[at], raw[at + 1]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([raw[at + 2], raw[at + 3]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([raw[at + 4], raw[at + 5]])),
            rune_paint::f16_bits_to_f32(u16::from_le_bytes([raw[at + 6], raw[at + 7]])),
        ]
    };

    rt.frame(1.0 / 60.0);

    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let quad = rt.state.quad_crop.as_ref().expect("quad crop delivered").as_ref().expect("quad crop ok");
    assert_eq!((quad.width, quad.height, quad.scale), (9, 9, 1.0));
    assert_eq!(quad.rgba.len(), 81);
    let quad_px = quad.pixel_color(4, 4).expect("quad center");
    assert!(quad_px.r > 1.2 && quad_px.g < -0.04 && quad_px.b < -0.015, "quad P3 red: {quad_px:?}");
    assert!((quad_px.r - p3_red.r).abs() < 0.005);
    assert!((quad_px.g - p3_red.g).abs() < 0.005);
    assert!((quad_px.b - p3_red.b).abs() < 0.005);
    assert_eq!(quad.pixel(4, 4).unwrap(), sample_raw(7, 7));

    let png = rt.state.png_crop.as_ref().expect("png crop delivered").as_ref().expect("png crop ok");
    assert_eq!((png.width, png.height), (9, 9));
    let png_px = png.pixel_color(4, 4).expect("png center");
    assert!(png_px.r > 1.2 && png_px.g < -0.04 && png_px.b < -0.015, "png P3 red: {png_px:?}");
    assert!((png_px.r - quad_px.r).abs() < 0.005);
    assert!((png_px.g - quad_px.g).abs() < 0.005);
    assert!((png_px.b - quad_px.b).abs() < 0.005);
    assert_eq!(png.pixel(4, 4).unwrap(), sample_raw(39, 7));

    let full = rt.state.full.as_ref().expect("full delivered").as_ref().expect("full ok");
    assert_eq!((full.width, full.height), (w, h));
    let g_quad = full.pixel_color(24, 8).expect("green quad");
    let g_png = full.pixel_color(56, 8).expect("green png");
    assert!(g_quad.r < -0.22 && g_quad.g > 1.04 && g_quad.b < -0.07, "quad P3 green: {g_quad:?}");
    assert!((g_png.r - g_quad.r).abs() < 0.005 && (g_png.g - g_quad.g).abs() < 0.005 && (g_png.b - g_quad.b).abs() < 0.005);

    // Simultaneous sRGB8 capture over the same P3 red quad remains clamped [255, 0, 0, 255].
    let srgb = rt.state.srgb_crop.as_ref().expect("srgb crop delivered").as_ref().expect("srgb crop ok");
    assert_eq!((srgb.width, srgb.height), (9, 9));
    let mid = (4 * 9 + 4) * 4;
    assert_eq!(&srgb.rgba[mid..mid + 4], &[255, 0, 0, 255]);

    // SDR Bgra8UnormSrgb linear capture returns matching linear [0.0, 1.0] values without error.
    let mut sdr_rt = Runtime::new(
        MixedCaptureState::default(),
        mixed_capture_view,
        (80.0, 40.0),
        Env::new(true, 1.0),
    );
    sdr_rt.set_srgb_blend(false);
    let sdr_fmt = rune_gpu::TextureFormat::Bgra8UnormSrgb;
    let mut sdr_renderer = Renderer::new(&gpu.device, sdr_fmt);
    sdr_renderer.set_srgb_blend(false);
    let sdr_target = Offscreen::with_format(&gpu.device, 80, 40, sdr_fmt);
    sdr_rt.update(|_, tx| {
        tx.capture_frame_rect_linear([10.0, 10.0, 9.0, 9.0], |s: &mut MixedCaptureState, res, _| {
            s.linear.push((1, res));
        });
    });
    sdr_rt.frame(0.0);
    sdr_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &sdr_target, &mut sdr_rt);
    sdr_rt.frame(1.0 / 60.0);

    let sdr_px = sdr_rt.state.linear[0].1.as_ref().expect("sdr linear capture ok").pixel_color(4, 4).unwrap();
    let want = crate::color::hex("#8040c0").unwrap();
    for ch in [sdr_px.r, sdr_px.g, sdr_px.b, sdr_px.a] {
        assert!((0.0..=1.0).contains(&ch), "SDR linear channel out of [0, 1]: {sdr_px:?}");
    }
    assert!((sdr_px.r - want.r).abs() < 0.01 && (sdr_px.g - want.g).abs() < 0.01 && (sdr_px.b - want.b).abs() < 0.01);
}

#[test]
fn decode_rgba16float_srgb_blend_avoids_double_gamma_and_decodes_extended_p3() {
    let pack = |px: [f32; 4]| -> [u8; 8] {
        let mut out = [0u8; 8];
        for (i, v) in px.into_iter().enumerate() {
            out[i * 2..i * 2 + 2].copy_from_slice(&rune_paint::f32_to_f16_bits(v).to_le_bytes());
        }
        out
    };
    let p3_red = crate::Color::p3(1.0, 0.0, 0.0);
    let mut buf = Vec::new();
    // Pixel 0: straight sRGB 0.5 at alpha 0.5 -> premul [0.25, 0.25, 0.25, 0.5].
    buf.extend_from_slice(&pack([0.25, 0.25, 0.25, 0.5]));
    // Pixel 1: opaque extended-sRGB Display P3 red (R > 1, G < 0, B < 0).
    buf.extend_from_slice(&pack(p3_red.premul_srgb(1.0)));

    let srgb8 = decode_region_to_straight_rgba_with(&buf, 16, [0, 0, 2, 1], rune_gpu::TextureFormat::Rgba16Float, true).unwrap();
    assert_eq!(&srgb8[0..4], &[128, 128, 128, 128], "no double-gamma on gamma Rgba16Float");
    assert_eq!(&srgb8[4..8], &[255, 0, 0, 255], "out-of-gamut P3 red clamps cleanly to sRGB8");

    let lin = decode_region_to_straight_linear_with(&buf, 16, [0, 0, 2, 1], rune_gpu::TextureFormat::Rgba16Float, true).unwrap();
    let want_mid = crate::color::srgb_decode(0.5);
    assert!((lin[0][0] - want_mid).abs() < 0.002 && (lin[0][3] - 0.5).abs() < 0.002, "{:?}", lin[0]);
    assert!((lin[1][0] - p3_red.r).abs() < 0.005, "R: {:?}", lin[1]);
    assert!((lin[1][1] - p3_red.g).abs() < 0.005, "G: {:?}", lin[1]);
    assert!((lin[1][2] - p3_red.b).abs() < 0.005, "B: {:?}", lin[1]);
}
