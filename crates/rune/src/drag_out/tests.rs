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
        let rgba = ::image::load_from_memory_with_format(shot.png_data(), ::image::ImageFormat::Png).expect("valid png").into_rgba8();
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
    let decoded = ::image::load_from_memory_with_format(&log[1], ::image::ImageFormat::Png).expect("valid snapshot png").into_rgba8();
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
