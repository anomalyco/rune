use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use super::*;
use crate::color::{Color, srgb_encode};
#[cfg(not(target_arch = "wasm32"))]
use super::snapshot::{crop, to_straight_rgba};

#[test]
fn snapshot_crop_clamps_to_the_frame_in_device_pixels() {
    assert_eq!(crop([10.0, 5.0, 20.0, 10.0], 2.0, (400, 300)), Some([20, 10, 40, 20]));
    assert_eq!(crop([-5.0, -5.0, 10.0, 10.0], 2.0, (400, 300)), Some([0, 0, 10, 10]));
    assert_eq!(crop([190.0, 0.0, 50.0, 10.0], 2.0, (400, 300)), Some([380, 0, 20, 20]));
    assert_eq!(crop([500.0, 0.0, 10.0, 10.0], 2.0, (400, 300)), None);
}

#[test]
fn readback_unpremultiplies_and_swaps_bgra() {
    let mut unorm = [0, 0, 128, 128, 10, 20, 30, 255, 50, 60, 70, 0];
    to_straight_rgba(&mut unorm, true, false);
    assert_eq!(unorm, [255, 0, 0, 128, 30, 20, 10, 255, 0, 0, 0, 0]);

    // Straight linear (0.25, 0.5, 0.125) tested at multiple alphas on both sRGB and non-sRGB targets.
    let lin = [0.25_f32, 0.5, 0.125];
    let straight = lin.map(|v| (srgb_encode(v) * 255.0).round() as u8);
    for a_u8 in [64u8, 128, 192, 255] {
        let a = f32::from(a_u8) / 255.0;
        // *Srgb target bytes: srgb_encode(linear_rgb * a), in BGRA and RGBA order.
        let srgb_rgba = [
            (srgb_encode(lin[0] * a) * 255.0).round() as u8,
            (srgb_encode(lin[1] * a) * 255.0).round() as u8,
            (srgb_encode(lin[2] * a) * 255.0).round() as u8,
            a_u8,
        ];
        let mut from_rgba = srgb_rgba;
        to_straight_rgba(&mut from_rgba, false, true);
        let mut from_bgra = [srgb_rgba[2], srgb_rgba[1], srgb_rgba[0], srgb_rgba[3]];
        to_straight_rgba(&mut from_bgra, true, true);
        assert_eq!(from_rgba, from_bgra);
        for c in 0..3 {
            assert!(from_rgba[c].abs_diff(straight[c]) <= 2, "srgb alpha {a_u8} ch {c}: got {} expected {}", from_rgba[c], straight[c]);
        }
        assert_eq!(from_rgba[3], a_u8);

        // Non-sRGB target bytes (`srgb_blend`): srgb_encode(linear_rgb) * a.
        let unorm_rgba = [
            (srgb_encode(lin[0]) * a * 255.0).round() as u8,
            (srgb_encode(lin[1]) * a * 255.0).round() as u8,
            (srgb_encode(lin[2]) * a * 255.0).round() as u8,
            a_u8,
        ];
        let mut from_unorm = [unorm_rgba[2], unorm_rgba[1], unorm_rgba[0], unorm_rgba[3]];
        to_straight_rgba(&mut from_unorm, true, false);
        for c in 0..3 {
            assert!(from_unorm[c].abs_diff(straight[c]) <= 2, "unorm alpha {a_u8} ch {c}: got {} expected {}", from_unorm[c], straight[c]);
        }
        assert_eq!(from_unorm[3], a_u8);
    }
    let mut zero_srgb = [99, 137, 71, 0];
    to_straight_rgba(&mut zero_srgb, true, true);
    assert_eq!(zero_srgb, [0, 0, 0, 0]);
}

