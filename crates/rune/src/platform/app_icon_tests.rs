use super::*;

#[test]
fn a_pair_shows_the_side_of_the_appearance_and_the_bundle_shows_no_image() {
    let pair = AppIcon::Pair { light: b"light".to_vec(), dark: b"dark".to_vec() };
    assert_eq!((pair.shown(false), pair.shown(true)), (Some(&b"light"[..]), Some(&b"dark"[..])));
    assert!(pair.follows_appearance());
    let image = AppIcon::Image(b"one".to_vec());
    assert_eq!((image.shown(false), image.shown(true)), (Some(&b"one"[..]), Some(&b"one"[..])));
    assert!(!image.follows_appearance());
    assert_eq!((AppIcon::Bundle.shown(false), AppIcon::Bundle.shown(true)), (None, None));
    assert!(!AppIcon::Bundle.follows_appearance());
    assert_eq!(pair.images().collect::<Vec<_>>(), [&b"light"[..], &b"dark"[..]]);
    assert_eq!(AppIcon::Bundle.images().count(), 0);
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn png() -> Vec<u8> {
    crate::tooling::test_png::encode_solid_rgba(16, 16, [40, 120, 220, 255])
}

#[cfg(target_os = "macos")]
#[test]
fn an_icon_must_be_an_image_and_waits_for_launch() {
    use std::sync::atomic::Ordering;
    assert!(set_app_icon(b"not an image".to_vec()).is_err());
    assert!(set_app_icon_choice(AppIcon::Pair { light: png(), dark: b"not an image".to_vec() }).is_err());
    assert!(set_app_icon(png()).is_ok());
    assert!(has_custom_icon());
    assert!(set_app_icon_choice(AppIcon::Pair { light: png(), dark: png() }).is_ok());
    assert!(has_custom_icon());
    // Without an event loop nothing touches NSApplication, so a headless run stays windowless.
    assert!(!LAUNCHED.load(Ordering::Acquire));
    assert!(matches!(CURRENT.lock().unwrap().as_ref(), Some((_, AppIcon::Pair { .. }))));
    assert!(set_app_icon_choice(AppIcon::Bundle).is_ok());
    assert!(!has_custom_icon());
    assert!(matches!(CURRENT.lock().unwrap().as_ref(), Some((_, AppIcon::Bundle))));
}

#[cfg(target_os = "windows")]
#[test]
fn a_pair_fails_on_windows_when_either_side_is_not_an_image() {
    assert!(set_app_icon_choice(AppIcon::Pair { light: png(), dark: b"not an image".to_vec() }).is_err());
    assert!(set_app_icon_choice(AppIcon::Pair { light: b"not an image".to_vec(), dark: png() }).is_err());
}

#[cfg(all(target_os = "windows", feature = "png"))]
#[test]
fn windows_set_app_icon_populates_small_and_big_buffers_for_large_png() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let _guard = {
        let seen = seen.clone();
        install_waker(std::sync::Arc::new(move || {
            let has = WINDOWS.lock().unwrap().is_some();
            seen.lock().unwrap().push(has);
        }))
    };
    assert!(set_app_icon(b"not an image".to_vec()).is_err());
    assert!(seen.lock().unwrap().is_empty(), "failed decode must not wake");
    assert!(set_app_icon(crate::tooling::test_png::encode_solid_rgba(512, 512, [40, 120, 220, 255])).is_ok());
    assert_eq!(*seen.lock().unwrap(), vec![true]);
    let guard = WINDOWS.lock().unwrap();
    match guard.as_ref() {
        Some(WindowsIcon::Pixels { small, big }) => {
            assert_eq!(small.len(), (SMALL * SMALL * 4) as usize);
            assert_eq!(big.len(), (BIG * BIG * 4) as usize);
            assert!(small.as_chunks::<4>().0.iter().all(|&p| p == [40, 120, 220, 255]));
            assert!(big.as_chunks::<4>().0.iter().all(|&p| p == [40, 120, 220, 255]));
        }
        _ => panic!("expected WindowsIcon::Pixels after set_app_icon"),
    }
    drop(guard);
    assert!(set_app_icon_choice(AppIcon::Bundle).is_ok());
    assert_eq!(*seen.lock().unwrap(), vec![true, false]);
}

fn synthetic_icon(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0xc2b2_ae35) >> 24;
            let a = match (x / 5 + y / 3) % 4 {
                0 => 255,
                1 => 0,
                2 => 128,
                _ => ((x + y) * 255 / (w + h).max(1)) as u8,
            };
            out.extend_from_slice(&[(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, n as u8, a]);
        }
    }
    out
}

