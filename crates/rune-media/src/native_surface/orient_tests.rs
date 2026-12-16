use super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, bgra_ramp, draw, on_each_backend, publish, render};
use super::place::{Align, SurfacePlace, image_rect};
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

const ALL_ORIENTS: [Orient; 8] = [
    Orient::UP,
    Orient::ROTATE_90_CW,
    Orient::ROTATE_180,
    Orient::ROTATE_270_CW,
    Orient::FLIP_H,
    Orient::FLIP_V,
    Orient::TRANSPOSE,
    Orient::TRANSVERSE,
];

const INVALID_ORIENTS: [Orient; 9] = [
    Orient([0, 0, 0, 0]),
    Orient([1, 0, 0, 0]),
    Orient([0, 0, 0, 1]),
    Orient([0, 1, 0, 0]),
    Orient([0, 0, 1, 0]),
    Orient([2, 0, 0, 1]),
    Orient([1, 1, 0, 1]),
    Orient([i8::MIN, 0, 0, 1]),
    Orient([i8::MAX, 0, 0, i8::MAX]),
];

fn bgra_solid(width: u32, height: u32, pixel: [u8; 4]) -> ByteFrame {
    let mut plane = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        plane.extend_from_slice(&pixel);
    }
    ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [plane, Vec::new()],
    }
}

/// Maps an upright pixel coordinate `(x, y)` to the buffer pixel `(bx, by)` sampled under `o`,
/// matching `video.wgsl`'s centred `buffer = M * upright` transform.
fn sample_buffer_pixel(o: Orient, [w, h]: [u32; 2], x: u32, y: u32) -> (u32, u32) {
    let [uw, uh] = o.upright([w, h]);
    let cx = x as f64 + 0.5 - uw as f64 / 2.0;
    let cy = y as f64 + 0.5 - uh as f64 / 2.0;
    let m = o.0.map(f64::from);
    (
        (m[0] * cx + m[1] * cy + w as f64 / 2.0).floor() as u32,
        (m[2] * cx + m[3] * cy + h as f64 / 2.0).floor() as u32,
    )
}

#[test]
fn all_eight_dihedral_constants_are_valid_distinct_and_exhaustive() {
    assert_eq!(Orient::default(), Orient::UP);
    for (i, &o) in ALL_ORIENTS.iter().enumerate() {
        assert!(o.is_valid(), "constant {o:?} must be valid");
        for &other in &ALL_ORIENTS[(i + 1)..] {
            assert_ne!(o, other, "duplicate Orient constant {o:?}");
        }
    }
    for o in [Orient::UP, Orient::ROTATE_180, Orient::FLIP_H, Orient::FLIP_V] {
        assert!(!o.swaps(), "{o:?} must not swap");
        assert_eq!(o.upright([1280, 720]), [1280, 720]);
    }
    for o in [Orient::ROTATE_90_CW, Orient::ROTATE_270_CW, Orient::TRANSPOSE, Orient::TRANSVERSE] {
        assert!(o.swaps(), "{o:?} must swap");
        assert_eq!(o.upright([1280, 720]), [720, 1280]);
    }

    let mut found = Vec::new();
    for m0 in -2..=2i8 {
        for m1 in -2..=2i8 {
            for m2 in -2..=2i8 {
                for m3 in -2..=2i8 {
                    let o = Orient([m0, m1, m2, m3]);
                    if o.is_valid() {
                        found.push(o);
                    }
                }
            }
        }
    }
    assert_eq!(found.len(), 8, "expected exactly 8 valid D4 matrices, got {found:?}");
    for o in &found {
        assert!(ALL_ORIENTS.contains(o), "missing named constant for {o:?}");
    }

    for bad in INVALID_ORIENTS {
        assert!(!bad.is_valid(), "{bad:?} must be rejected as invalid");
    }
}