#[test]
fn snapshot_unpremultiplies_correctly_on_srgb_and_unorm_targets() {
    use crate::render::{Gpu, Instance, KIND_RECT, NO_CLIP, Renderer};
    let Some(gpu) = Gpu::test_headless() else { return };
    let expected_rgb = [0.25_f32, 0.5, 0.125].map(|v| (srgb_encode(v) * 255.0).round() as u8);
    let expected_a = (0.5_f32 * 255.0).round() as u8;
    for (format, srgb_blend) in [
        (rune_gpu::TextureFormat::Bgra8UnormSrgb, false),
        (rune_gpu::TextureFormat::Bgra8Unorm, true),
    ] {
        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.set_srgb_blend(srgb_blend);
        let color = Color { r: 0.25, g: 0.5, b: 0.125, a: 0.5 };
        let fill = if srgb_blend { color.premul_srgb(1.0) } else { color.premul(1.0) };
        let inst = Instance {
            rect: [0.0, 0.0, 8.0, 8.0],
            radii: [0.0; 4],
            fill,
            border: [0.0; 4],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        };
        let mut atlas = crate::text::Atlas::new();
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &[inst], (8, 8));
        let shot = snapshot(&gpu, &renderer, (8, 8), 1.0, [0.0; 4], [0.0, 0.0, 8.0, 8.0]).expect("snapshot");
        let rgba = crate::tooling::test_png::load_from_memory(shot.png_data()).expect("valid png");
        let px = rgba.get_pixel(4, 4).0;
        for c in 0..3 {
            assert!(
                px[c].abs_diff(expected_rgb[c]) <= 2,
                "{format:?}: channel {c} got {}, expected {} (pixel {px:?})",
                px[c], expected_rgb[c],
            );
        }
        assert!(px[3].abs_diff(expected_a) <= 1, "{format:?}: alpha got {}, expected {expected_a}", px[3]);
    }
}

#[test]
fn prepare_image_delivers_snapshot_or_custom_image_to_on_image_cross_platform() {
    use std::sync::Mutex;
    super::register_drag_out();
    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();

    // Without a GPU source, a custom image still triggers on_image; no custom image skips it.
    let sink = seen.clone();
    let custom_png = DragImage::rgba(2, 2, &[255, 0, 0, 255].repeat(4)).unwrap();
    let with_custom = DragItem::new()
        .text("row")
        .image(custom_png.clone())
        .on_image(move |img| sink.lock().unwrap().push(img.png_data().to_vec()));
    let got_snap = start::capture_and_notify(&with_custom, [0.0; 4], [0.0, 0.0, 8.0, 8.0], None);
    assert!(got_snap.is_none());
    assert_eq!(*seen.lock().unwrap(), [custom_png.png_data().to_vec()]);

    let sink = seen.clone();
    let no_img = DragItem::new()
        .text("row")
        .on_image(move |img| sink.lock().unwrap().push(img.png_data().to_vec()));
    let got_snap = start::capture_and_notify(&no_img, [0.0; 4], [0.0, 0.0, 8.0, 8.0], None);
    assert!(got_snap.is_none());
    assert_eq!(seen.lock().unwrap().len(), 1, "without snapshot or custom image, on_image is not called");

    // With a headless GPU, capture_and_notify renders the element snapshot and delivers it to on_image.
    use crate::render::{Gpu, Instance, KIND_RECT, NO_CLIP, Renderer};
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
    let inst = Instance {
        rect: [0.0, 0.0, 8.0, 8.0],
        radii: [0.0; 4],
        fill: Color::WHITE.premul(1.0),
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut atlas = crate::text::Atlas::new();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &[inst], (8, 8));
    let source = SnapshotSource { gpu: &gpu, renderer: &renderer, size: (8, 8), scale: 1.0 };
    let shot = start::capture_and_notify(&no_img, [0.0; 4], [0.0, 0.0, 8.0, 8.0], Some(source))
        .expect("headless snapshot");
    let log = seen.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[1], shot.png_data());
    let decoded = crate::tooling::test_png::load_from_memory(&log[1]).expect("valid snapshot png");
    assert_eq!(decoded.dimensions(), (8, 8));
}

