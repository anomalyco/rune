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

    let decoded = decode_region_to_straight_rgba(&bgra, 16, [0, 0, 2, 2], wgpu::TextureFormat::Bgra8Unorm).unwrap();
    assert_eq!(&decoded[0..4], &[255, 0, 0, 255]);
    assert_eq!(decoded[4], 0);
    assert!((decoded[5] as i32 - 199).abs() <= 1, "unpremultiplied green {}", decoded[5]);
    assert_eq!(decoded[7], 128);
    assert_eq!(&decoded[8..12], &[0, 0, 0, 0]);
    assert_eq!(&decoded[12..16], &[0, 0, 255, 255]);

    // Sub-region crop [1, 1, 1, 1] -> opaque blue.
    let sub = decode_region_to_straight_rgba(&bgra, 16, [1, 1, 1, 1], wgpu::TextureFormat::Bgra8Unorm).unwrap();
    assert_eq!(sub, vec![0, 0, 255, 255]);

    // Bgra8UnormSrgb unpremultiplies in linear light: linear 0.5 * alpha 0.5 = 0.25 -> srgb_encode(0.25) ~= 0.537 (137).
    let premul_srgb = (crate::color::srgb_encode(0.25) * 255.0).round() as u8;
    let srgb_bgra = [0u8, 0, premul_srgb, 128];
    let srgb_out = decode_region_to_straight_rgba(&srgb_bgra, 4, [0, 0, 1, 1], wgpu::TextureFormat::Bgra8UnormSrgb).unwrap();
    let expected_straight = (crate::color::srgb_encode(0.5) * 255.0).round() as u8;
    assert!((srgb_out[0] as i32 - expected_straight as i32).abs() <= 2, "got {} expected ~{}", srgb_out[0], expected_straight);
    assert_eq!(srgb_out[3], 128);

    // Rgba16Float: linear premultiplied (0.5, 0.0, 0.25, 0.5) -> straight linear (1.0, 0.0, 0.5, 0.5).
    let mut f16_bytes = Vec::new();
    for v in [0.5_f32, 0.0, 0.25, 0.5] {
        f16_bytes.extend_from_slice(&half::f16::from_f32(v).to_le_bytes());
    }
    let f16_out = decode_region_to_straight_rgba(&f16_bytes, 8, [0, 0, 1, 1], wgpu::TextureFormat::Rgba16Float).unwrap();
    assert_eq!(f16_out[0], 255);
    assert_eq!(f16_out[1], 0);
    assert!((f16_out[2] as i32 - expected_straight as i32).abs() <= 2);
    assert_eq!(f16_out[3], 128);

    // Rgb10a2Unorm: r=1023, g=0, b=512, a=3.
    let packed = 1023u32 | (512u32 << 20) | (3u32 << 30);
    let r10_out = decode_region_to_straight_rgba(&packed.to_le_bytes(), 4, [0, 0, 1, 1], wgpu::TextureFormat::Rgb10a2Unorm).unwrap();
    assert_eq!(r10_out[0], 255);
    assert_eq!(r10_out[1], 0);
    assert!((r10_out[2] as i32 - 128).abs() <= 1);
    assert_eq!(r10_out[3], 255);

    // Unsupported format returns UnsupportedFormat.
    assert_eq!(
        decode_region_to_straight_rgba(&[0; 16], 4, [0, 0, 1, 1], wgpu::TextureFormat::Depth24Plus),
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
    let cfg = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 160,
        height: 80,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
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
        Ok(FramePixels { width: 1, height: 1, scale: 1.0, rgba: Arc::from([1, 2, 3, 255]) }),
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
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while rt.state.results.len() < 2 && std::time::Instant::now() < deadline {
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
        (80, 40),
        1.0,
        vec![PendingCapture { id: 77, rect: None }],
        &mut |id, res| errors.push((id, res)),
    );
    assert!(none.is_none());
    assert_eq!(errors, vec![(77, Err(CaptureError::UnsupportedSurface))]);
}