/// Exact `f64` premultiplied 2×2 box halving + area-box downscale reference for validating the
/// pure-integer resizer against floating-point precision.
fn reference_area_premul_f64(src_w: u32, src_h: u32, src: &[u8], dst_w: u32, dst_h: u32) -> Vec<u8> {
    let area_step = |sw: u32, sh: u32, cur: &[[f64; 4]], dw: u32, dh: u32| -> Vec<[f64; 4]> {
        let (swf, shf, dwf, dhf) = (sw as f64, sh as f64, dw as f64, dh as f64);
        let mut next = Vec::with_capacity((dw * dh) as usize);
        for y in 0..dh {
            let (y0, y1) = (y as f64 * shf / dhf, (y + 1) as f64 * shf / dhf);
            for x in 0..dw {
                let (x0, x1) = (x as f64 * swf / dwf, (x + 1) as f64 * swf / dwf);
                let mut acc = [0.0f64; 4];
                for sy in y0.floor() as u32..(y1.ceil() as u32).min(sh) {
                    let wy = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
                    for sx in x0.floor() as u32..(x1.ceil() as u32).min(sw) {
                        let wx = ((sx + 1) as f64).min(x1) - (sx as f64).max(x0);
                        let w = wx * wy;
                        let p = cur[(sy * sw + sx) as usize];
                        for c in 0..4 {
                            acc[c] += p[c] * w;
                        }
                    }
                }
                let area = (x1 - x0) * (y1 - y0);
                next.push(acc.map(|v| v / area));
            }
        }
        next
    };
    let mut cur: Vec<[f64; 4]> = src
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = f64::from(p[3]) / 255.0;
            [f64::from(p[0]) * a, f64::from(p[1]) * a, f64::from(p[2]) * a, a]
        })
        .collect();
    let (mut cw, mut ch) = (src_w, src_h);
    while cw >= 2 * dst_w && ch >= 2 * dst_h && cw.is_multiple_of(2) && ch.is_multiple_of(2) {
        cur = area_step(cw, ch, &cur, cw / 2, ch / 2);
        cw /= 2;
        ch /= 2;
    }
    if (cw, ch) != (dst_w, dst_h) {
        cur = area_step(cw, ch, &cur, dst_w, dst_h);
    }
    let mut out = Vec::with_capacity((dst_w * dst_h * 4) as usize);
    for acc in cur {
        let a_byte = (acc[3].clamp(0.0, 1.0) * 255.0).round() as u8;
        if a_byte == 0 || acc[3] <= 0.0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            out.extend_from_slice(&[
                (acc[0] / acc[3]).round().clamp(0.0, 255.0) as u8,
                (acc[1] / acc[3]).round().clamp(0.0, 255.0) as u8,
                (acc[2] / acc[3]).round().clamp(0.0, 255.0) as u8,
                a_byte,
            ]);
        }
    }
    out
}

#[test]
fn integer_icon_resize_preserves_identity_and_solid_colors_across_downscale_and_upscale() {
    let sample = synthetic_icon(32, 32);
    assert_eq!(resize::resize_icon_rgba(32, 32, &sample, 32, 32), sample);

    let colors = [
        [40u8, 120, 220, 255],
        [200, 80, 30, 128],
        [255, 10, 90, 254],
        [250, 150, 50, 1],
        [0, 0, 0, 0],
    ];
    let dims = [
        ((512, 512), (256, 256)),
        ((512, 512), (32, 32)),
        ((300, 300), (32, 32)),
        ((257, 257), (32, 32)),
        ((100, 80), (16, 16)),
        ((16, 16), (256, 256)),
        ((16, 16), (32, 32)),
        ((1, 1), (16, 16)),
        ((16, 64), (32, 32)),
        ((64, 16), (32, 32)),
    ];
    for color in colors {
        for ((sw, sh), (dw, dh)) in dims {
            let src = color.repeat((sw * sh) as usize);
            let got = resize::resize_icon_rgba(sw, sh, &src, dw, dh);
            assert_eq!(got.len(), (dw * dh * 4) as usize);
            let expected = if color[3] == 0 { [0, 0, 0, 0] } else { color };
            assert!(
                got.as_chunks::<4>().0.iter().all(|&p| p == expected),
                "solid {color:?} {sw}x{sh}->{dw}x{dh} drifted",
            );
        }
    }
}