#[test]
fn wayland_and_x11_offer_promised_files_lazily_without_invoking_writers() {
    use crate::platform::wayland::drag_source::mime::{MIME_URI_LIST, offers_from_item};
    use crate::platform::x11::drag_source::protocol::{
        TARGET_XDS, parse_xds_destination, x11_offers_from_item,
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let single = DragItem::new().promise_bytes("../invoice.pdf", move || {
        calls_c.fetch_add(1, Ordering::SeqCst);
        Ok(b"%PDF".to_vec())
    });

    // Wayland offers text/uri-list lazily; writer stays uncalled until resolve().
    let wl = offers_from_item(&single);
    assert_eq!(wl.len(), 1);
    assert_eq!(wl[0].mime, MIME_URI_LIST);
    assert!(wl[0].lazy.is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // X11 offers XdndDirectSave0 ahead of lazy text/uri-list for a single promised file.
    let x11_single = x11_offers_from_item(&single);
    let mimes: Vec<&str> = x11_single.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(mimes, [TARGET_XDS, MIME_URI_LIST]);
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Resolving the Wayland lazy offer invokes the writer once and produces a valid file:// URI.
    let resolved = wl[0].to_payload().resolve().expect("uri-list bytes");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let resolved_again = wl[0].to_payload().resolve().expect("cached uri-list bytes");
    assert_eq!(resolved, resolved_again);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let parsed = crate::clipboard::uri_list::parse(&resolved);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].file_name().unwrap(), "invoice.pdf");
    assert_eq!(std::fs::read(&parsed[0]).unwrap(), b"%PDF");
    if let Some(parent) = parsed[0].parent() {
        std::fs::remove_dir_all(parent).ok();
    }

    // Multi-file promise drags omit XDS and offer lazy text/uri-list only.
    let multi = DragItem::new()
        .promise_bytes("a.txt", || Ok(b"a".to_vec()))
        .promise_bytes("b.txt", || Ok(b"b".to_vec()));
    let x11_multi_offers = x11_offers_from_item(&multi);
    let x11_multi: Vec<&str> = x11_multi_offers.iter().map(|o| o.mime.as_str()).collect();
    assert_eq!(x11_multi, [MIME_URI_LIST]);

    // Explicit custom text/uri-list takes precedence over the built-in lazy offer.
    let overridden = DragItem::new()
        .data(MIME_URI_LIST, "sftp://host/file.pdf\r\n")
        .promise_bytes("file.pdf", || Ok(b"x".to_vec()));
    let wl_over = offers_from_item(&overridden);
    assert_eq!(wl_over.len(), 1);
    assert!(wl_over[0].lazy.is_none());
    assert_eq!(wl_over[0].bytes.as_ref(), b"sftp://host/file.pdf\r\n");

    // XDS destination URI validation.
    assert_eq!(
        parse_xds_destination(b"file:///tmp/out%20file.pdf"),
        Some(PathBuf::from("/tmp/out file.pdf")),
    );
    assert_eq!(
        parse_xds_destination(b"file://localhost/tmp/report.pdf\r\n"),
        Some(PathBuf::from("/tmp/report.pdf")),
    );
    for bad in [
        b"".as_slice(),
        b"file:///tmp/dir/",
        b"file://other-host/tmp/report.pdf",
        b"file:///tmp/../etc/passwd",
        b"https://example.com/report.pdf",
        b"file:///tmp/a.pdf\nfile:///tmp/b.pdf",
        b"file:///tmp/a.pdf?query=1",
        b"file:///tmp/a\0b.pdf",
    ] {
        assert_eq!(parse_xds_destination(bad), None, "expected None for {:?}", String::from_utf8_lossy(bad));
    }
}