#[test]
fn from_transform_maps_all_eight_quarter_turns_and_rejects_others() {
    let cases = [
        ((1.0, 0.0, 0.0, 1.0), Orient::UP),
        ((0.0, 1.0, -1.0, 0.0), Orient::ROTATE_90_CW),
        ((-1.0, 0.0, 0.0, -1.0), Orient::ROTATE_180),
        ((0.0, -1.0, 1.0, 0.0), Orient::ROTATE_270_CW),
        ((-1.0, 0.0, 0.0, 1.0), Orient::FLIP_H),
        ((1.0, 0.0, 0.0, -1.0), Orient::FLIP_V),
        ((0.0, 1.0, 1.0, 0.0), Orient::TRANSPOSE),
        ((0.0, -1.0, -1.0, 0.0), Orient::TRANSVERSE),
        ((-0.0005, 1.0, -1.0, 0.0005), Orient::ROTATE_90_CW),
    ];
    for ((a, b, c, d), want) in cases {
        let got = Orient::from_transform(a, b, c, d);
        assert_eq!(got, want, "from_transform({a}, {b}, {c}, {d})");
        assert!(got.is_valid());
    }

    let s = std::f64::consts::FRAC_1_SQRT_2;
    let fallback = [
        (0.0, 0.0, 0.0, 0.0),
        (2.0, 0.0, 0.0, 2.0),
        (1.0, 1.0, 0.0, 1.0),
        (s, s, -s, s),
        (f64::NAN, 0.0, 0.0, 1.0),
        (f64::INFINITY, 0.0, 0.0, 1.0),
    ];
    for (a, b, c, d) in fallback {
        let got = Orient::from_transform(a, b, c, d);
        assert_eq!(got, Orient::UP, "expected UP fallback for ({a}, {b}, {c}, {d})");
        assert!(got.is_valid());
    }
}

#[test]
fn corner_mapping_matches_constant_names() {
    // 6x4 landscape buffer: TL = (0, 0), TR = (5, 0), BL = (0, 3), BR = (5, 3).
    let buf = [6, 4];
    let checks = [
        (Orient::UP, (0, 0), (5, 0)),
        (Orient::ROTATE_90_CW, (3, 0), (3, 5)),
        (Orient::ROTATE_180, (5, 3), (0, 3)),
        (Orient::ROTATE_270_CW, (0, 5), (0, 0)),
        (Orient::FLIP_H, (5, 0), (0, 0)),
        (Orient::FLIP_V, (0, 3), (5, 3)),
        (Orient::TRANSPOSE, (0, 0), (0, 5)),
        (Orient::TRANSVERSE, (3, 5), (3, 0)),
    ];
    for (orient, upright_for_tl, upright_for_tr) in checks {
        assert_eq!(
            sample_buffer_pixel(orient, buf, upright_for_tl.0, upright_for_tl.1),
            (0, 0),
            "{orient:?} buffer TL",
        );
        assert_eq!(
            sample_buffer_pixel(orient, buf, upright_for_tr.0, upright_for_tr.1),
            (5, 0),
            "{orient:?} buffer TR",
        );
    }
}

#[test]
fn push_bytes_oriented_stores_orient_keeps_buffer_size_and_wakes() {
    let surface = NativeSurface::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    surface.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));

    let mut prev_rev = surface.revision();
    let mut expected_wakes = 0usize;
    for (i, &orient) in ALL_ORIENTS.iter().enumerate() {
        let id = (i as u64) * 2 + 1;
        surface.push_bytes_oriented(bgra_solid(12, 6, [10, 20, 30, 255]), id, orient).unwrap();
        let frame = surface.latest().unwrap();
        assert_eq!(frame.id, id);
        assert_eq!(frame.size, [12, 6], "raw buffer size must stay unswapped");
        assert_eq!(frame.orient, orient);
        assert_eq!(frame.orient.upright(frame.size), if orient.swaps() { [6, 12] } else { [12, 6] });
        let rev = surface.revision();
        assert!(rev > prev_rev);
        prev_rev = rev;
        expected_wakes += 1;

        surface.push_bytes_oriented(synthetic(16, 8, id), id + 1, orient).unwrap();
        let nv12 = surface.latest().unwrap();
        assert_eq!(nv12.size, [16, 8]);
        assert_eq!(nv12.orient, orient);
        let rev2 = surface.revision();
        assert!(rev2 > prev_rev);
        prev_rev = rev2;
        expected_wakes += 1;
    }
    assert_eq!(wakes.load(Ordering::Relaxed), expected_wakes);
}

#[test]
fn push_bytes_oriented_rejects_invalid_orient_without_mutation() {
    let surface = NativeSurface::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    surface.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::Relaxed);
    }));

    surface.push_bytes_oriented(bgra_solid(8, 4, [1, 2, 3, 255]), 7, Orient::ROTATE_270_CW).unwrap();
    let rev = surface.revision();
    assert_eq!(wakes.load(Ordering::Relaxed), 1);

    for bad in INVALID_ORIENTS {
        let err = surface.push_bytes_oriented(bgra_solid(8, 4, [9, 9, 9, 255]), 99, bad);
        assert!(err.is_err(), "expected invalid {bad:?} to be rejected");
        let latest = surface.latest().unwrap();
        assert_eq!(latest.id, 7);
        assert_eq!(latest.orient, Orient::ROTATE_270_CW);
        assert_eq!(surface.revision(), rev);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
    }
}