#[test]
fn integer_icon_resize_premultiplies_edges_without_transparent_fringe_and_keeps_odd_edges() {
    // Left half opaque white, right half transparent green: no green bleed or dark halo.
    for ((sw, sh), (dw, dh)) in [
        ((64, 64), (32, 32)),
        ((256, 256), (16, 16)),
        ((33, 33), (16, 16)),
        ((65, 65), (32, 32)),
        ((16, 16), (32, 32)),
    ] {
        let mut src = Vec::with_capacity((sw * sh * 4) as usize);
        for _y in 0..sh {
            for x in 0..sw {
                let p = if x < sw / 2 { [255, 255, 255, 255] } else { [0, 255, 0, 0] };
                src.extend_from_slice(&p);
            }
        }
        let got = resize::resize_icon_rgba(sw, sh, &src, dw, dh);
        for p in got.as_chunks::<4>().0 {
            if p[3] == 0 {
                assert_eq!(*p, [0, 0, 0, 0], "{sw}x{sh}->{dw}x{dh}: clear pixel emitted RGB {p:?}");
            } else {
                assert_eq!(&p[..3], &[255, 255, 255], "{sw}x{sh}->{dw}x{dh}: fringe on edge pixel {p:?}");
            }
        }
    }

    // Bright red stripe on the very last odd column and row must reach the rightmost/bottommost output.
    for (sw, dw) in [(33, 16), (65, 32)] {
        let mut src = vec![0u8; (sw * sw * 4) as usize];
        for y in 0..sw {
            for x in 0..sw {
                let idx = ((y * sw + x) * 4) as usize;
                if x == sw - 1 || y == sw - 1 {
                    src[idx..idx + 4].copy_from_slice(&[255, 0, 0, 255]);
                } else {
                    src[idx..idx + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }
        let got = resize::resize_icon_rgba(sw, sw, &src, dw, dw);
        let px = got.as_chunks::<4>().0;
        assert!(px[(dw - 1) as usize][0] > 0, "{sw}->{dw}: last odd column was dropped");
        assert!(px[((dw - 1) * dw) as usize][0] > 0, "{sw}->{dw}: last odd row was dropped");
    }
}

#[test]
fn integer_icon_resize_matches_f64_area_reference_and_pair_matches_single() {
    for ((sw, sh), (dw, dh)) in [
        ((64, 64), (32, 32)),
        ((128, 128), (16, 16)),
        ((100, 80), (32, 32)),
        ((65, 33), (16, 16)),
        ((33, 33), (32, 32)),
    ] {
        let src = synthetic_icon(sw, sh);
        let got = resize::resize_icon_rgba(sw, sh, &src, dw, dh);
        let want = reference_area_premul_f64(sw, sh, &src, dw, dh);
        let worst = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 1, "{sw}x{sh}->{dw}x{dh}: worst diff {worst} vs f64 premul reference");
    }

    for side in [16u32, 64, 256, 300, 512, 513, 600, 1024] {
        let src = synthetic_icon(side, side);
        let (small, big) = resize::resize_icon_pair(side, side, &src, 32, 256);
        assert_eq!(small, resize::resize_icon_rgba(side, side, &src, 32, 32));
        assert_eq!(big, resize::resize_icon_rgba(side, side, &src, 256, 256));
    }
}

#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod linux {
    use crate::platform::app_icon::*;

    fn png(px: u32) -> Vec<u8> {
        crate::tooling::test_png::encode_solid_rgba(px, px, [40, 120, 220, 255])
    }

    // One test, since both steps share the process's icon.
    #[test]
    fn an_icon_must_be_an_image_and_reaches_each_new_window() {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let _guard = {
            let seen = seen.clone();
            install_waker(std::sync::Arc::new(move || {
                let has = LINUX.lock().unwrap().is_some();
                seen.lock().unwrap().push(has);
            }))
        };
        assert!(set_app_icon(b"not an image".to_vec()).is_err());
        assert!(set_app_icon_choice(AppIcon::Pair { light: png(16), dark: b"not an image".to_vec() }).is_err());
        assert!(seen.lock().unwrap().is_empty(), "failed decode must not wake");
        #[cfg(feature = "png")]
        {
            assert!(set_app_icon(png(16)).is_ok());
            assert_eq!(LINUX.lock().unwrap().as_ref().map(Vec::len), Some((LINUX_SIZE * LINUX_SIZE * 4) as usize));
            assert!(with_icon(winit::window::WindowAttributes::default()).window_icon.is_some());
            assert_eq!(*seen.lock().unwrap(), vec![true]);
        }
        #[cfg(not(feature = "png"))]
        {
            let err = set_app_icon(png(16)).expect_err("set_app_icon requires `png`");
            assert!(err.contains("`png`"), "unexpected error: {err}");
            assert!(seen.lock().unwrap().is_empty());
        }
        assert!(set_app_icon_choice(AppIcon::Bundle).is_ok());
        assert!(with_icon(winit::window::WindowAttributes::default()).window_icon.is_none());
        assert_eq!(seen.lock().unwrap().last().copied(), Some(false));
    }
}
