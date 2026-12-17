use super::*;
use crate::{Cursor, Cx, El, Env, Runtime, el};

/// A `w`×`h` px PNG, opaque red with a transparent left column.
fn png(w: u32, h: u32) -> &'static [u8] {
    let out = crate::tooling::test_png::RgbaImage::from_fn(w, h, |x, _| {
        if x == 0 { [0, 0, 255, 0] } else { [255, 0, 0, 255] }
    })
    .to_png()
    .unwrap();
    Box::leak(out.into_boxed_slice())
}

#[test]
fn an_element_resolves_to_its_image_cursor_and_its_children_inherit_it() {
    static PENCIL: std::sync::LazyLock<CursorImage> = std::sync::LazyLock::new(|| CursorImage::png(png(64, 64), [2.0, 30.0]));
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(200.0, 200.0)
            .child(el().key("canvas").size(200.0, 100.0).cursor(Cursor::Image(*PENCIL)).on_press(|_: &mut ()| {})
                .child(el().key("swatch").size(40.0, 40.0)))
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 50.0);
    assert_eq!(rt.cursor(), Cursor::Image(*PENCIL));
    rt.pointer_move(20.0, 20.0);
    assert_eq!(rt.cursor(), Cursor::Image(*PENCIL), "inherited");
    rt.pointer_down(100.0, 50.0);
    rt.pointer_move(100.0, 150.0);
    assert_eq!(rt.cursor(), Cursor::Image(*PENCIL), "a held press keeps it");
    rt.pointer_up(100.0, 150.0);
    assert_eq!(rt.cursor(), Cursor::Default);
}

#[test]
fn images_are_equal_by_bytes_and_hot_spot() {
    static A: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    static B: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 8];
    static C: [u8; 8] = [1, 2, 3, 4, 5, 6, 7, 9];
    let a = CursorImage::png(&A, [1.0, 2.0]);
    assert_eq!(a, CursorImage::png(&A, [1.0, 2.0]));
    assert_eq!(Cursor::Image(a), Cursor::Image(CursorImage::png(&A, [1.0, 2.0])));
    assert_eq!(a, CursorImage::png(&B, [1.0, 2.0]), "the same bytes elsewhere (a const copied at each use)");
    assert_ne!(a, CursorImage::png(&C, [1.0, 2.0]));
    assert_ne!(a, CursorImage::png(&A[..7], [1.0, 2.0]));
    assert_ne!(a, CursorImage::png(&A, [1.0, 2.5]), "another hot spot is another cursor");
    use std::hash::BuildHasher;
    let state = std::hash::RandomState::new();
    assert_eq!(state.hash_one(a), state.hash_one(CursorImage::png(&B, [1.0, 2.0])));
    assert_eq!(format!("{a:?}"), "CursorImage { png_bytes: 8, hot: [1.0, 2.0] }");
}

#[cfg(feature = "png")]
#[test]
fn the_cache_decodes_each_image_once_per_scale() {
    let bytes = png(32, 32);
    let image = CursorImage::png(bytes, [4.0, 4.0]);
    let mut cache = ImageCursors::<u32>::new();
    let mut made = 0;
    for _ in 0..3 {
        assert_eq!(cache.get(image, 2.0, |d| { made += 1; Ok(d.width) }), Some(32));
    }
    assert_eq!((cache.decodes, made), (1, 1), "hit, not decoded again");
    let copy: &'static [u8] = Box::leak(bytes.to_vec().into_boxed_slice());
    assert_eq!(cache.get(CursorImage::png(copy, [4.0, 4.0]), 2.0, |_| Ok(0)), Some(32), "a copy of the bytes hits too");
    assert_eq!(cache.decodes, 1);
    assert_eq!(cache.get(image, 1.0, |d| Ok(d.width)), Some(16), "another display's scale is another cursor");
    assert_eq!(cache.decodes, 2);
    assert_eq!(cache.cached(image, 2.0), Some(Some(32)));
}

#[cfg(feature = "png")]
#[test]
fn the_cache_is_bounded_and_keeps_the_newest() {
    let mut cache = ImageCursors::<usize>::new();
    let bytes = png(8, 8);
    for i in 0..MAX_ENTRIES + 5 {
        cache.get(CursorImage::png(bytes, [i as f32, 0.0]), 2.0, |_| Ok(i));
    }
    assert_eq!(cache.entries.len(), MAX_ENTRIES);
    assert_eq!(cache.cached(CursorImage::png(bytes, [0.0, 0.0]), 2.0), None, "the oldest went");
    let last = MAX_ENTRIES + 4;
    assert_eq!(cache.cached(CursorImage::png(bytes, [last as f32, 0.0]), 2.0), Some(Some(last)));
    assert!(cache.bytes <= MAX_BYTES);
}

#[cfg(feature = "png")]
#[test]
fn the_hot_spot_is_clamped_into_the_image() {
    let bytes = png(32, 20);
    let hot = |p: [f32; 2], scale| decode(CursorImage::png(bytes, p), scale).unwrap().hot;
    assert_eq!(hot([3.5, 2.0], 2.0), [7, 4], "points at 2x");
    assert_eq!(hot([3.5, 2.0], 1.0), [3, 2], "and at 1x");
    assert_eq!(hot([100.0, -5.0], 2.0), [31, 0]);
    assert_eq!(hot([f32::NAN, f32::INFINITY], 2.0), [0, 19]);
    assert_eq!(hot([16.0, 10.0], 1.0), [15, 9], "the far edge is just outside a 16×10 px image");
}