#[test]
fn drag_image_el_renders_at_scale_matching_capture_el_and_notifies_on_image() {
    use std::sync::Mutex;
    use crate::{Env, Runtime, el::{el, row, text}};

    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<DragImage>();
    assert_send_sync::<DragItem>();

    fn pill() -> crate::El {
        row()
            .w(120.0)
            .h(24.0)
            .fill(Color { r: 0.1, g: 0.2, b: 0.4, a: 1.0 })
            .child(text("3 entries").color(Color::WHITE))
    }

    super::register_drag_out();
    let seen: Arc<Mutex<Vec<DragImage>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let mut rt = Runtime::new(
        sink,
        |_, _| {
            el().w_full().h_full().child(
                el().key("row").size(200.0, 32.0).drag_out(|sink: &Arc<Mutex<Vec<DragImage>>>| {
                    let sink = Arc::clone(sink);
                    Some(
                        DragItem::new()
                            .text("3 entries")
                            .image(DragImage::el(pill()).hotspot(12.0, 8.0))
                            .on_image(move |img| sink.lock().unwrap().push(img.clone())),
                    )
                }),
            )
        },
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.core_mut().set_os_drag(true);
    rt.frame(0.0);

    // Expected pixels from capture_el of the exact same tree at scale 2.
    let expected = rt.capture_el_pixels(pill(), (120.0, 24.0), 2.0).expect("capture_el");
    assert_eq!(expected.size(), (240, 48));

    // Press and move past DRAG_THRESHOLD: session starts immediately on the threshold move.
    rt.pointer_down(20.0, 16.0);
    rt.pointer_move(20.0 + DRAG_THRESHOLD + 2.0, 16.0);
    let mut start = rt.take_drag_out().expect("drag_out starts on threshold move");
    assert!(start.item.drag_image().is_some_and(DragImage::is_deferred));
    assert_eq!(start.item.drag_image().unwrap().png_data(), &[] as &[u8]);

    // CPU fallback path (no GPU).
    let clear = rt.core().clear_color();
    start::resolve_drag_item_image(&mut start.item, rt.core_mut(), start.bounds, 2.0, None);
    let snap = start::capture_and_notify(&start.item, clear, start.rect, None);
    assert!(snap.is_none(), "resolved DragImage::el must not capture a fallback snapshot");

    let delivered = seen.lock().unwrap();
    assert_eq!(delivered.len(), 1);
    let img = &delivered[0];
    assert!(!img.is_deferred());
    assert_eq!(img.points(), Some((120.0, 24.0)));
    assert_eq!(img.hotspot_point(), Some((12.0, 8.0)));
    let decoded = crate::tooling::test_png::load_from_memory(img.png_data()).expect("valid png");
    assert_eq!(decoded.dimensions(), (240, 48));
    assert_eq!(decoded.as_raw(), expected.rgba().as_slice());
    assert_eq!(rune_el::drag_image::pending_count_for_test(), 0);
}

#[test]
fn drag_image_el_supports_intrinsic_percent_explicit_size_and_clone() {
    use crate::{Env, Runtime, el::{el, row, text}};

    let mut rt = Runtime::new((), |_, _| el().w_full().h_full(), (800.0, 600.0), Env::new(false, 2.0));
    rt.frame(0.0);

    // Intrinsic pill shrinks to its content rather than filling the 800x600 window.
    let auto_img = DragImage::el(row().px(10.0).py(4.0).fill(Color::BLACK).child(text("3 entries").color(Color::WHITE)));
    let resolved = start::resolve_drag_image(&auto_img, rt.core_mut(), [0.0, 0.0, 200.0, 32.0], 2.0, None)
        .expect("intrinsic pill renders");
    let decoded = crate::tooling::test_png::load_from_memory(resolved.png_data()).expect("valid png");
    assert!(decoded.width() > 0 && decoded.width() < 800, "unexpected width {}", decoded.width());
    assert!(decoded.height() > 0 && decoded.height() < 200, "unexpected height {}", decoded.height());

    // Percentage root dimensions resolve against source bounds and over_element keeps top-left.
    let pct_img = DragImage::el(el().w_full().h_full().fill(Color::WHITE)).over_element();
    let pct_res = start::resolve_drag_image(&pct_img, rt.core_mut(), [10.0, 20.0, 80.0, 30.0], 2.0, None)
        .expect("percent root renders");
    let pct_dec = crate::tooling::test_png::load_from_memory(pct_res.png_data()).expect("valid png");
    assert_eq!(pct_dec.dimensions(), (160, 60));
    assert_eq!(pct_res.frame([10.0, 20.0, 80.0, 30.0], (25.0, 25.0), (80.0, 30.0)), [10.0, 20.0, 80.0, 30.0]);

    // Explicit .size(w, h) sets the layout box and renders crisply at scale; clones stay reusable.
    let sized = DragImage::el(el().w_full().h_full().fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })).size(50.0, 20.0);
    let sized_clone = sized.clone();
    let r1 = start::resolve_drag_image(&sized, rt.core_mut(), [0.0; 4], 2.0, None).expect("first clone");
    let r2 = start::resolve_drag_image(&sized_clone, rt.core_mut(), [0.0; 4], 2.0, None).expect("second clone");
    assert_eq!(r1.png_data(), r2.png_data());
    let s_dec = crate::tooling::test_png::load_from_memory(r1.png_data()).expect("valid png");
    assert_eq!(s_dec.dimensions(), (100, 40));
    drop((auto_img, pct_img, sized, sized_clone));
    assert_eq!(rune_el::drag_image::pending_count_for_test(), 0);
}