#[test]
fn image_rect_places_upright_size_when_orient_swaps() {
    let upright = Orient::ROTATE_90_CW.upright([160, 80]);
    assert_eq!(upright, [80, 160]);

    // Sizing the element to the upright dimensions fills 1:1 with no bars or crop.
    assert_eq!(
        image_rect([0.0, 0.0, 80.0, 160.0], upright, SurfaceFit::Fit, SurfacePlace::CENTRED),
        [0.0, 0.0, 80.0, 160.0],
    );
    // Keeping the raw landscape buffer dimensions pillarboxes the rotated picture.
    assert_eq!(
        image_rect([0.0, 0.0, 160.0, 80.0], upright, SurfaceFit::Fit, SurfacePlace::CENTRED),
        [60.0, 0.0, 40.0, 80.0],
    );
    // Square node: Fit pillarboxes, Fill crops top and bottom.
    assert_eq!(
        image_rect([0.0, 0.0, 160.0, 160.0], upright, SurfaceFit::Fit, SurfacePlace::CENTRED),
        [40.0, 0.0, 80.0, 160.0],
    );
    assert_eq!(
        image_rect([0.0, 0.0, 160.0, 160.0], upright, SurfaceFit::Fill, SurfacePlace::CENTRED),
        [0.0, -80.0, 160.0, 320.0],
    );
    // Unscaled placement uses upright texel dimensions directly.
    let unscaled = SurfacePlace { anchor: [Align::Start; 2], unscaled: true };
    assert_eq!(
        image_rect([0.0, 0.0, 200.0, 200.0], upright, SurfaceFit::Fit, unscaled),
        [0.0, 0.0, 80.0, 160.0],
    );
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[test]
fn push_oriented_records_orient_and_releases_on_invalid() {
    use std::sync::atomic::AtomicBool;

    let surface = NativeSurface::new();
    let r0 = surface.revision();
    let released = Arc::new(AtomicBool::new(false));
    let released_cb = Arc::clone(&released);
    let bad_buf = macos::PixelBuffer::from_bytes(&synthetic(16, 8, 1))
        .unwrap()
        .on_release(move || released_cb.store(true, Ordering::Release));
    assert!(surface.push_oriented(bad_buf, 1, Orient([0, 0, 0, 0])).is_err());
    assert!(released.load(Ordering::Acquire), "rejected PixelBuffer must fire on_release");
    assert!(surface.latest().is_none());
    assert_eq!(surface.revision(), r0);

    let rotated = macos::PixelBuffer::from_bytes(&synthetic(16, 8, 2)).unwrap();
    surface.push_oriented(rotated, 2, Orient::ROTATE_90_CW).unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.id, 2);
    assert_eq!(frame.size, [16, 8]);
    assert_eq!(frame.orient, Orient::ROTATE_90_CW);
    assert_eq!(frame.orient.upright(frame.size), [8, 16]);
    assert!(surface.revision() > r0);

    let upright = macos::PixelBuffer::from_bytes(&synthetic(16, 8, 3)).unwrap();
    surface.push(upright, 3).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::UP);
}

#[cfg(target_os = "windows")]
#[test]
fn push_shared_oriented_records_orient_and_rejects_invalid() {
    let surface = NativeSurface::new();
    let r0 = surface.revision();
    assert!(
        surface
            .push_shared_oriented(windows::SharedTexture::named("orient-bad", 16, 8), 1, Orient([0, 0, 0, 0]))
            .is_err()
    );
    assert!(
        surface
            .push_shared_oriented(windows::SharedTexture::named("orient-zero", 0, 8), 1, Orient::ROTATE_90_CW)
            .is_err()
    );
    assert!(surface.latest().is_none());
    assert_eq!(surface.revision(), r0);

    surface
        .push_shared_oriented(windows::SharedTexture::named("orient-rot90", 16, 8), 2, Orient::ROTATE_90_CW)
        .unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.id, 2);
    assert_eq!(frame.size, [16, 8]);
    assert_eq!(frame.orient, Orient::ROTATE_90_CW);
    assert_eq!(frame.orient.upright(frame.size), [8, 16]);
    assert!(surface.revision() > r0);

    surface.push_shared(windows::SharedTexture::named("orient-up", 16, 8), 3).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::UP);
}