#[cfg(feature = "png")]
#[test]
fn decoding_scales_to_the_display_and_keeps_edges_clean() {
    let d = decode(CursorImage::png(png(32, 20), [0.0, 0.0]), 1.0).unwrap();
    assert_eq!((d.width, d.height, d.rgba.len()), (16, 10, 16 * 10 * 4));
    let edge = &d.rgba[..4];
    assert_eq!(edge[2], 0, "no blue from the transparent column bleeds in: {edge:?}");
    let d = decode(CursorImage::png(png(32, 20), [0.0, 0.0]), 3.0).unwrap();
    assert_eq!((d.width, d.height), (48, 30));
}

#[test]
fn a_bad_png_falls_back_to_the_arrow_once() {
    static NOT_PNG: &[u8] = b"not a png";
    let image = CursorImage::png(NOT_PNG, [0.0, 0.0]);
    let mut cache = ImageCursors::<()>::new();
    let mut made = false;
    assert_eq!(cache.get(image, 2.0, |_| { made = true; Ok(()) }), None);
    assert!(!made);
    assert_eq!(cache.get(image, 2.0, |_| Ok(())), None);
    assert_eq!(cache.decodes, 1, "remembered, so decoded and logged once");
    assert_eq!(cache.cached(image, 2.0), Some(None));
    assert!(decode(CursorImage::png(png(300, 8), [0.0, 0.0]), 2.0).is_err(), "too big");
    let refused = CursorImage::png(png(8, 8), [0.0, 0.0]);
    assert_eq!(cache.get(refused, 2.0, |_| Err::<(), _>("the OS refused it".into())), None);
}