#[test]
fn drag_image_el_zero_size_falls_back_to_snapshot_and_gpu_path_renders() {
    use std::sync::Mutex;
    use crate::{Env, Runtime, el::el, render::{Gpu, Instance, KIND_RECT, NO_CLIP, Renderer}};

    super::register_drag_out();
    let mut rt = Runtime::new((), |_, _| el().w_full().h_full(), (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Without a GPU, a zero-sized El clears the deferred image and does not invoke on_image.
    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let mut zero_no_gpu = DragItem::new()
        .text("empty")
        .image(DragImage::el(el()))
        .on_image(move |img| sink.lock().unwrap().push(img.png_data().to_vec()));
    start::resolve_drag_item_image(&mut zero_no_gpu, rt.core_mut(), [0.0, 0.0, 8.0, 8.0], 2.0, None);
    assert!(zero_no_gpu.drag_image().is_none());
    assert!(start::capture_and_notify(&zero_no_gpu, [0.0; 4], [0.0, 0.0, 8.0, 8.0], None).is_none());
    assert!(seen.lock().unwrap().is_empty());

    // With a headless GPU, zero-sized El falls back to the element snapshot, and a non-zero El
    // renders synchronously on the GPU.
    let Some(gpu) = Gpu::test_headless() else { return };
    let mut renderer = Renderer::new(&gpu.device, rune_gpu::TextureFormat::Bgra8UnormSrgb);
    let inst = Instance {
        rect: [0.0, 0.0, 8.0, 8.0],
        radii: [0.0; 4],
        fill: Color::WHITE.premul(1.0),
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut atlas = crate::text::Atlas::new();
    renderer.prepare_ui(&gpu.device, &gpu.queue, &mut atlas, &[inst], (8, 8));

    let sink = Arc::clone(&seen);
    let mut zero_gpu = DragItem::new()
        .text("empty")
        .image(DragImage::el(el()))
        .on_image(move |img| sink.lock().unwrap().push(img.png_data().to_vec()));
    start::resolve_drag_item_image(&mut zero_gpu, rt.core_mut(), [0.0, 0.0, 8.0, 8.0], 1.0, Some((&gpu, &mut renderer)));
    assert!(zero_gpu.drag_image().is_none());
    let source = SnapshotSource { gpu: &gpu, renderer: &renderer, size: (8, 8), scale: 1.0 };
    let shot = start::capture_and_notify(&zero_gpu, [0.0; 4], [0.0, 0.0, 8.0, 8.0], Some(source))
        .expect("fallback snapshot");
    assert_eq!(*seen.lock().unwrap(), [shot.png_data().to_vec()]);

    let gpu_img = DragImage::el(el().size(40.0, 16.0).fill(Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 }));
    let resolved = start::resolve_drag_image(&gpu_img, rt.core_mut(), [0.0; 4], 2.0, Some((&gpu, &mut renderer)))
        .expect("GPU DragImage::el renders");
    let decoded = crate::tooling::test_png::load_from_memory(resolved.png_data()).expect("valid png");
    assert_eq!(decoded.dimensions(), (80, 32));
    assert_eq!(decoded.get_pixel(40, 16).0, [0, 255, 0, 255]);
}

#[test]
fn drag_image_el_releases_on_same_and_cross_thread_drop() {
    use crate::el::el;

    let before = rune_el::drag_image::pending_count_for_test();
    let local = DragImage::el(el().size(10.0, 10.0));
    assert_eq!(rune_el::drag_image::pending_count_for_test(), before + 1);
    drop(local);
    assert_eq!(rune_el::drag_image::pending_count_for_test(), before);

    let remote = DragImage::el(el().size(10.0, 10.0));
    assert_eq!(rune_el::drag_image::pending_count_for_test(), before + 1);
    std::thread::spawn(move || drop(remote)).join().expect("join drop thread");
    assert_eq!(rune_el::drag_image::pending_count_for_test(), before);
}

#[test]
fn on_drag_action_and_tx_set_drag_image_track_active_session_lifecycle() {
    use crate::{Env, Runtime, el::{el, row, text}};

    #[derive(Default)]
    struct App {
        actions: Vec<Option<DragOperation>>,
        ended: Vec<DragOutcome>,
    }

    let mut rt = Runtime::new(
        App::default(),
        |_, _| {
            el().w_full().h_full().child(
                el().key("row")
                    .size(160.0, 28.0)
                    .drag_out(|_: &App| Some(DragItem::new().text("3 entries").allow_move()))
                    .on_drag_action(|s: &mut App, op, tx| {
                        s.actions.push(op);
                        let label = match op {
                            Some(DragOperation::Move) => "Move 3",
                            Some(DragOperation::Copy) => "Copy 3",
                            _ => "3 entries",
                        };
                        let color = if op == Some(DragOperation::Move) {
                            Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }
                        } else {
                            Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 }
                        };
                        tx.set_drag_image(DragImage::el(
                            row().w(100.0).h(20.0).fill(color).child(text(label).color(Color::WHITE)),
                        ));
                    })
                    .on_drag_end(|s: &mut App, outcome, tx| {
                        s.ended.push(outcome);
                        // After the session ends, set_drag_image is ignored.
                        tx.set_drag_image(DragImage::rgba(2, 2, &[0; 16]).unwrap());
                    }),
            )
        },
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.core_mut().set_os_drag(true);
    rt.frame(0.0);

    // No active session: set_drag_image is a no-op.
    rt.update(|_, tx| tx.set_drag_image(DragImage::rgba(2, 2, &[0; 16]).unwrap()));
    rt.frame(0.0);
    assert!(rt.take_drag_image_request().is_none());

    // Start the drag session.
    rt.pointer_down(20.0, 14.0);
    rt.pointer_move(20.0 + DRAG_THRESHOLD + 2.0, 14.0);
    let start = rt.take_drag_out().expect("drag_out started");
    let path = start.path.clone();
    rt.frame(0.0);

    // Target chooses Move -> callback runs and queues a red DragImage::el.
    rt.drag_action_sink().borrow_mut().push((path.clone(), Some(DragOperation::Move)));
    assert!(rt.drag_ends_pending());
    rt.frame(0.0);
    assert_eq!(rt.state.actions, [Some(DragOperation::Move)]);
    let (img_move, bounds) = rt.take_drag_image_request().expect("Move queued set_drag_image");
    assert_eq!(bounds, start.bounds);
    let res_move = start::resolve_drag_image(&img_move, rt.core_mut(), bounds, 2.0, None)
        .expect("resolved Move DragImage::el");
    let dec_move = crate::tooling::test_png::load_from_memory(res_move.png_data()).expect("png");
    assert_eq!(dec_move.dimensions(), (200, 40));
    assert_eq!(dec_move.get_pixel(190, 20).0, [255, 0, 0, 255]);

    // Target changes to Copy -> callback runs and queues a blue DragImage::el.
    rt.drag_action_sink().borrow_mut().push((path.clone(), Some(DragOperation::Copy)));
    rt.frame(0.0);
    assert_eq!(rt.state.actions, [Some(DragOperation::Move), Some(DragOperation::Copy)]);
    let (img_copy, bounds) = rt.take_drag_image_request().expect("Copy queued set_drag_image");
    let res_copy = start::resolve_drag_image(&img_copy, rt.core_mut(), bounds, 2.0, None)
        .expect("resolved Copy DragImage::el");
    let dec_copy = crate::tooling::test_png::load_from_memory(res_copy.png_data()).expect("png");
    assert_eq!(dec_copy.get_pixel(190, 20).0, [0, 0, 255, 255]);

    // Session ends -> on_drag_end runs, and set_drag_image during/after end does nothing.
    rt.drag_end_sink().borrow_mut().push((path, DragOutcome::Copied));
    rt.frame(0.0);
    assert_eq!(rt.state.ended, [DragOutcome::Copied]);
    assert!(rt.take_drag_image_request().is_none());

    rt.update(|_, tx| tx.set_drag_image(DragImage::rgba(2, 2, &[0; 16]).unwrap()));
    rt.frame(0.0);
    assert!(rt.take_drag_image_request().is_none());
}

#[test]
fn take_resolved_drag_image_drains_action_and_async_updates_without_source_events() {
    use crate::{Env, Runtime, el::{el, row, text}};

    let mut rt = Runtime::new(
        (),
        |_, _| {
            el().w_full().h_full().child(
                el().key("item")
                    .size(120.0, 24.0)
                    .drag_out(|_: &()| Some(DragItem::new().text("delta.txt").allow_move()))
                    .on_drag_action(|_: &mut (), op, tx| match op {
                        Some(DragOperation::Move) => {
                            tx.set_drag_image(DragImage::el(
                                row()
                                    .w(80.0)
                                    .h(16.0)
                                    .fill(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 })
                                    .child(text("Move").color(Color::WHITE)),
                            ));
                        }
                        Some(DragOperation::Copy) => {
                            let green = [0u8, 255, 0, 255].repeat(4);
                            tx.set_drag_image(DragImage::rgba(2, 2, &green).unwrap());
                        }
                        _ => {}
                    }),
            )
        },
        (320.0, 240.0),
        Env::new(true, 2.0),
    );
    rt.core_mut().set_os_drag(true);
    rt.frame(0.0);

    // Arm drag_out and queue a replacement before the host calls take_drag_out:
    // take_resolved_drag_image must leave it queued until the OS session starts.
    rt.pointer_down(16.0, 12.0);
    rt.pointer_move(16.0 + DRAG_THRESHOLD + 2.0, 12.0);
    let yellow = [255u8, 255, 0, 255].repeat(4);
    rt.update(|_, tx| tx.set_drag_image(DragImage::rgba(2, 2, &yellow).unwrap()));
    assert!(start::take_resolved_drag_image(rt.core_mut(), 2.0, None).is_none());
    let start = rt.take_drag_out().expect("drag_out started");
    let path = start.path.clone();
    let initial = start::take_resolved_drag_image(rt.core_mut(), 2.0, None)
        .expect("queued image released once drag_out is taken");
    let dec_initial = crate::tooling::test_png::load_from_memory(initial.png_data()).expect("png");
    assert_eq!(dec_initial.get_pixel(0, 0).0, [255, 255, 0, 255]);
    rt.frame(0.0);

    // Peer selects Move while the source window receives no pointer or key events.
    rt.drag_action_sink().borrow_mut().push((path.clone(), Some(DragOperation::Move)));
    rt.frame(0.0);
    let moved = start::take_resolved_drag_image(rt.core_mut(), 2.0, None)
        .expect("Move DragImage::el resolved immediately after frame");
    assert!(!moved.is_deferred());
    let dec_move = crate::tooling::test_png::load_from_memory(moved.png_data()).expect("png");
    assert_eq!(dec_move.dimensions(), (160, 32));
    assert_eq!(dec_move.get_pixel(150, 16).0, [255, 0, 0, 255]);
    assert!(start::take_resolved_drag_image(rt.core_mut(), 2.0, None).is_none());

    // Peer selects Copy while the source window is covered/stalled (covered_wake, no input).
    rt.drag_action_sink().borrow_mut().push((path.clone(), Some(DragOperation::Copy)));
    rt.covered_wake();
    let copied = start::take_resolved_drag_image(rt.core_mut(), 2.0, None)
        .expect("Copy raw DragImage resolved immediately after covered_wake");
    let dec_copy = crate::tooling::test_png::load_from_memory(copied.png_data()).expect("png");
    assert_eq!(dec_copy.dimensions(), (2, 2));
    assert_eq!(dec_copy.get_pixel(0, 0).0, [0, 255, 0, 255]);

    // Async update (AppHandle::update) queues a raw DragImage without a frame or input event.
    let blue = [0u8, 0, 255, 255].repeat(4);
    rt.update(|_, tx| tx.set_drag_image(DragImage::rgba(2, 2, &blue).unwrap()));
    let async_img = start::take_resolved_drag_image(rt.core_mut(), 2.0, None)
        .expect("async set_drag_image resolved immediately");
    let dec_async = crate::tooling::test_png::load_from_memory(async_img.png_data()).expect("png");
    assert_eq!(dec_async.get_pixel(0, 0).0, [0, 0, 255, 255]);

    // Cleanly finish the session.
    rt.drag_end_sink().borrow_mut().push((path, DragOutcome::Copied));
    rt.frame(0.0);
    assert!(start::take_resolved_drag_image(rt.core_mut(), 2.0, None).is_none());
}