#[cfg(target_os = "linux")]
#[test]
fn push_dmabuf_oriented_records_orient_and_rejects_invalid() {
    use super::linux::{
        DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR, Dmabuf, DmabufBuffer, DmabufPlane,
    };
    use std::os::fd::OwnedFd;

    let path = std::env::temp_dir().join(format!("rune-orient-unit-{}.bin", std::process::id()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    file.set_len(16 * 4 * 8).unwrap();
    std::fs::remove_file(&path).unwrap();
    let plane = DmabufPlane { fd: OwnedFd::from(file), offset: 0, stride: 64, modifier: DRM_FORMAT_MOD_LINEAR };
    let buffer = Arc::new(DmabufBuffer::new(plane, [16, 8], DRM_FORMAT_ARGB8888).unwrap());

    let surface = NativeSurface::new();
    let r0 = surface.revision();
    assert!(
        surface
            .push_dmabuf_oriented(Dmabuf::new(Arc::clone(&buffer)), 1, Orient([0, 0, 0, 0]))
            .is_err()
    );
    assert!(surface.latest().is_none());
    assert_eq!(surface.revision(), r0);

    surface
        .push_dmabuf_oriented(Dmabuf::new(Arc::clone(&buffer)), 2, Orient::ROTATE_90_CW)
        .unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.id, 2);
    assert_eq!(frame.size, [16, 8]);
    assert_eq!(frame.orient, Orient::ROTATE_90_CW);
    assert_eq!(frame.orient.upright(frame.size), [8, 16]);
    assert!(surface.revision() > r0);

    surface.push_dmabuf(Dmabuf::new(buffer), 3).unwrap();
    assert_eq!(surface.latest().unwrap().orient, Orient::UP);
}

const ORIENTS: [[i8; 4]; 8] =
    [[1, 0, 0, 1], [-1, 0, 0, 1], [1, 0, 0, -1], [-1, 0, 0, -1], [0, 1, 1, 0], [0, -1, 1, 0], [0, 1, -1, 0], [0, -1, -1, 0]];

/// The buffer pixel an upright pixel shows, by rotating about the centre.
fn buffer_pixel(o: Orient, [w, h]: [u32; 2], x: u32, y: u32) -> (u32, u32) {
    let [uw, uh] = o.upright([w, h]);
    let (cx, cy) = (x as f64 + 0.5 - uw as f64 / 2.0, y as f64 + 0.5 - uh as f64 / 2.0);
    let m = o.0.map(f64::from);
    ((m[0] * cx + m[1] * cy + w as f64 / 2.0).floor() as u32, (m[2] * cx + m[3] * cy + h as f64 / 2.0).floor() as u32)
}
/// The frame turned upright on the CPU.
fn turned(b: &ByteFrame, o: Orient) -> ByteFrame {
    let plane = |p: &[u8], w: u32, h: u32, bpp: usize| {
        let [uw, uh] = o.upright([w, h]);
        let mut out = Vec::with_capacity(p.len());
        for y in 0..uh {
            for x in 0..uw {
                let (bx, by) = buffer_pixel(o, [w, h], x, y);
                let i = (by * w + bx) as usize * bpp;
                out.extend_from_slice(&p[i..i + bpp]);
            }
        }
        out
    };
    let [w, h] = [b.width, b.height];
    let planes = match b.format {
        Format::Bgra => [plane(&b.planes[0], w, h, 4), vec![]],
        _ => [plane(&b.planes[0], w, h, 1), plane(&b.planes[1], w / 2, h / 2, 2)],
    };
    let [width, height] = o.upright([w, h]);
    ByteFrame { width, height, format: b.format, color: b.color, planes }
}
fn publish_oriented(s: &NativeSurface, b: ByteFrame, id: u64, native: bool, o: Orient) {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    if native {
        s.push_oriented(macos::PixelBuffer::from_bytes(&b).unwrap(), id, o).unwrap();
        return;
    }
    let _ = native;
    s.push_bytes_oriented(b, id, o).unwrap();
}

#[test]
fn orientations_come_from_quarter_turn_transforms_only() {
    // An iPhone portrait clip: buffer (x, y) shows at (h - y, x).
    assert_eq!(Orient::from_transform(0.0, 1.0, -1.0, 0.0), Orient([0, 1, -1, 0]));
    assert_eq!(Orient::from_transform(1.0, 0.0, 0.0, 1.0), Orient::UP);
    assert_eq!(Orient::from_transform(-1.0, 0.0, 0.0, -1.0), Orient([-1, 0, 0, -1]));
    let s = std::f64::consts::FRAC_1_SQRT_2;
    assert_eq!(Orient::from_transform(s, s, -s, s), Orient::UP, "45 degrees isn't a quarter turn");
    assert_eq!(Orient::from_transform(2.0, 0.0, 0.0, 2.0), Orient::UP, "scales are ignored");
    assert!(Orient([0, 1, -1, 0]).swaps());
    assert_eq!(Orient([0, 1, -1, 0]).upright([64, 32]), [32, 64]);
    // The buffer's top-left pixel ends up top-right, as it does on the phone.
    assert_eq!(buffer_pixel(Orient([0, 1, -1, 0]), [6, 4], 3, 0), (0, 0));
}

// A buffer drawn with an orientation equals the same picture turned upright on the CPU, for
// every quarter turn and flip, at 1:1, magnified and shrunk, BGRA and NV12.
on_each_backend!(oriented_frames_draw_like_frames_turned_upright, oriented_frames_on_metal, oriented_frames_draw_like_frames_turned_upright_on);
fn oriented_frames_draw_like_frames_turned_upright_on(gpu: Gpu) {
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut id = 0;
    for native in [false, cfg!(any(target_os = "macos", target_os = "ios"))] {
        for m in ORIENTS {
            let o = Orient(m);
            for frame in [bgra_ramp(16, 8).0, synthetic(32, 16, 3)] {
                let upright = turned(&frame, o);
                let [uw, uh] = [upright.width, upright.height];
                let (oriented, reference) = (NativeSurface::new(), NativeSurface::new());
                id += 1;
                publish_oriented(&oriented, frame, id, native, o);
                publish(&reference, upright, id, native);
                for (w, h, what) in [(uw, uh, "1:1"), (uw * 2, uh * 2, "2x"), (uw / 2, uh / 2, "half")] {
                    let rect = [0.0, 0.0, w as f32, h as f32];
                    let got = render(&gpu, &mut renderer, &[draw(&oriented, rect)], (w, h));
                    let want = render(&gpu, &mut renderer, &[draw(&reference, rect)], (w, h));
                    let tol = if what == "1:1" { 1 } else { 2 };
                    for (i, (g, r)) in got.iter().zip(&want).enumerate() {
                        assert!(g.abs_diff(*r) <= tol, "native={native} {m:?} {what} byte {i}: {g} != {r}");
                    }
                }
            }
        }
    }
}

// A portrait clip stored sideways (display matrix rotate=90): its player buffers, drawn with
// the track's orientation, match the upright poster AVFoundation decodes, quadrant by quadrant.
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
on_each_backend!(rotated_clip_buffers_draw_upright_like_its_poster, rotated_clip_on_metal, rotated_clip_buffers_draw_upright_like_its_poster_on);
#[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
fn rotated_clip_buffers_draw_upright_like_its_poster_on(gpu: Gpu) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../rune/tests/fixtures/quadrants-rot90.mp4");
    let (upright, raw, o) = crate::video::test_frames(&crate::MediaSource::File(path), 0.125).unwrap();
    assert_eq!((raw.width, raw.height), (64, 32), "stored landscape");
    assert_eq!((upright.width, upright.height), (32, 64), "shown portrait");
    assert!(o.swaps(), "{o:?}");
    let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
    for native in [false, true] {
        let (oriented, poster) = (NativeSurface::new(), NativeSurface::new());
        publish_oriented(&oriented, ByteFrame { planes: raw.planes.clone(), ..raw }, 1, native, o);
        publish(&poster, ByteFrame { planes: upright.planes.clone(), ..upright }, 1, native);
        for scale in [1, 2] {
            let (w, h) = (32 / scale, 64 / scale);
            let rect = [0.0, 0.0, w as f32, h as f32];
            let got = render(&gpu, &mut renderer, &[draw(&oriented, rect)], (w, h));
            let want = render(&gpu, &mut renderer, &[draw(&poster, rect)], (w, h));
            // Inside each quadrant, clear of chroma bleed at its edges.
            let mut colours = Vec::new();
            for (qx, qy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (x, y) = ((qx * 16 + 8) / scale, (qy * 32 + 16) / scale);
                let (g, r) = (super::gpu_tests::pixel(&got, w, x, y), super::gpu_tests::pixel(&want, w, x, y));
                assert!(g.iter().zip(r).all(|(g, r)| g.abs_diff(r) <= 8), "native={native} 1/{scale} quadrant ({qx},{qy}): {g:?} != {r:?}");
                colours.push(r);
            }
            colours.dedup();
            assert_eq!(colours.len(), 4, "four distinct quadrants: {colours:?}");
        }
    }
}