#[test]
fn web_css_names_the_png_at_2x_with_the_hot_spot_in_points() {
    let css = |bytes, hot| super::css(CursorImage::png(bytes, hot), "blob:x");
    assert_eq!(css(png(64, 40), [2.0, 30.0]).unwrap(), r#"image-set(url("blob:x") 2x) 2 19, auto"#, "clamped into the 20 pt height");
    assert_eq!(css(png(64, 40), [3.7, f32::NAN]).unwrap(), r#"image-set(url("blob:x") 2x) 3 0, auto"#);
    assert_eq!(css(png(5, 5), [9.0, 9.0]).unwrap(), r#"image-set(url("blob:x") 2x) 2 2, auto"#, "an odd side rounds up");
    assert!(css(png(300, 8), [0.0, 0.0]).is_err(), "too big");
    assert!(css(&b"not a png at all, just some text"[..], [0.0, 0.0]).is_err());
    assert!(css(&png(8, 8)[..20], [0.0, 0.0]).is_err(), "cut short");
}

/// The NSCursor `Cursor::Image` sets: its image is sized in points with the PNG's pixels as
/// its bitmap, and its hot spot is in points.
#[cfg(not(feature = "png"))]
#[test]
fn decode_reports_missing_png_feature() {
    let err = decode(CursorImage::png(png(32, 32), [0.0, 0.0]), 2.0)
        .err()
        .expect("cursor decode should fail without `png`");
    assert!(err.contains("`png`"), "unexpected error: {err}");
}

#[cfg(all(target_os = "macos", feature = "png"))]
#[test]
#[allow(unsafe_code)]
fn a_macos_image_cursor_is_sized_in_points() {
    use rune_objc::app_kit::{NSImage, NSImageRep};
    use rune_objc::foundation::NSArray;
    use rune_objc::{NSPoint, Retained, msg_send};

    let d = decode(CursorImage::png(png(64, 40), [2.0, 30.0]), SOURCE_SCALE).unwrap();
    let cursor = crate::platform::macos::cursor::ns_cursor(&d).unwrap();
    // SAFETY: `cursor` is a live `NSCursor`; `image` and `hotSpot` are standard getters.
    let (image_raw, hot): (*mut NSImage, NSPoint) =
        unsafe { (msg_send![&*cursor, image], msg_send![&*cursor, hotSpot]) };
    // SAFETY: retains the `+0` `NSImage *` returned by `-[NSCursor image]`.
    let image = unsafe { Retained::retain_raw(image_raw) }.expect("NSCursor image");
    let size = image.size();
    // SAFETY: `image` is a live `NSImage`; `representations` returns a `+0` `NSArray *`.
    let reps_raw: *mut NSArray = unsafe { msg_send![&*image, representations] };
    // SAFETY: retains the `+0` `NSArray *` returned by `-[NSImage representations]`.
    let reps = unsafe { Retained::retain_raw(reps_raw) }.expect("NSImage representations");
    let rep_obj = reps.object_at_index(0).unwrap();
    // SAFETY: `-[NSImage representations]` holds `NSImageRep` instances.
    let rep = unsafe { rep_obj.cast::<NSImageRep>() };
    let pixels = (rep.pixels_wide(), rep.pixels_high());
    println!("NSCursor image {}×{} pt, bitmap {}×{} px, hot spot ({}, {}) pt", size.width, size.height, pixels.0, pixels.1, hot.x, hot.y);
    assert_eq!((size.width, size.height), (32.0, 20.0), "points, not pixels");
    assert_eq!(pixels, (64, 40), "the 2x pixels stay");
    assert_eq!((hot.x, hot.y), (2.0, 19.5), "the hot spot in points, clamped into the 20 pt height");
}

/// AppKit resolves all bidirectional, diagonal, one-way resize, alias, and copy cursors
/// without modifying the live desktop cursor (never calls `-[NSCursor set]`).
#[cfg(target_os = "macos")]
#[test]
fn macos_resize_cursors_resolve_distinct_nscursors() {
    crate::testing::on_main();
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_resize_cursors_resolve_distinct_nscursors_on_main(_mtm: crate::testing::MainThreadMarker) {
    // SAFETY: `crate::testing::on_main` invokes this body on the AppKit main thread.
    let _app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
    let kinds = [
        Cursor::ResizeEw, Cursor::ResizeNs, Cursor::ResizeNwse, Cursor::ResizeNesw,
        Cursor::ResizeN, Cursor::ResizeE, Cursor::ResizeS, Cursor::ResizeW,
        Cursor::Alias, Cursor::Copy,
    ];
    let resolved: Vec<_> = kinds
        .iter()
        .map(|&cursor| {
            (cursor, crate::platform::macos::cursor::resolve_ns_cursor(cursor)
                .unwrap_or_else(|| panic!("{cursor:?} must resolve an NSCursor")))
        })
        .collect();
    for (i, (a_kind, a)) in resolved.iter().enumerate() {
        for (b_kind, b) in &resolved[i + 1..] {
            assert!(!a.is_equal(Some(b.as_any_object())), "{a_kind:?} and {b_kind:?} must resolve to distinct NSCursors");
        }
    }
}

/// Chromium's Windows pictures for the shapes Windows has no system cursor for: each decodes at
/// its own size, draws something, and keeps its hot spot; every other shape stays the system's.
#[test]
fn the_windows_pictures_decode_with_their_hot_spots() {
    let pictures = [
        (Cursor::Alias, [7, 4]), (Cursor::Copy, [7, 4]),
        (Cursor::Cell, [7, 7]), (Cursor::Grab, [13, 13]), (Cursor::Grabbing, [13, 13]),
        (Cursor::ZoomIn, [6, 6]), (Cursor::ZoomOut, [6, 6]),
    ];
    for (cursor, hot) in pictures {
        let image = crate::cursor::windows_image(cursor).unwrap_or_else(|| panic!("{cursor:?} has a picture"));
        // At one pixel a point the doubled bitmap is Chromium's own 32 px one.
        let d = decode(image, 1.0).unwrap_or_else(|e| panic!("{cursor:?}: {e}"));
        assert_eq!((d.width, d.height, d.hot), (32, 32, hot), "{cursor:?}");
        assert!(d.rgba.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "{cursor:?} draws something");
        assert!(d.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0 || p[3] == 255), "{cursor:?} keeps its 1-bit edges");
    }
    for cursor in [
        Cursor::Default, Cursor::Pointer, Cursor::Text, Cursor::ResizeColumn, Cursor::ResizeRow,
        Cursor::ResizeN, Cursor::ResizeE, Cursor::ResizeS, Cursor::ResizeW,
        Cursor::NotAllowed, Cursor::Move, Cursor::AllScroll, Cursor::Progress, Cursor::Wait,
    ] {
        assert!(crate::cursor::windows_image(cursor).is_none(), "{cursor:?} is the system's");
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_column_and_row_resize_cursors_resolve_distinct_nscursors() {
    crate::testing::on_main();
}

/// `+[NSCursor arrowCursor]` returns `nil` on macOS until `NSApplication.sharedApplication` is
/// initialized on the main thread; `on_main` runs this body there.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_column_and_row_resize_cursors_resolve_distinct_nscursors_on_main(
    _mtm: crate::testing::MainThreadMarker,
) {
    // SAFETY: `crate::testing::on_main` invokes this body on the AppKit main thread.
    let _app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
    let kinds = [Cursor::Default, Cursor::ResizeColumn, Cursor::ResizeRow];
    let resolved: Vec<_> = kinds
        .iter()
        .map(|&cursor| {
            (cursor, crate::platform::macos::cursor::resolve_ns_cursor(cursor)
                .unwrap_or_else(|| panic!("{cursor:?} must resolve an NSCursor")))
        })
        .collect();
    for (i, (a_kind, a)) in resolved.iter().enumerate() {
        for (b_kind, b) in &resolved[i + 1..] {
            assert!(!a.is_equal(Some(b.as_any_object())), "{a_kind:?} and {b_kind:?} must resolve to distinct NSCursors");
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn macos_wait_and_all_scroll_cursors_resolve_nscursors() {
    crate::testing::on_main();
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_wait_and_all_scroll_cursors_resolve_nscursors_on_main(_mtm: crate::testing::MainThreadMarker) {
    // SAFETY: `crate::testing::on_main` invokes this body on the AppKit main thread.
    let _app = unsafe { rune_objc::app_kit::NSApplication::shared_application() };
    for cursor in [Cursor::Wait, Cursor::AllScroll] {
        assert!(
            crate::platform::macos::cursor::resolve_ns_cursor(cursor).is_some(),
            "{cursor:?} must resolve an NSCursor",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pure_rust_cursor_nearest_preserves_crisp_pixels_across_scales() {
    // 2x2 pixel-art checkerboard doubled to 4x4: downscaling to 2x2 must recover exact 1-bit edges.
    let mut src = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            let p = if ((x / 2) + (y / 2)).is_multiple_of(2) {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 0]
            };
            src.extend_from_slice(&p);
        }
    }
    let down = resize_nearest(&src, 4, 4, 2, 2);
    assert_eq!(
        down,
        [255, 0, 0, 255, 0, 0, 255, 0, 0, 0, 255, 0, 255, 0, 0, 255],
    );
    let up = resize_nearest(&down, 2, 2, 4, 4);
    assert_eq!(up, src);
    assert_eq!(resize_nearest(&down, 2, 2, 2, 2), down);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn pure_rust_cursor_triangle_matches_image_crate_and_prevents_transparent_bleed() {
    // Solid opaque and transparent colors stay exact; translucent colors stay within 1 LSB of u8 premul round-trip.
    for (color, tol) in [([40u8, 120, 220, 255], 0u8), ([200, 80, 30, 128], 1), ([0, 0, 0, 0], 0)] {
        for ((sw, sh), (dw, dh)) in [((32, 20), (16, 10)), ((16, 10), (48, 30)), ((33, 17), (24, 13)), ((1, 1), (4, 4))] {
            let src = color.repeat((sw * sh) as usize);
            let got = resample_triangle_premul(&src, sw, sh, dw, dh);
            let want = if color[3] == 0 { [0, 0, 0, 0] } else { color };
            assert!(
                got.as_chunks::<4>()
                    .0
                    .iter()
                    .all(|&p| p[3] == want[3] && (0..3).all(|c| p[c].abs_diff(want[c]) <= tol)),
                "solid {color:?} {sw}x{sh}->{dw}x{dh} drifted",
            );
        }
    }

    // Transparent blue neighbor must never bleed blue into opaque red across upscale or downscale.
    for ((sw, sh), (dw, dh)) in [((32, 20), (16, 10)), ((16, 10), (48, 30)), ((16, 16), (24, 24))] {
        let mut src = Vec::with_capacity((sw * sh * 4) as usize);
        for _y in 0..sh {
            for x in 0..sw {
                let p = if x < sw / 2 { [0, 0, 255, 0] } else { [255, 0, 0, 255] };
                src.extend_from_slice(&p);
            }
        }
        let got = resample_triangle_premul(&src, sw, sh, dw, dh);
        for p in got.as_chunks::<4>().0 {
            if p[3] == 0 {
                assert_eq!(*p, [0, 0, 0, 0], "{sw}x{sh}->{dw}x{dh}: clear pixel leaked {p:?}");
            } else {
                assert_eq!([p[0], p[1], p[2]], [255, 0, 0], "{sw}x{sh}->{dw}x{dh}: color bleed {p:?}");
            }
        }
    }

    // Parity against a direct f64 2D triangle (tent) filter on a synthetic cursor (support
    // radius `max(src / dst, 1.0)`, matching `FilterType::Triangle`).
    let (sw, sh) = (32u32, 20u32);
    let mut raw = Vec::with_capacity((sw * sh * 4) as usize);
    for y in 0..sh {
        for x in 0..sw {
            let a = if x < 4 { 0 } else if x < 12 { 128 } else { 255 };
            raw.extend_from_slice(&[(x * 8) as u8, (y * 12) as u8, ((x + y) * 5) as u8, a]);
        }
    }
    let premul_ref: Vec<[u8; 4]> = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = u32::from(p[3]);
            [
                ((u32::from(p[0]) * a + 127) / 255) as u8,
                ((u32::from(p[1]) * a + 127) / 255) as u8,
                ((u32::from(p[2]) * a + 127) / 255) as u8,
                p[3],
            ]
        })
        .collect();
    for (dw, dh) in [(16u32, 10u32), (24, 15), (48, 30)] {
        let got = resample_triangle_premul(&raw, sw, sh, dw, dh);
        let (rx, ry) = (f64::from(sw) / f64::from(dw), f64::from(sh) / f64::from(dh));
        let (sx_r, sy_r) = (rx.max(1.0), ry.max(1.0));
        let (mut worst_pm, mut worst_opaque) = (0u8, 0u8);
        for dy in 0..dh {
            let cy = (f64::from(dy) + 0.5) * ry - 0.5;
            let y0 = (cy - sy_r).floor().max(0.0) as u32;
            let y1 = (cy + sy_r).ceil().min(f64::from(sh - 1)) as u32;
            for dx in 0..dw {
                let cx = (f64::from(dx) + 0.5) * rx - 0.5;
                let x0 = (cx - sx_r).floor().max(0.0) as u32;
                let x1 = (cx + sx_r).ceil().min(f64::from(sw - 1)) as u32;
                let (mut acc, mut wsum) = ([0.0f64; 4], 0.0f64);
                for sy in y0..=y1 {
                    let wy = (1.0 - (f64::from(sy) - cy).abs() / sy_r).max(0.0);
                    if wy == 0.0 { continue; }
                    for sx in x0..=x1 {
                        let wx = (1.0 - (f64::from(sx) - cx).abs() / sx_r).max(0.0);
                        let w = wx * wy;
                        if w == 0.0 { continue; }
                        let p = premul_ref[(sy * sw + sx) as usize];
                        for c in 0..4 { acc[c] += f64::from(p[c]) * w; }
                        wsum += w;
                    }
                }
                let off = ((dy * dw + dx) * 4) as usize;
                let gp = [got[off], got[off + 1], got[off + 2], got[off + 3]];
                let ga = u32::from(gp[3]);
                if ga == 0 {
                    assert_eq!(gp, [0, 0, 0, 0], "{sw}x{sh}->{dw}x{dh} ({dx},{dy}): zero alpha must clear RGB");
                }
                let gpm = [
                    ((u32::from(gp[0]) * ga + 127) / 255) as u8,
                    ((u32::from(gp[1]) * ga + 127) / 255) as u8,
                    ((u32::from(gp[2]) * ga + 127) / 255) as u8,
                    gp[3],
                ];
                for c in 0..4 {
                    let ri = (acc[c] / wsum).clamp(0.0, 255.0).round() as u8;
                    worst_pm = worst_pm.max(gpm[c].abs_diff(ri));
                    if ga == 255 && c < 3 { worst_opaque = worst_opaque.max(gp[c].abs_diff(ri)); }
                }
            }
        }
        assert!(worst_pm <= 1, "{sw}x{sh}->{dw}x{dh}: worst premultiplied diff {worst_pm} vs 2D triangle reference");
        assert!(worst_opaque <= 1, "{sw}x{sh}->{dw}x{dh}: worst opaque diff {worst_opaque} vs 2D triangle reference");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rejected_cursor_image_emits_image_cursor_rejected_diagnostic() {
    use std::sync::{Arc, Mutex};
    use crate::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};

    let tid = std::thread::current().id();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let _guard = tap_diagnostics(move |diag| {
        if std::thread::current().id() == tid {
            crate::sync::lock_unpoisoned(&sink).push(diag.clone());
        }
    });

    super::refused(42, "not a valid PNG");

    let list = crate::sync::lock_unpoisoned(&seen);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].subsystem(), DiagnosticSubsystem::Image);
    assert_eq!(list[0].severity(), DiagnosticSeverity::Degraded);
    assert_eq!(list[0].code(), DiagnosticCode::ImageCursorRejected);
    assert_eq!(list[0].window(), None);
    assert!(list[0].message().contains("not a valid PNG"));
}

static GLOBAL_POOL_TEST_LOCK: crate::sync::RwLock<()> = crate::sync::RwLock::new(());

fn rgba_solid(w: u32, h: u32, color: [u8; 4]) -> Vec<u8> {
    color.repeat((w * h) as usize)
}

fn rgba_tagged(w: u32, h: u32, tag: u32) -> Vec<u8> {
    let mut buf = vec![255u8; (w * h * 4) as usize];
    let bytes = tag.to_le_bytes();
    buf[..4].copy_from_slice(&bytes);
    buf
}

#[test]
fn cursor_image_and_cursor_stay_copy_and_within_32_bytes() {
    fn assert_copy<T: Copy>() {}
    assert_copy::<CursorImage>();
    assert_copy::<Cursor>();
    assert_copy::<Option<Cursor>>();
    assert!(std::mem::size_of::<CursorImage>() <= 32);
    assert!(std::mem::size_of::<Cursor>() <= 32);
    assert!(std::mem::size_of::<Option<Cursor>>() <= 32);
}

#[test]
fn rgba_rejects_invalid_dimensions_length_and_scale() {
    let _guard = GLOBAL_POOL_TEST_LOCK.read();
    let valid_4 = vec![255u8; 4];
    // Dimensions outside 1..=256.
    assert!(CursorImage::rgba(0, 8, &[], [0, 0], 1.0).is_none());
    assert!(CursorImage::rgba(8, 0, &[], [0, 0], 1.0).is_none());
    assert!(CursorImage::rgba(257, 1, &vec![0u8; 257 * 4], [0, 0], 1.0).is_none());
    assert!(CursorImage::rgba(1, 257, &vec![0u8; 257 * 4], [0, 0], 1.0).is_none());
    // Buffer length mismatch.
    assert!(CursorImage::rgba(2, 2, &[0u8; 15], [0, 0], 1.0).is_none());
    assert!(CursorImage::rgba(2, 2, &[0u8; 17], [0, 0], 1.0).is_none());
    assert!(CursorImage::rgba(1, 1, &[], [0, 0], 1.0).is_none());
    // Non-finite or non-positive scale.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0, -1.0, -0.01] {
        assert!(CursorImage::rgba(1, 1, &valid_4, [0, 0], bad).is_none(), "scale {bad}");
    }
    // Boundary dimensions succeed.
    assert!(CursorImage::rgba(1, 1, &valid_4, [0, 0], 1.0).is_some());
    let max_buf = vec![255u8; 256 * 256 * 4];
    assert!(CursorImage::rgba(256, 256, &max_buf, [255, 255], 2.0).is_some());
}

#[test]
fn rgba_copy_eq_hash_stability_and_blake3_deduplication() {
    use std::hash::BuildHasher;
    let _guard = GLOBAL_POOL_TEST_LOCK.read();

    let buf_a = rgba_tagged(4, 2, 0x1122_3344);
    let buf_b = buf_a.clone();
    let buf_c = rgba_tagged(4, 2, 0x5566_7788);

    let a = CursorImage::rgba(4, 2, &buf_a, [1, 1], 2.0).unwrap();
    let b = CursorImage::rgba(4, 2, &buf_b, [1, 1], 2.0).unwrap();
    let copied = a;
    assert_eq!(a, copied);
    assert_eq!(a, b, "identical pixels deduplicate to equal handles");
    assert_eq!(Cursor::Image(a), Cursor::Image(b));

    let id_of = |img: CursorImage| match img.source() {
        CursorSource::Rgba { id, .. } => id,
        CursorSource::Png { .. } => panic!("expected Rgba"),
    };
    assert_eq!(id_of(a), id_of(b), "identical RGBA content reuses pool id");

    // Same raw byte slice with different dimensions (4x2 vs 2x4) must hash distinctly.
    let transposed = CursorImage::rgba(2, 4, &buf_a, [1, 1], 2.0).unwrap();
    assert_ne!(id_of(a), id_of(transposed));
    assert_ne!(a, transposed);

    let c = CursorImage::rgba(4, 2, &buf_c, [1, 1], 2.0).unwrap();
    assert_ne!(a, c);
    assert_ne!(id_of(a), id_of(c));

    let diff_hot = CursorImage::rgba(4, 2, &buf_a, [2, 1], 2.0).unwrap();
    assert_eq!(id_of(a), id_of(diff_hot), "hot spot does not duplicate pixel storage");
    assert_ne!(a, diff_hot);

    let diff_scale = CursorImage::rgba(4, 2, &buf_a, [1, 1], 1.0).unwrap();
    assert_eq!(id_of(a), id_of(diff_scale), "scale does not duplicate pixel storage");
    assert_ne!(a, diff_scale);

    static PNG_DUMMY: [u8; 4] = [1, 2, 3, 4];
    assert_ne!(a, CursorImage::png(&PNG_DUMMY, [1.0, 1.0]));

    let state = std::hash::RandomState::new();
    assert_eq!(state.hash_one(a), state.hash_one(b));
    let dbg = format!("{a:?}");
    assert!(dbg.contains("rgba_id") && dbg.contains("hot_px") && dbg.contains("scale"), "{dbg}");

    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut cache = ImageCursors::<u32>::new();
        let mut made = 0;
        assert_eq!(cache.get(a, 2.0, |d| { made += 1; Ok(d.width) }), Some(4));
        assert_eq!(cache.get(b, 2.0, |d| { made += 1; Ok(d.width) }), Some(4));
        assert_eq!((cache.decodes, made), (1, 1), "deduped handle hits OS cursor cache");
    }
}

#[test]
fn rgba_pool_enforces_64_entry_cap_and_refreshes_lru_on_intern_and_lookup() {
    use crate::cursor::{RGBA_POOL_MAX_ENTRIES, RgbaCursorPool, hash_rgba_content};
    assert_eq!(RGBA_POOL_MAX_ENTRIES, 64);

    let mut pool = RgbaCursorPool::new();
    let mut ids = Vec::with_capacity(RGBA_POOL_MAX_ENTRIES);
    for i in 0..RGBA_POOL_MAX_ENTRIES as u32 {
        let buf = rgba_tagged(4, 4, i);
        let (h128, _) = hash_rgba_content(4, 4, &buf);
        ids.push(pool.intern(4, 4, &buf, h128));
    }
    assert_eq!(pool.len(), 64);

    // Refresh entry 0 via re-interning (identical id) and entry 1 via lookup (decode path).
    let buf0 = rgba_tagged(4, 4, 0);
    let (h0, _) = hash_rgba_content(4, 4, &buf0);
    assert_eq!(pool.intern(4, 4, &buf0, h0), ids[0]);
    assert!(pool.lookup(ids[1]).is_some());

    // Inserting 2 more entries evicts the 2 least-recently-used entries (2 and 3), keeping 0 and 1.
    for extra in 64u32..66 {
        let buf = rgba_tagged(4, 4, extra);
        let (h128, _) = hash_rgba_content(4, 4, &buf);
        pool.intern(4, 4, &buf, h128);
    }
    assert_eq!(pool.len(), 64);
    assert!(pool.lookup(ids[0]).is_some(), "entry refreshed by intern stays");
    assert!(pool.lookup(ids[1]).is_some(), "entry refreshed by lookup stays");
    assert!(pool.lookup(ids[2]).is_none(), "oldest unrefreshed entry evicted");
    assert!(pool.lookup(ids[3]).is_none(), "second oldest unrefreshed entry evicted");
}

#[test]
fn rgba_pool_enforces_8_mib_byte_cap() {
    use crate::cursor::{RGBA_POOL_MAX_BYTES, RgbaCursorPool, hash_rgba_content};
    assert_eq!(RGBA_POOL_MAX_BYTES, 8 << 20);

    let mut pool = RgbaCursorPool::new();
    let mut ids = Vec::new();
    // 32 × (256 × 256 × 4) = 32 × 256 KiB = exactly 8 MiB (well below 64 entries).
    for i in 0u32..32 {
        let buf = rgba_tagged(256, 256, i);
        let (h128, _) = hash_rgba_content(256, 256, &buf);
        ids.push(pool.intern(256, 256, &buf, h128));
    }
    assert_eq!(pool.len(), 32);
    assert_eq!(pool.bytes(), RGBA_POOL_MAX_BYTES);

    // Refresh entry 0 via lookup so entry 1 becomes the LRU victim.
    assert!(pool.lookup(ids[0]).is_some());

    let extra = rgba_tagged(256, 256, 999);
    let (h_extra, _) = hash_rgba_content(256, 256, &extra);
    let extra_id = pool.intern(256, 256, &extra, h_extra);

    assert_eq!(pool.len(), 32);
    assert!(pool.bytes() <= RGBA_POOL_MAX_BYTES);
    assert!(pool.lookup(ids[0]).is_some(), "refreshed entry survives byte-cap eviction");
    assert!(pool.lookup(ids[1]).is_none(), "LRU entry evicted to honor 8 MiB cap");
    assert!(pool.lookup(extra_id).is_some());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn rgba_hotspot_clamping_and_scaled_resampling_work_without_png_feature() {
    let _guard = GLOBAL_POOL_TEST_LOCK.read();

    // 32x20 image at 2x: opaque red with transparent blue left column.
    let mut src = Vec::with_capacity(32 * 20 * 4);
    for _y in 0..20u32 {
        for x in 0..32u32 {
            let px = if x == 0 { [0, 0, 255, 0] } else { [255, 0, 0, 255] };
            src.extend_from_slice(&px);
        }
    }

    // Out-of-bounds hot spot clamps into [0..width, 0..height), and equal scale skips resampling.
    let clamped = CursorImage::rgba(32, 20, &src, [100, 999], 2.0).unwrap();
    let d_same = decode(clamped, 2.0).unwrap();
    assert_eq!((d_same.width, d_same.height, d_same.hot, d_same.scale), (32, 20, [31, 19], 2.0));
    assert_eq!(d_same.rgba, src, "matching scale keeps exact source bytes without resampling");

    // Scaling down (2x -> 1x) and up (2x -> 3x) resamples cleanly with proportional hot spot.
    let img = CursorImage::rgba(32, 20, &src, [7, 4], 2.0).unwrap();
    let d1 = decode(img, 1.0).unwrap();
    assert_eq!((d1.width, d1.height, d1.hot, d1.scale), (16, 10, [3, 2], 1.0));
    assert_eq!(d1.rgba[2], 0, "no blue bleed from transparent left column on downscale");

    let d3 = decode(img, 3.0).unwrap();
    assert_eq!((d3.width, d3.height, d3.hot, d3.scale), (48, 30, [10, 6], 3.0));
    assert_eq!(d3.rgba[2], 0, "no blue bleed from transparent left column on upscale");

    // Non-finite or non-positive display scale falls back to the image's own scale.
    for bad_scale in [f32::NAN, 0.0, -2.0] {
        let fallback = decode(img, bad_scale).unwrap();
        assert_eq!((fallback.width, fallback.height, fallback.hot, fallback.scale), (32, 20, [7, 4], 2.0));
    }

    // Valid 256x256 cursor at 1x scales cleanly to 512x512 at 2x on high-DPI displays.
    let hidpi_src = rgba_solid(256, 256, [30, 120, 210, 255]);
    let hidpi = CursorImage::rgba(256, 256, &hidpi_src, [100, 50], 1.0).unwrap();
    let d_hidpi = decode(hidpi, 2.0).unwrap();
    assert_eq!((d_hidpi.width, d_hidpi.height, d_hidpi.hot, d_hidpi.scale), (512, 512, [200, 100], 2.0));
    assert_eq!(d_hidpi.rgba.len(), 512 * 512 * 4);

    // Extreme scale ratio caps resampled output at MAX_RESAMPLED_SIDE while preserving aspect ratio.
    let wide = rgba_solid(256, 128, [10, 20, 30, 255]);
    let tiny_scale = CursorImage::rgba(256, 128, &wide, [128, 64], 0.001).unwrap();
    let capped = decode(tiny_scale, 2.0).unwrap();
    assert_eq!((capped.width, capped.height), (MAX_RESAMPLED_SIDE, MAX_RESAMPLED_SIDE / 2));
}

#[cfg(all(not(target_arch = "wasm32"), not(feature = "png")))]
#[test]
fn rgba_decodes_directly_when_png_feature_is_off() {
    let _guard = GLOBAL_POOL_TEST_LOCK.read();
    let buf = rgba_solid(16, 16, [0, 200, 100, 255]);
    let img = CursorImage::rgba(16, 16, &buf, [4, 8], 2.0).unwrap();
    let d = decode(img, 1.0).expect("RGBA cursor decode must work without `png` feature");
    assert_eq!((d.width, d.height, d.hot), (8, 8, [2, 4]));
}

#[test]
fn rgba_evicted_from_global_pool_degrades_gracefully_and_updates_gauge() {
    use crate::cursor::{RGBA_POOL_GAUGE, RGBA_POOL_MAX_ENTRIES};
    let _guard = GLOBAL_POOL_TEST_LOCK.write();

    assert_eq!(RGBA_POOL_GAUGE.kind(), procwatch::GaugeKind::Heap);
    let first = CursorImage::rgba(4, 4, &rgba_tagged(4, 4, 0xAAAA_0000), [1, 2], 2.0).unwrap();
    if procwatch::gauges_enabled() {
        assert!(RGBA_POOL_GAUGE.get() > 0);
    }

    // Evict `first` by filling the global pool with 64 newer distinct buffers.
    let mut last = first;
    for i in 1..=RGBA_POOL_MAX_ENTRIES as u32 {
        last = CursorImage::rgba(4, 4, &rgba_tagged(4, 4, 0xAAAA_0000 + i), [1, 2], 2.0).unwrap();
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        assert!(decode(first, 2.0).is_err(), "evicted RGBA cursor returns Err on decode");
        let mut os_cache = ImageCursors::<u32>::new();
        let mut made = false;
        assert_eq!(os_cache.get(first, 2.0, |_| { made = true; Ok(1) }), None);
        assert!(!made, "evicted entry never calls OS cursor constructor");
        assert_eq!(os_cache.cached(first, 2.0), Some(None));
        assert!(decode(last, 2.0).is_ok(), "newest RGBA cursor remains decodable");
    }

    // Web cache also handles evicted RGBA entries cleanly without creating a Blob URL.
    let mut web_cache = crate::cursor::web::WebCursorCache::new();
    let mut created = 0usize;
    let (css_val, rejected) = web_cache.get(
        first,
        |_, _| {
            created += 1;
            "blob:leaked".into()
        },
        |_| {},
    );
    assert_eq!(css_val, None);
    assert!(rejected.is_some());
    assert_eq!(created, 0, "evicted entry must not create a Blob URL");

    let (last_css, last_rej) = web_cache.get(
        last,
        |bytes, mime| {
            assert_eq!(mime, "image/png");
            assert_eq!(super::png_size(bytes), Some([4, 4]));
            created += 1;
            "blob:last".into()
        },
        |_| {},
    );
    assert!(last_css.is_some() && last_rej.is_none());
    assert_eq!(created, 1);
}

#[test]
fn web_cursor_cache_encodes_rgba_to_png_blob_url_and_revokes_evicted_entries() {
    let _guard = GLOBAL_POOL_TEST_LOCK.read();

    let buf_2x = rgba_solid(64, 40, [20, 140, 220, 255]);
    let img_2x = CursorImage::rgba(64, 40, &buf_2x, [4, 60], 2.0).unwrap();
    assert_eq!(
        super::css(img_2x, "blob:rgba").unwrap(),
        r#"image-set(url("blob:rgba") 2x) 2 19, auto"#,
    );

    let buf_1x = rgba_solid(32, 32, [20, 140, 220, 255]);
    let img_1x = CursorImage::rgba(32, 32, &buf_1x, [5, 7], 1.0).unwrap();
    assert_eq!(
        super::css(img_1x, "blob:rgba1").unwrap(),
        r#"image-set(url("blob:rgba1") 1x) 5 7, auto"#,
    );

    let buf_15 = rgba_solid(48, 48, [20, 140, 220, 255]);
    let img_15 = CursorImage::rgba(48, 48, &buf_15, [6, 9], 1.5).unwrap();
    assert_eq!(
        super::css(img_15, "blob:rgba15").unwrap(),
        r#"image-set(url("blob:rgba15") 1.5x) 4 6, auto"#,
    );

    let mut cache = crate::cursor::web::WebCursorCache::new();
    let mut created_urls = 0usize;
    let mut revoked = Vec::<String>::new();

    // First insert encodes RGBA to a valid PNG and caches its Blob URL.
    let buf = rgba_solid(64, 4, [255, 80, 40, 200]);
    let first = CursorImage::rgba(64, 4, &buf, [0, 2], 2.0).unwrap();
    let (css0, rej0) = cache.get(
        first,
        |bytes, mime| {
            assert_eq!(mime, "image/png");
            assert_eq!(super::png_size(bytes), Some([64, 4]), "encoded valid PNG header");
            let u = format!("blob:{created_urls}");
            created_urls += 1;
            u
        },
        |u| revoked.push(u.to_string()),
    );
    assert_eq!(rej0, None);
    assert_eq!(css0.as_deref(), Some(r#"image-set(url("blob:0") 2x) 0 1, auto"#));
    assert_eq!(created_urls, 1);

    // Cache hit with identical RGBA cursor reuses cached Blob URL without re-encoding.
    let again = CursorImage::rgba(64, 4, &buf, [0, 2], 2.0).unwrap();
    let (css_hit, rej_hit) = cache.get(
        again,
        |_, _| panic!("cache hit must not create another Blob URL"),
        |_| {},
    );
    assert_eq!(rej_hit, None);
    assert_eq!(css_hit, css0);

    // Fill cache to MAX_ENTRIES (32), refresh entry 0, then add 3 more to trigger eviction.
    for i in 1..MAX_ENTRIES as u32 {
        let img = CursorImage::rgba(64, 4, &buf, [i, 0], 2.0).unwrap();
        let (c, r) = cache.get(
            img,
            |bytes, mime| {
                assert_eq!(mime, "image/png");
                assert_eq!(super::png_size(bytes), Some([64, 4]));
                let u = format!("blob:{created_urls}");
                created_urls += 1;
                u
            },
            |u| revoked.push(u.to_string()),
        );
        assert!(c.is_some() && r.is_none());
    }
    assert_eq!(cache.len(), MAX_ENTRIES);
    assert!(revoked.is_empty());

    // Refresh `first` (blob:0) so blob:1, blob:2, blob:3 are evicted next.
    let (refreshed, _) = cache.get(first, |_, _| panic!("must hit"), |_| {});
    assert_eq!(refreshed, css0);

    for i in MAX_ENTRIES as u32..(MAX_ENTRIES as u32 + 3) {
        let img = CursorImage::rgba(64, 4, &buf, [i, 0], 2.0).unwrap();
        let (c, r) = cache.get(
            img,
            |_, _| {
                let u = format!("blob:{created_urls}");
                created_urls += 1;
                u
            },
            |u| revoked.push(u.to_string()),
        );
        assert!(c.is_some() && r.is_none());
    }
    assert_eq!(cache.len(), MAX_ENTRIES);
    assert_eq!(revoked, vec!["blob:1", "blob:2", "blob:3"]);
    // `first` (blob:0) is still cached after refresh.
    let (still_there, _) = cache.get(first, |_, _| panic!("refreshed entry must stay cached"), |_| {});
    assert_eq!(still_there, css0);
}

#[cfg(target_os = "macos")]
crate::testing::register_main_thread_tests! {
    macos_resize_cursors_resolve_distinct_nscursors => macos_resize_cursors_resolve_distinct_nscursors_on_main,
    macos_column_and_row_resize_cursors_resolve_distinct_nscursors => macos_column_and_row_resize_cursors_resolve_distinct_nscursors_on_main,
    macos_wait_and_all_scroll_cursors_resolve_nscursors => macos_wait_and_all_scroll_cursors_resolve_nscursors_on_main,
}