#[test]
fn host_flushes_pending_drag_image_after_frame_shell_and_turn() {
    let host_src = |rel: &str| {
        std::fs::read_to_string(format!("{}/../rune-host/src/{rel}", env!("CARGO_MANIFEST_DIR")))
            .unwrap_or_else(|e| panic!("read rune-host/src/{rel}: {e}"))
    };

    let draw_rs = host_src("window/host/draw.rs");
    let draw_with = draw_rs
        .split("fn draw_with(")
        .nth(1)
        .and_then(|s| s.split("fn draw_inner(").next())
        .expect("Host::draw_with");
    assert_eq!(
        draw_with.matches("guard.host.apply_pending_drag_image();").count(),
        2,
        "both macOS and non-macOS draw_with branches must flush pending drag images after draw_inner",
    );

    let lifecycle_rs = host_src("window/host/lifecycle.rs");
    let shell_fn = lifecycle_rs
        .split("pub fn shell_with_native_dialogs(")
        .nth(1)
        .and_then(|s| s.split("pub fn set_cover(").next())
        .expect("Host::shell_with_native_dialogs");
    assert!(
        shell_fn.contains("self.apply_pending_drag_image();"),
        "shell_with_native_dialogs must flush pending drag images for async/covered/hidden updates",
    );

    let turn_rs = host_src("window/host/any_host/turn.rs");
    let about_to_wait = turn_rs
        .split("pub fn about_to_wait_in_turn(")
        .nth(1)
        .expect("Host::about_to_wait_in_turn");
    let hidden_pos = about_to_wait.find("self.hidden_input(event_loop);").expect("hidden_input");
    let apply_pos = about_to_wait.find("self.apply_pending_drag_image();").expect("apply_pending_drag_image");
    assert!(apply_pos > hidden_pos, "about_to_wait_in_turn must flush pending drag images after hidden_input");

    let paint_rs = host_src("window/host/events/paint.rs");
    assert_eq!(
        paint_rs.matches("!rt.drag_ends_pending()").count(),
        2,
        "macOS and Windows satisfied-paint skips must not drop pending drag actions or ends",
    );

    let overlay_rs = host_src("overlay/input/native.rs");
    let begin = overlay_rs
        .split("pub fn begin_drag_out(")
        .nth(1)
        .and_then(|s| s.split("fn apply_pending_drag_image(").next())
        .expect("overlay begin_drag_out");
    assert_eq!(
        begin.matches("self.apply_pending_drag_image(rt);").count(),
        3,
        "overlay begin_drag_out must flush pending drag images on no-start, layer-shell, and window paths",
    );

    let wl_wire = host_src("platform/wayland/drop/wire.rs");
    let wl_set = wl_wire
        .split("pub fn set_drag_image(")
        .nth(1)
        .and_then(|s| s.split("pub fn has_active_drag(").next())
        .expect("wayland set_drag_image");
    assert!(
        wl_set.contains("c.flush_queue()"),
        "wayland set_drag_image must flush via flush_queue so WouldBlock keeps needs_flush set",
    );
}
