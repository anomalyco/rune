#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use super::*;

use rune_core::color::{srgb_decode, srgb_encode};

struct Counting;
thread_local! {
    static LIVE: Cell<isize> = const { Cell::new(0) };
    static PEAK: Cell<isize> = const { Cell::new(0) };
}
fn track(bytes: isize) {
    LIVE.try_with(|live| {
        live.set(live.get() + bytes);
        PEAK.try_with(|peak| peak.set(peak.get().max(live.get()))).ok();
    }).ok();
}
// SAFETY: forwards to the system allocator, counting live and peak bytes on this thread.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        track(l.size() as isize);
        // SAFETY: delegates allocation with the caller's layout to `System`.
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        track(-(l.size() as isize));
        // SAFETY: delegates deallocation of `p` and `l` to `System`.
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        track(n as isize - l.size() as isize);
        // SAFETY: delegates reallocation of `p`, `l` and `n` to `System`.
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static COUNTING: Counting = Counting;

fn peak<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let start = LIVE.with(Cell::get);
    PEAK.with(|p| p.set(start));
    let out = f();
    (out, (PEAK.with(Cell::get) - start).max(0) as usize)
}

/// The float mip chain `mip_chain` replaced: every level kept as linear premultiplied `f32`s
/// at full size, encoded with `powf`.
fn reference(width: u32, height: u32, bytes: &[u8]) -> Vec<Mip> {
    let mut linear: Vec<[f32; 4]> = bytes.as_chunks::<4>().0.iter().map(|p| {
        let a = p[3] as f32 / 255.0;
        [srgb_decode(p[0] as f32 / 255.0) * a, srgb_decode(p[1] as f32 / 255.0) * a, srgb_decode(p[2] as f32 / 255.0) * a, a]
    }).collect();
    let (mut w, mut h) = (width, height);
    let mut mips = Vec::new();
    loop {
        let pixels: Box<[u8]> = linear.iter().flat_map(|p| {
            let a = byte(p[3]);
            let rgb = [p[0], p[1], p[2]].map(|v| byte(srgb_encode(v.min(a as f32 / 255.0))));
            [rgb[0], rgb[1], rgb[2], a]
        }).collect();
        mips.push(Mip { width: w, height: h, pixels });
        if w == 1 && h == 1 { break; }
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = Vec::with_capacity((nw * nh) as usize);
        for y in 0..nh { for x in 0..nw {
            let (x0, x1) = (x as f32 * w as f32 / nw as f32, (x + 1) as f32 * w as f32 / nw as f32);
            let (y0, y1) = (y as f32 * h as f32 / nh as f32, (y + 1) as f32 * h as f32 / nh as f32);
            let mut sum = [0.0; 4];
            for sy in y0.floor() as u32..(y1.ceil() as u32).min(h) {
                for sx in x0.floor() as u32..(x1.ceil() as u32).min(w) {
                    let weight = ((sx + 1) as f32).min(x1) - (sx as f32).max(x0);
                    let weight = weight * (((sy + 1) as f32).min(y1) - (sy as f32).max(y0));
                    for c in 0..4 { sum[c] += linear[(sy * w + sx) as usize][c] * weight; }
                }
            }
            next.push(sum.map(|v| v / ((x1 - x0) * (y1 - y0))));
        }}
        linear = next;
        (w, h) = (nw, nh);
    }
    mips
}

/// Gradients, hashed noise and every alpha from clear to opaque, at odd and even sizes.
fn synthetic(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h { for x in 0..w {
        let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0xc2b2_ae35) >> 24;
        let alpha = match (x / 7 + y / 5) % 5 { 0 => 255, 1 => 0, 2 => (x * 255 / w) as u8, 3 => n as u8, _ => 1 + (y % 3) as u8 };
        out.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, n as u8, alpha]);
    }}
    out
}

#[test]
fn the_byte_mip_chain_matches_the_float_one_within_one_per_channel() {
    for (w, h) in [(1, 1), (2, 1), (3, 1), (1, 7), (17, 9), (64, 64), (257, 131), (300, 1)] {
        let src = synthetic(w, h);
        let got = mip_chain(w, h, &src).unwrap().mips;
        let want = reference(w, h, &src);
        assert_eq!(got.len(), want.len(), "{w}x{h}: mip count");
        for (level, r) in want.iter().enumerate() {
            let g = &got[level];
            assert_eq!((g.width, g.height), (r.width, r.height), "{w}x{h} mip {level}: size");
            let worst = g.pixels.iter().zip(r.pixels.iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 1, "{w}x{h} mip {level}: off by {worst}");
            for (i, p) in g.pixels.as_chunks::<4>().0.iter().enumerate() {
                assert!(p[..3].iter().all(|&c| c == 0) || p[3] > 0, "{w}x{h} mip {level} pixel {i}: light from a clear pixel");
            }
        }
        let opaque = got[0].pixels.as_chunks::<4>().0.iter().zip(src.as_chunks::<4>().0).filter(|(_, s)| s[3] == 255);
        assert!(opaque.into_iter().all(|(g, s)| g == s), "{w}x{h}: an opaque pixel passes through mip 0 unchanged");
    }
}

/// The chain holds its output and nothing near a full-size float copy of the source.
#[test]
fn the_mip_chain_allocates_little_beyond_its_output() {
    let (w, h) = (512, 256);
    let src = synthetic(w, h);
    let (mips, peak) = peak(|| mip_chain(w, h, &src).unwrap());
    let output: usize = mips.mips.materialized_bytes();
    assert!(peak < output + output / 8, "peak {peak} bytes for {output} bytes of mips");
}

/// Built a slice at a time, as on the browser's main thread, the chain is the same.
#[test]
fn a_mip_chain_built_in_slices_matches_one_built_whole() {
    for (w, h) in [(1, 1), (3, 1), (17, 9), (64, 64), (257, 131)] {
        let src = synthetic(w, h);
        let whole = mip_chain(w, h, &src).unwrap().mips;
        for budget in [1, 7, 100, 5000] {
            let mut steps = mips::MipSteps::new(w, h, &src).unwrap();
            let mut slices = 1;
            while !steps.step(budget) { slices += 1; }
            let sliced = steps.finish().mips;
            assert_eq!(sliced.len(), whole.len(), "{w}x{h} by {budget}: mip count");
            for level in 0..whole.len() {
                let (s, o) = (&sliced[level], &whole[level]);
                assert!((s.width, s.height, &s.pixels) == (o.width, o.height, &o.pixels), "{w}x{h} by {budget}: mip {level} differs");
            }
            if h >= 4 && budget == 1 { assert!(slices > 1, "{w}x{h}: one row per slice takes several"); }
        }
    }
}

/// Varied opaque RGB8 gradients and hashed noise for downsampling parity tests.
fn synthetic_rgb(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0xc2b2_ae35) >> 24;
            out.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, n as u8]);
        }
    }
    out
}

#[test]
fn downsample_rgb_to_rgba_matches_rgba_byte_for_byte_and_validates_inputs() {
    let cases = [
        ((1, 1), (1, 1)),
        ((3, 1), (2, 1)),
        ((1, 7), (1, 3)),
        ((17, 9), (5, 3)),
        ((64, 64), (17, 17)),
        ((257, 131), (48, 24)),
        ((300, 1), (32, 1)),
        ((16, 12), (16, 12)),
    ];
    for ((w, h), (nw, nh)) in cases {
        let rgb = synthetic_rgb(w, h);
        let rgba: Vec<u8> = rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let (gw, gh, got) = mips::downsample_rgb_to_rgba(w, h, &rgb, nw, nh).unwrap();
        let (ww, wh, want) = mips::downsample_rgba_to(w, h, rgba, nw, nh).unwrap();
        assert_eq!((gw, gh), (ww, wh));
        assert_eq!(got, want, "{w}x{h} -> {nw}x{nh}: RGB->RGBA must match RGBA->RGBA byte-for-byte");
        assert!(got.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "{w}x{h} -> {nw}x{nh}: alpha must be 255");
    }

    assert!(mips::downsample_rgb_to_rgba(0, 4, &[], 1, 1).is_err());
    assert!(mips::downsample_rgb_to_rgba(4, 4, &[0; 12], 2, 2).is_err());
    assert!(mips::downsample_rgb_to_rgba(4, 4, &[0; 48], 0, 2).is_err());
    assert!(mips::downsample_rgb_to_rgba(4, 4, &[0; 48], MAX_SIDE + 1, 2).is_err());
}

#[test]
fn downsample_rgb_to_rgba_and_decode_scaled_avoid_full_size_rgba_allocation() {
    let (w, h) = (1024u32, 1024u32);
    let rgb = synthetic_rgb(w, h);
    let full_rgba_bytes = (w as usize) * (h as usize) * 4;

    // Direct RGB->RGBA downsampling allocates only the downsampled output and tiny row/span scratch.
    let ((nw, nh, scaled), direct_peak) = peak(|| mips::downsample_rgb_to_rgba(w, h, &rgb, 64, 64).unwrap());
    assert_eq!((nw, nh), (64, 64));
    assert!(scaled.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    assert!(
        direct_peak < 128 * 1024,
        "direct RGB->RGBA downsample peaked at {direct_peak} bytes (full RGBA would be {full_rgba_bytes})",
    );

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        // Encode a 1024x1024 opaque RGB8 JPEG (3 MiB RGB8; expanding to RGBA8 alongside it would
        // spike peak live heap past 7 MiB).
        let jpeg = crate::test_fixtures::encode_jpeg_rgb(w, h, &rgb, 85, None);

        let (dec, scaled_peak) = peak(|| decode_scaled(&jpeg, 64).unwrap());
        assert_eq!((dec.mips[0].width, dec.mips[0].height), (64, 64));
        assert!(dec.mips[0].pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let full_rgb_plus_rgba = (w as usize) * (h as usize) * (3 + 4);
        assert!(
            scaled_peak < (w as usize) * (h as usize) * 5,
            "decode_scaled on 1024x1024 RGB JPEG peaked at {scaled_peak} bytes (full RGB+RGBA would be >= {full_rgb_plus_rgba})",
        );

        // Lossless opaque RGB8 PNG through decode_scaled matches RGBA8 PNG byte-for-byte.
        let (pw, ph) = (64u32, 48u32);
        let small_rgb = synthetic_rgb(pw, ph);
        let small_rgba: Vec<u8> = small_rgb.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect();
        let rgb_png = crate::test_fixtures::encode_png_rgb(pw, ph, &small_rgb, None);
        let rgba_png = crate::test_fixtures::encode_png_rgba(pw, ph, &small_rgba, None);
        let from_rgb = decode_scaled(&rgb_png, 20).unwrap();
        let from_rgba = decode_scaled(&rgba_png, 20).unwrap();
        assert_eq!((from_rgb.mips[0].width, from_rgb.mips[0].height), (from_rgba.mips[0].width, from_rgba.mips[0].height));
        assert_eq!(from_rgb.mips[0].pixels, from_rgba.mips[0].pixels);
    }
}

#[test]
fn u16_srgb_lut_matches_exact_f32_across_all_65536_values_and_alpha_caps() {
    for v in 0..=u16::MAX {
        let got = mips::srgb_encode_u16(v, 255);
        let want = byte(srgb_encode(v as f32 / 65535.0));
        assert_eq!(got, want, "u16 encode mismatch at linear {v}");
        assert_eq!(mips::srgb_encode_u16(v, 0), 0, "alpha 0 must emit 0 at linear {v}");
    }
    assert_eq!(mips::srgb_decode_u16(0), 0);
    assert_eq!(mips::srgb_decode_u16(255), u16::MAX);
    for b in 0..=255u8 {
        assert_eq!(mips::srgb_encode_u16(mips::srgb_decode_u16(b), 255), b, "sRGB byte {b} must round-trip");
        assert_eq!(
            mips::srgb_encode_u16(u16::MAX, b),
            mips::srgb_encode_u16(u16::from(b) * 257, 255),
            "alpha cap at a={b} must match exact u16 alpha",
        );
    }
}

/// Byte-per-level `f32` mip-chain reference (the exact `f32` algorithm the `u16` 2×2 path
/// replaces): premultiplies mip 0, filters mip 1 from straight source, and filters each later
/// level from the quantized bytes of the level above it.
fn reference_f32_per_level(width: u32, height: u32, bytes: &[u8]) -> Vec<Mip> {
    let encode_premul = |r: f32, g: f32, b: f32, a_f: f32| -> [u8; 4] {
        let a = byte(a_f);
        let cap = a as f32 / 255.0;
        [
            byte(srgb_encode(r.clamp(0.0, cap))),
            byte(srgb_encode(g.clamp(0.0, cap))),
            byte(srgb_encode(b.clamp(0.0, cap))),
            a,
        ]
    };
    let top: Vec<u8> = bytes.as_chunks::<4>().0.iter().flat_map(|p| {
        if p[3] == 255 { return *p; }
        let a = p[3] as f32 / 255.0;
        encode_premul(
            srgb_decode(p[0] as f32 / 255.0) * a,
            srgb_decode(p[1] as f32 / 255.0) * a,
            srgb_decode(p[2] as f32 / 255.0) * a,
            a,
        )
    }).collect();
    let mut mips = vec![Mip { width, height, pixels: top.into_boxed_slice() }];
    loop {
        let last = mips.last().unwrap();
        let (w, h) = (last.width, last.height);
        if w == 1 && h == 1 { break; }
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let is_mip1 = mips.len() == 1;
        let src = if is_mip1 { bytes } else { last.pixels.as_ref() }.as_chunks::<4>().0;
        let linear = |p: &[u8; 4]| -> [f32; 4] {
            let a = p[3] as f32 / 255.0;
            if is_mip1 {
                [srgb_decode(p[0] as f32 / 255.0) * a, srgb_decode(p[1] as f32 / 255.0) * a, srgb_decode(p[2] as f32 / 255.0) * a, a]
            } else {
                [srgb_decode(p[0] as f32 / 255.0), srgb_decode(p[1] as f32 / 255.0), srgb_decode(p[2] as f32 / 255.0), a]
            }
        };
        let mut pixels = Vec::with_capacity((nw * nh * 4) as usize);
        for y in 0..nh { for x in 0..nw {
            let (x0, x1) = (x as f32 * w as f32 / nw as f32, (x + 1) as f32 * w as f32 / nw as f32);
            let (y0, y1) = (y as f32 * h as f32 / nh as f32, (y + 1) as f32 * h as f32 / nh as f32);
            let mut sum = [0.0; 4];
            for sy in y0.floor() as u32..(y1.ceil() as u32).min(h) {
                for sx in x0.floor() as u32..(x1.ceil() as u32).min(w) {
                    let weight = (((sx + 1) as f32).min(x1) - (sx as f32).max(x0))
                        * (((sy + 1) as f32).min(y1) - (sy as f32).max(y0));
                    let p = linear(&src[(sy * w + sx) as usize]);
                    for c in 0..4 { sum[c] += p[c] * weight; }
                }
            }
            let area = (x1 - x0) * (y1 - y0);
            pixels.extend_from_slice(&encode_premul(sum[0] / area, sum[1] / area, sum[2] / area, sum[3] / area));
        }}
        mips.push(Mip { width: nw, height: nh, pixels: pixels.into_boxed_slice() });
    }
    mips
}

#[test]
fn u16_even_2x2_mip_chain_matches_f32_reference_for_power_of_two_and_mixed_chains() {
    for (w, h) in [(2, 2), (4, 4), (12, 12), (20, 12), (128, 64), (256, 256)] {
        let src = synthetic(w, h);
        let got = mip_chain(w, h, &src).unwrap().mips;
        let want = reference_f32_per_level(w, h, &src);
        assert_eq!(got.len(), want.len(), "{w}x{h}: mip count");
        for (level, r) in want.iter().enumerate() {
            let g = &got[level];
            assert_eq!((g.width, g.height), (r.width, r.height), "{w}x{h} mip {level}: size");
            let worst = g.pixels.iter().zip(r.pixels.iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 1, "{w}x{h} mip {level}: off by {worst} vs f32 per-level reference");
            for (i, p) in g.pixels.as_chunks::<4>().0.iter().enumerate() {
                assert!(
                    p[3] > 0 || p[..3] == [0, 0, 0],
                    "{w}x{h} mip {level} pixel {i}: clear pixel emitted light {p:?}",
                );
            }
        }
    }
    // Sliced execution through the u16 fast path produces byte-identical mips.
    for (w, h) in [(12, 12), (64, 64)] {
        let src = synthetic(w, h);
        let whole = mip_chain(w, h, &src).unwrap().mips;
        for budget in [1, 17] {
            let mut steps = mips::MipSteps::new(w, h, &src).unwrap();
            while !steps.step(budget) {}
            let sliced = steps.finish().mips;
            for level in 0..whole.len() {
                let (s, o) = (&sliced[level], &whole[level]);
                assert_eq!((s.width, s.height, &s.pixels), (o.width, o.height, &o.pixels), "{w}x{h} budget {budget} mip {level}");
            }
        }
    }
}

#[test]
fn u16_2x2_premultiplied_and_straight_alpha_edge_cases() {
    // Opaque black/white 2×2 checkerboard averages in linear light (~0.5 -> sRGB 188, not 128).
    let checker = [
        0, 0, 0, 255, 255, 255, 255, 255,
        255, 255, 255, 255, 0, 0, 0, 255,
    ];
    let mips = mip_chain(2, 2, &checker).unwrap().mips;
    assert_eq!(mips[1].pixels.as_ref(), [188, 188, 188, 255]);

    // Straight-alpha mip 1 premultiplies once: transparent green pixels cannot bleed green.
    let edge = [
        255, 0, 0, 255, 0, 255, 0, 0,
        0, 255, 0, 0, 0, 255, 0, 0,
    ];
    let edge_mips = mip_chain(2, 2, &edge).unwrap().mips;
    assert_eq!(edge_mips[1].pixels[3], 64);
    assert_eq!(edge_mips[1].pixels[1], 0);
    assert_eq!(edge_mips[1].pixels[2], 0);
    assert!(edge_mips[1].pixels[0].abs_diff(byte(srgb_encode(0.25))) <= 1);

    // Alpha rounding to 0 (sum_a = 1 -> (1 + 2) >> 2 = 0) must emit [0, 0, 0, 0].
    let sub_alpha = [
        255, 255, 255, 1, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    let sub_mips = mip_chain(2, 2, &sub_alpha).unwrap().mips;
    assert_eq!(sub_mips[1].pixels.as_ref(), [0, 0, 0, 0]);

    // Multi-level 4×4 -> 2×2 -> 1×1 exercises both straight (mip 1) and premul (mip 2) u16 paths.
    let mut quad = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u8 {
        for x in 0..4u8 {
            let px = match (x < 2, y < 2) {
                (true, true) => [240, 60, 20, 255],
                (false, true) => [20, 180, 250, 128],
                (true, false) => [255, 255, 255, 2],
                (false, false) => [0, 255, 0, 0],
            };
            quad.extend_from_slice(&px);
        }
    }
    let got = mip_chain(4, 4, &quad).unwrap().mips;
    let want = reference(4, 4, &quad);
    assert_eq!(got.len(), 3);
    for (level, r) in want.iter().enumerate() {
        let g = &got[level];
        let worst = g.pixels.iter().zip(r.pixels.iter()).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 1, "4x4 quad mip {level}: off by {worst}");
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn image_mip_accessors_zero_copy_selection_gamut_and_lifecycle() {
    use std::sync::mpsc;
    use crate::pixels::ImageAtlas;

    let cache = ImageCache::new(Arc::new(|| {}));

    // Pending image reports 0 mips and None for all mip accessors.
    let (gate_tx, gate_rx) = mpsc::channel();
    let pending = cache.request(
        [0x61; 32],
        crate::cache::SvgFontSnapshot::empty(),
        Input::Gated(Box::new(Input::Rgba(4, 4, Arc::from(vec![255u8; 4 * 4 * 4]))), gate_rx),
    );
    assert_eq!(pending.mip_count(), 0);
    assert_eq!(pending.mip_level_for([4.0, 4.0]), None);
    assert_eq!(pending.with_mip(0, |w, h, _| (w, h)), None);
    assert_eq!(pending.mip_to_rgba(0), None);
    gate_tx.send(()).unwrap();
    assert_eq!(pending.wait(), Ok([4, 4]));
    assert_eq!(pending.mip_count(), 3);

    // Failed image also reports 0 mips and None.
    let broken = cache.load(b"not an image".as_slice());
    assert!(broken.wait().is_err());
    assert_eq!(broken.mip_count(), 0);
    assert_eq!(broken.mip_level_for([1.0, 1.0]), None);
    assert_eq!(broken.with_mip(0, |w, h, _| (w, h)), None);
    assert_eq!(broken.mip_to_rgba(0), None);

    // Rectangular 16x8 image: levels 16x8, 8x4, 4x2, 2x1, 1x1; zero-copy pointer stability;
    // exact byte sum matches decoded_bytes(); selection matches ImageAtlas::place.
    let rect = cache.rgba(16, 8, [120u8, 180, 240, 255].repeat(16 * 8));
    assert_eq!(rect.wait(), Ok([16, 8]));
    assert_eq!(rect.mip_count(), 5);
    let expected_dims = [(16, 8), (8, 4), (4, 2), (2, 1), (1, 1)];
    let mut byte_sum = 0usize;
    let raw_decoded = rect.decoded().unwrap().unwrap();
    for (level, &(ew, eh)) in expected_dims.iter().enumerate() {
        let (w, h, len, ptr) = rect.with_mip(level, |w, h, b| (w, h, b.len(), b.as_ptr())).unwrap();
        assert_eq!((w, h), (ew, eh));
        assert_eq!(len, (ew * eh * 4) as usize);
        assert_eq!(ptr, raw_decoded.mips[level].pixels.as_ptr(), "with_mip must borrow zero-copy");
        byte_sum += len;
    }
    assert_eq!(byte_sum, rect.decoded_bytes());
    assert_eq!(rect.with_mip(5, |w, h, _| (w, h)), None);
    assert_eq!(rect.mip_to_rgba(5), None);

    let mut atlas = ImageAtlas::default();
    let probes = [
        [32.0, 16.0],
        [16.0, 8.0],
        [9.0, 4.0],
        [8.0, 4.1],
        [8.0, 4.0],
        [4.0, 2.0],
        [4.0, 1.0],
        [2.0, 1.0],
        [1.0, 1.0],
        [0.0, 0.0],
        [-5.0, 0.25],
        [f32::INFINITY, f32::INFINITY],
        [f32::NEG_INFINITY, 0.0],
        [f32::NAN, f32::NAN],
        [f32::NAN, 4.0],
    ];
    for drawn in probes {
        let level = rect.mip_level_for(drawn).unwrap();
        let mip_dims = rect.with_mip(level, |w, h, _| [w, h]).unwrap();
        let placed = atlas.place(rect.pixels(), drawn).unwrap();
        assert_eq!([placed.rect[2], placed.rect[3]], mip_dims, "drawn = {drawn:?}");
    }
    assert_eq!(rect.mip_level_for([32.0, 16.0]), Some(0));
    assert_eq!(rect.mip_level_for([9.0, 4.0]), Some(0));
    assert_eq!(rect.mip_level_for([8.0, 4.0]), Some(1));
    assert_eq!(rect.mip_level_for([4.0, 1.0]), Some(2));
    assert_eq!(rect.mip_level_for([2.0, 1.0]), Some(3));
    assert_eq!(rect.mip_level_for([1.0, 1.0]), Some(4));
    assert_eq!(rect.mip_level_for([0.0, 0.0]), Some(4));
    assert_eq!(rect.mip_level_for([f32::NAN, f32::NAN]), Some(4));
    assert_eq!(rect.mip_level_for([f32::NAN, 4.0]), Some(1));

    // Odd 7x5 and 1x1 dimensions.
    let odd = cache.rgba(7, 5, [200u8, 100, 50, 255].repeat(7 * 5));
    assert_eq!(odd.wait(), Ok([7, 5]));
    assert_eq!(odd.mip_count(), 3);
    assert_eq!(odd.with_mip(1, |w, h, _| (w, h)), Some((3, 2)));
    assert_eq!(odd.mip_level_for([4.0, 2.0]), Some(0));
    assert_eq!(odd.mip_level_for([3.0, 2.0]), Some(1));
    assert_eq!(odd.mip_level_for([1.0, 1.0]), Some(2));
    let one = cache.rgba(1, 1, vec![10, 20, 30, 255]);
    assert_eq!(one.wait(), Ok([1, 1]));
    assert_eq!(one.mip_count(), 1);
    assert_eq!(one.mip_level_for([100.0, 100.0]), Some(0));

    // Linear-premultiplied encoding in with_mip vs straight-alpha sRGB in mip_to_rgba.
    let translucent = cache.rgba(2, 2, [255u8, 255, 255, 128].repeat(4));
    assert_eq!(translucent.wait(), Ok([2, 2]));
    assert_eq!(translucent.with_mip(0, |_, _, b| [b[0], b[1], b[2], b[3]]), Some([188, 188, 188, 128]));
    assert_eq!(translucent.with_mip(1, |w, h, b| (w, h, b.to_vec())), Some((1, 1, vec![188, 188, 188, 128])));
    assert_eq!(translucent.mip_to_rgba(0), translucent.to_rgba());
    assert_eq!(translucent.mip_to_rgba(1), Some((1, 1, vec![255, 255, 255, 128])));

    let transparent = cache.rgba(2, 2, [255u8, 128, 64, 0].repeat(4));
    assert_eq!(transparent.wait(), Ok([2, 2]));
    assert_eq!(transparent.with_mip(1, |_, _, b| b.to_vec()), Some(vec![0, 0, 0, 0]));
    assert_eq!(transparent.mip_to_rgba(1), Some((1, 1, vec![0, 0, 0, 0])));

    // Display P3 cICP PNG: with_mip preserves raw P3 primaries, mip_to_rgba converts to clamped sRGB.
    let p3_pixel = [200u8, 120, 60, 255];
    let png = crate::test_fixtures::encode_png_solid(4, 4, p3_pixel);
    let ihdr_len = u32::from_be_bytes(png[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let cicp = [12u8, 13, 0, 1];
    let mut crc = !0u32;
    for &b in b"cICP".iter().chain(cicp.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    let mut p3_png = Vec::with_capacity(png.len() + 16);
    p3_png.extend_from_slice(&png[..split]);
    p3_png.extend_from_slice(&4u32.to_be_bytes());
    p3_png.extend_from_slice(b"cICP");
    p3_png.extend_from_slice(&cicp);
    p3_png.extend_from_slice(&(!crc).to_be_bytes());
    p3_png.extend_from_slice(&png[split..]);

    let p3_img = cache.load(p3_png);
    assert_eq!(p3_img.wait(), Ok([4, 4]));
    assert_eq!(p3_img.gamut(), ColorGamut::DisplayP3);
    assert_eq!(p3_img.with_mip(0, |_, _, b| [b[0], b[1], b[2], b[3]]), Some(p3_pixel));
    assert_eq!(p3_img.with_mip(2, |w, h, b| (w, h, b.to_vec())), Some((1, 1, p3_pixel.to_vec())));
    assert_eq!(p3_img.mip_to_rgba(0), p3_img.to_rgba());
    let expected_srgb = mips::straight_rgba_for_gamut(&p3_pixel, ColorGamut::DisplayP3);
    assert_ne!(expected_srgb, p3_pixel, "fixture color should shift under P3 -> sRGB");
    assert_eq!(p3_img.mip_to_rgba(2), Some((1, 1, expected_srgb)));

    // 2x-supersampled SVG: mip 0 is the decoded raster (32x16), unlike to_rgba() (16x8).
    #[cfg(feature = "svg")]
    {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8"><rect width="16" height="8" fill="#000"/></svg>"##;
        let svg_img = cache.load(&svg[..]);
        assert_eq!(svg_img.wait(), Ok([32, 16]));
        assert_eq!(svg_img.to_rgba().map(|(w, h, _)| (w, h)), Some((16, 8)));
        assert_eq!(svg_img.with_mip(0, |w, h, _| (w, h)), Some((32, 16)));
        assert_eq!(svg_img.mip_to_rgba(0).map(|(w, h, _)| (w, h)), Some((32, 16)));
        assert_eq!(svg_img.mip_to_rgba(1).map(|(w, h, _)| (w, h)), Some((16, 8)));
    }

    // Animated GIF: mip accessors inspect frame 0's mip chain.
    let gif = crate::test_fixtures::encode_gif_solid_frames(
        4,
        4,
        &[([255, 0, 0, 255], 100), ([0, 0, 255, 255], 100)],
        false,
    );
    let anim = cache.load(gif);
    assert_eq!(anim.wait(), Ok([4, 4]));
    assert!(anim.is_animated());
    assert_eq!(anim.mip_count(), 3);
    // Before downscaled access, both frames retain only mip 0 (4x4x4 = 64 B each).
    assert_eq!(anim.decoded_bytes(), 4 * 4 * 4 * 2);
    assert_eq!(anim.with_mip(2, |w, h, b| (w, h, b.to_vec())), Some((1, 1, vec![255, 0, 0, 255])));
    assert_eq!(anim.mip_to_rgba(2), Some((1, 1, vec![255, 0, 0, 255])));
    let f0_bytes: usize = (0..anim.mip_count()).map(|l| anim.with_mip(l, |_, _, b| b.len()).unwrap()).sum();
    // Frame 0 materialized sub-mips (84 B); frame 1 still retains mip 0 only (64 B).
    assert_eq!(anim.decoded_bytes(), f0_bytes + 4 * 4 * 4);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn lazy_sub_mips_save_ram_at_unit_scale_and_sync_image_caches_gauge() {
    use crate::pixels::{Backing, ImageAtlas};

    assert_eq!(IMAGE_CACHES_GAUGE.name(), "rune.image.caches");
    assert_eq!(IMAGE_CACHES_GAUGE.kind(), procwatch::GaugeKind::Heap);

    let cache = ImageCache::new(Arc::new(|| {}));

    // 1. Opaque 128x128 image (<= 1024x1024): mip 0 only until downscaled draw (< 0.5x).
    let mut opaque_src = synthetic(128, 128);
    for px in opaque_src.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    let img = cache.rgba(128, 128, opaque_src.clone());
    assert_eq!(img.wait(), Ok([128, 128]));

    let mip0_bytes = 128 * 128 * 4;
    let decoded = img.decoded().unwrap().unwrap();
    assert!(!decoded.mips.has_sub_mips(), "opaque decode must not eagerly allocate sub-mips");
    assert_eq!(img.decoded_bytes(), mip0_bytes);
    assert_eq!(img.mip_count(), 8);
    assert_eq!(img.mip_level_for([128.0, 128.0]), Some(0));
    assert!(!decoded.mips.has_sub_mips(), "mip_count / mip_level_for must not allocate sub-mips");

    // 1:1 draw through ImageAtlas keeps sub-mips unallocated.
    let mut atlas = ImageAtlas::default();
    let placed_1x = atlas.place(img.pixels(), [128.0, 128.0]).unwrap();
    assert_eq!([placed_1x.rect[2], placed_1x.rect[3]], [128, 128]);
    assert!(!decoded.mips.has_sub_mips(), "1:1 draw must keep sub-mips unallocated");
    assert_eq!(img.decoded_bytes(), mip0_bytes);

    let cache_map_bytes = cache.entries.lock().unwrap().gauge_bytes();
    let atlas_bytes_cpu = atlas.gauge_bytes();
    if procwatch::gauges_enabled() {
        assert!(cache_map_bytes > 0);
        assert!(atlas_bytes_cpu >= atlas.cpu_bytes() && atlas_bytes_cpu > 0);
        assert!(
            procwatch::gauges().iter().any(|(n, _)| *n == "rune.image.caches"),
            "rune.image.caches must register in procwatch::gauges()"
        );
        assert!(IMAGE_CACHES_GAUGE.get() >= (mip0_bytes + cache_map_bytes + atlas_bytes_cpu) as i64);
    }

    // Switching atlas to Backing::Gpu drops CPU page shadow and updates atlas lease.
    atlas.set_backing(Backing::Gpu);
    if procwatch::gauges_enabled() {
        assert!(atlas.gauge_bytes() < atlas_bytes_cpu, "Backing::Gpu must release page.data from lease");
    }

    // First downscaled draw (< 0.5x) in Cpu mode lazily materializes sub-mips matching MipSteps bit-exact.
    atlas.set_backing(Backing::Cpu);
    let placed_half = atlas.place(img.pixels(), [64.0, 64.0]).unwrap();
    assert_eq!([placed_half.rect[2], placed_half.rect[3]], [64, 64]);
    assert!(decoded.mips.has_sub_mips(), "downscaled draw must materialize sub-mips");
    let full_bytes = mips::mip_chain_bytes(128, 128);
    assert!(full_bytes > mip0_bytes + mip0_bytes / 4, "sub-mips account for ~33% pixel RAM");
    assert_eq!(img.decoded_bytes(), full_bytes);

    let mut steps = mips::MipSteps::new(128, 128, &opaque_src).unwrap();
    while !steps.step(usize::MAX) {}
    let eager = steps.finish();
    for lv in 0..decoded.mips.len() {
        assert_eq!(decoded.mips[lv].pixels, eager.mips[lv].pixels, "opaque lazy mip {lv} parity");
    }

    // 2. Translucent 128x128 image: eager straight-alpha mip 1 + lazy mip 2+, bit-identical to MipSteps.
    let trans_src = synthetic(128, 128);
    let trans = cache.rgba(128, 128, trans_src.clone());
    assert_eq!(trans.wait(), Ok([128, 128]));
    let trans_dec = trans.decoded().unwrap().unwrap();
    assert!(!trans_dec.mips.has_sub_mips(), "translucent decode defers mip 2+ lazily");
    assert_eq!(trans.decoded_bytes(), 128 * 128 * 4 + 64 * 64 * 4);
    let _ = atlas.place(trans.pixels(), [32.0, 32.0]).unwrap();
    assert!(trans_dec.mips.has_sub_mips(), "level >= 2 draw materializes mip 2+");
    assert_eq!(trans.decoded_bytes(), full_bytes);
    let mut t_steps = mips::MipSteps::new(128, 128, &trans_src).unwrap();
    while !t_steps.step(usize::MAX) {}
    let t_eager = t_steps.finish();
    for lv in 0..trans_dec.mips.len() {
        assert_eq!(trans_dec.mips[lv].pixels, t_eager.mips[lv].pixels, "translucent mip {lv} bit-exact parity");
    }

    // 3. Huge image (> 512x512 px): sub-mips stay lazy on decode and materialize on first access.
    let huge = mip_chain(1025, 1025, &vec![255u8; 1025 * 1025 * 4]).unwrap();
    assert!(!huge.mips.has_sub_mips(), ">512x512 opaque image must defer sub-mips lazily on decode");
    assert_eq!(huge.mips.len(), mips::mip_count_for(1025, 1025));
    assert!(huge.mips.get(1).is_some(), "requesting mip 1 must lazily build sub-mips");
    assert!(huge.mips.has_sub_mips(), "sub-mips must be materialized after get(1)");
    drop(huge);

    // Clearing atlas zeroes its lease; dropping images + cache keeps gauge non-negative.
    assert!(atlas.clear());
    assert_eq!(atlas.gauge_bytes(), 0);
    drop(atlas);
    drop(trans);
    drop(img);
    drop(cache);
    if procwatch::gauges_enabled() {
        assert!(IMAGE_CACHES_GAUGE.get() >= 0);
    }
}

/// Reference scalar `f64` linear-premultiplied area downsampler for validating the 15-bit
/// fixed-point + strip dyadic `2×` resampler within `<= 1` LSB.
fn reference_f64_area_downsample(w: u32, h: u32, src: &[u8], nw: u32, nh: u32, opaque: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    let wf = f64::from(w);
    let hf = f64::from(h);
    let nwf = f64::from(nw);
    let nhf = f64::from(nh);
    let src_px = src.as_chunks::<4>().0;
    let dec = mips::srgb_decode_lut();
    for y in 0..nh {
        let y0 = (f64::from(y) * hf / nhf).min(hf);
        let y1 = if y + 1 == nh { hf } else { (f64::from(y + 1) * hf / nhf).min(hf) };
        let sy_start = y0.floor() as u32;
        let sy_end = (y1.ceil() as u32).min(h);
        for x in 0..nw {
            let x0 = (f64::from(x) * wf / nwf).min(wf);
            let x1 = if x + 1 == nw { wf } else { (f64::from(x + 1) * wf / nwf).min(wf) };
            let sx_start = x0.floor() as u32;
            let sx_end = (x1.ceil() as u32).min(w);
            let mut sum = [0.0f64; 4];
            for sy in sy_start..sy_end {
                let wy = (f64::from(sy + 1).min(y1) - f64::from(sy).max(y0)).max(0.0);
                for sx in sx_start..sx_end {
                    let wx = (f64::from(sx + 1).min(x1) - f64::from(sx).max(x0)).max(0.0);
                    let wt = wx * wy;
                    let p = src_px[(sy * w + sx) as usize];
                    let aw = if opaque { wt } else { (f64::from(p[3]) / 255.0) * wt };
                    sum[0] += f64::from(dec[p[0] as usize]) * aw;
                    sum[1] += f64::from(dec[p[1] as usize]) * aw;
                    sum[2] += f64::from(dec[p[2] as usize]) * aw;
                    sum[3] += aw;
                }
            }
            if opaque {
                let inv = if sum[3] > 0.0 { 1.0 / sum[3] } else { 0.0 };
                out.extend_from_slice(&[
                    mips::srgb_encode_straight((sum[0] * inv) as f32),
                    mips::srgb_encode_straight((sum[1] * inv) as f32),
                    mips::srgb_encode_straight((sum[2] * inv) as f32),
                    255,
                ]);
            } else {
                let area = (x1 - x0).max(f64::EPSILON) * (y1 - y0).max(f64::EPSILON);
                let a = byte((sum[3] / area) as f32);
                if a == 0 || sum[3] <= 0.0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let inv = 1.0 / sum[3];
                    out.extend_from_slice(&[
                        mips::srgb_encode_straight((sum[0] * inv) as f32),
                        mips::srgb_encode_straight((sum[1] * inv) as f32),
                        mips::srgb_encode_straight((sum[2] * inv) as f32),
                        a,
                    ]);
                }
            }
        }
    }
    out
}

#[test]
fn fixed_point_and_dyadic_downsample_matches_f64_reference_within_one_lsb() {
    let cases = [
        // Odd dimensions & arbitrary aspect ratios.
        ((37u32, 23u32), (11u32, 7u32)),
        ((257, 131), (48, 24)),
        ((99, 71), (19, 13)),
        ((300, 1), (32, 1)),
        // >4x exact dyadic and mixed dyadic+fractional downscales.
        ((256, 256), (16, 16)),
        ((512, 256), (64, 32)),
        ((192, 108), (32, 18)),
        ((300, 200), (37, 25)),
    ];
    let mut seed = 0x1234_5678u32;
    let mut next_byte = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };

    for ((w, h), (nw, nh)) in cases {
        let mut opaque_rgba = Vec::with_capacity(w as usize * h as usize * 4);
        let mut opaque_rgb = Vec::with_capacity(w as usize * h as usize * 3);
        let mut trans_rgba = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                let (r, g, b) = (next_byte(), next_byte(), next_byte());
                let a = if (x + y) % 5 == 0 {
                    0
                } else if x % 7 == 0 {
                    1
                } else {
                    next_byte()
                };
                opaque_rgba.extend_from_slice(&[r, g, b, 255]);
                opaque_rgb.extend_from_slice(&[r, g, b]);
                trans_rgba.extend_from_slice(&[r, g, b, a]);
            }
        }

        // Opaque RGBA + RGB vs reference f64.
        let ref_op = reference_f64_area_downsample(w, h, &opaque_rgba, nw, nh, true);
        let (_, _, got_op_rgba) = mips::downsample_rgba_to(w, h, opaque_rgba.clone(), nw, nh).unwrap();
        let (_, _, got_op_rgb) = mips::downsample_rgb_to_rgba(w, h, &opaque_rgb, nw, nh).unwrap();
        assert_eq!(got_op_rgba, got_op_rgb, "{w}x{h}->{nw}x{nh}: opaque RGBA and RGB must match byte-for-byte");
        let max_op = ref_op.iter().zip(&got_op_rgba).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_op <= 1, "{w}x{h}->{nw}x{nh}: opaque max LSB diff {max_op} > 1");

        // Semi-transparent premultiplied RGBA vs reference f64.
        let ref_tr = reference_f64_area_downsample(w, h, &trans_rgba, nw, nh, false);
        let (_, _, got_tr) = mips::downsample_rgba_to(w, h, trans_rgba.clone(), nw, nh).unwrap();
        let max_tr = ref_tr.iter().zip(&got_tr).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_tr <= 1, "{w}x{h}->{nw}x{nh}: translucent max LSB diff {max_tr} > 1");

        // RowDownsampler (RGB & RGBA) vs reference f64.
        let mut row_rgb = crate::scaled::RowDownsampler::new(w, h, nw, nh, true).unwrap();
        for y in 0..h as usize {
            row_rgb.push_rgb_row(&opaque_rgb[y * w as usize * 3..(y + 1) * w as usize * 3]).unwrap();
        }
        let (_, _, got_row_rgb) = row_rgb.finish().unwrap();
        let max_row_rgb = ref_op.iter().zip(&got_row_rgb).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_row_rgb <= 1, "{w}x{h}->{nw}x{nh}: RowDownsampler RGB max LSB diff {max_row_rgb} > 1");

        let mut row_rgba = crate::scaled::RowDownsampler::new(w, h, nw, nh, false).unwrap();
        for y in 0..h as usize {
            row_rgba.push_rgba_row(&trans_rgba[y * w as usize * 4..(y + 1) * w as usize * 4]).unwrap();
        }
        let (_, _, got_row_rgba) = row_rgba.finish().unwrap();
        let max_row_rgba = ref_tr.iter().zip(&got_row_rgba).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
        assert!(max_row_rgba <= 1, "{w}x{h}->{nw}x{nh}: RowDownsampler RGBA max LSB diff {max_row_rgba} > 1");
    }
}

#[test]
fn mid_decode_alive_cancellation_aborts_downsample_area_and_mip_chain() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Non-dyadic translucent downsample aborts after a few rows when alive flips false.
    let (w, h, nw, nh) = (257u32, 193u32, 96u32, 96u32);
    let trans = vec![120u8; w as usize * h as usize * 4];
    let polls = AtomicUsize::new(0);
    let aborted = mips::downsample_rgba_to_with_max_source_alive(w, h, trans, nw, nh, MAX_SIDE, &|| {
        polls.fetch_add(1, Ordering::SeqCst) < 2
    });
    assert!(aborted.is_none(), "downsample_rgba_to_with_max_source_alive must abort mid-resample");
    assert_eq!(polls.load(Ordering::SeqCst), 3);

    // 2. Dyadic opaque RGB downsample aborts mid-strip when alive flips false.
    let rgb = vec![180u8; 256 * 256 * 3];
    let dyadic_polls = AtomicUsize::new(0);
    let dyadic_aborted = mips::downsample_rgb_to_rgba_with_max_source_alive(
        256,
        256,
        &rgb,
        64,
        64,
        MAX_SIDE,
        &|| dyadic_polls.fetch_add(1, Ordering::SeqCst) < 3,
    );
    assert!(dyadic_aborted.is_none(), "dyadic RGB downsample must abort cleanly");
    assert_eq!(dyadic_polls.load(Ordering::SeqCst), 4);

    // 3. Large eager mip_chain_with_options_alive (>512x512) aborts mid-build cleanly.
    let big = vec![200u8; 600 * 600 * 4];
    let mip_polls = AtomicUsize::new(0);
    let mip_aborted = mips::mip_chain_with_options_alive(
        600,
        600,
        &big,
        None,
        ColorGamut::Srgb,
        true,
        &|| mip_polls.fetch_add(1, Ordering::SeqCst) < 3,
    );
    assert!(mip_aborted.is_none(), "mip_chain_with_options_alive must abort mid-build");
    assert!(mip_polls.load(Ordering::SeqCst) <= 5);
}

#[test]
fn fixed_point_high_ratio_and_dyadic_linear_u16_avoid_periodic_and_srgb_rounding_bias() {
    // 1. High-ratio 6144x1 repeating [0, 255, 0] -> 1x1: exact linear mean is 1/3 -> sRGB 156.
    // Lower-precision 15-bit weights beat with period 3 (producing 165); 24-bit weights stay exact.
    let mut wide_rgba = Vec::with_capacity(6144 * 4);
    let mut wide_rgb = Vec::with_capacity(6144 * 3);
    let mut wide_trans = Vec::with_capacity(6144 * 4);
    for x in 0..6144u32 {
        let v = if x % 3 == 1 { 255 } else { 0 };
        let a = if x % 3 == 1 { 1 } else { 255 };
        wide_rgba.extend_from_slice(&[v, v, v, 255]);
        wide_rgb.extend_from_slice(&[v, v, v]);
        wide_trans.extend_from_slice(&[v, v, v, a]);
    }
    let ref_wide = reference_f64_area_downsample(6144, 1, &wide_rgba, 1, 1, true);
    assert_eq!(ref_wide, vec![156, 156, 156, 255]);
    let (_, _, got_wide_rgba) = mips::downsample_rgba_to(6144, 1, wide_rgba, 1, 1).unwrap();
    let (_, _, got_wide_rgb) = mips::downsample_rgb_to_rgba(6144, 1, &wide_rgb, 1, 1).unwrap();
    assert_eq!(got_wide_rgba, got_wide_rgb);
    assert!(
        got_wide_rgba.iter().zip(&ref_wide).all(|(a, b)| a.abs_diff(*b) <= 1),
        "6144x1 repeating [0,255,0] -> 1x1 drifted: got {got_wide_rgba:?}, ref {ref_wide:?}",
    );
    let mut row_wide = crate::scaled::RowDownsampler::new(6144, 1, 1, 1, true).unwrap();
    row_wide.push_rgb_row(&wide_rgb).unwrap();
    let (_, _, got_row_wide) = row_wide.finish().unwrap();
    assert_eq!(got_row_wide, got_wide_rgb);

    let ref_wide_tr = reference_f64_area_downsample(6144, 1, &wide_trans, 1, 1, false);
    let (_, _, got_wide_tr) = mips::downsample_rgba_to(6144, 1, wide_trans, 1, 1).unwrap();
    assert!(
        got_wide_tr.iter().zip(&ref_wide_tr).all(|(a, b)| a.abs_diff(*b) <= 1),
        "6144x1 translucent -> 1x1 drifted: got {got_wide_tr:?}, ref {ref_wide_tr:?}",
    );

    // 2. 16x16 dark popcount(x) -> 1x1 (4 dyadic halving steps): exact linear mean -> sRGB 2.
    // Re-encoding intermediate dyadic levels to sRGB8 compounds rounding to 4; linear u16 stays exact.
    let mut pop_rgba = Vec::with_capacity(16 * 16 * 4);
    let mut pop_rgb = Vec::with_capacity(16 * 16 * 3);
    for _y in 0..16u32 {
        for x in 0..16u32 {
            let v = x.count_ones() as u8;
            pop_rgba.extend_from_slice(&[v, v, v, 255]);
            pop_rgb.extend_from_slice(&[v, v, v]);
        }
    }
    let ref_pop = reference_f64_area_downsample(16, 16, &pop_rgba, 1, 1, true);
    assert_eq!(ref_pop, vec![2, 2, 2, 255]);
    let (_, _, got_pop_rgba) = mips::downsample_rgba_to(16, 16, pop_rgba, 1, 1).unwrap();
    let (_, _, got_pop_rgb) = mips::downsample_rgb_to_rgba(16, 16, &pop_rgb, 1, 1).unwrap();
    assert_eq!(got_pop_rgba, got_pop_rgb);
    assert!(
        got_pop_rgba.iter().zip(&ref_pop).all(|(a, b)| a.abs_diff(*b) <= 1),
        "16x16 popcount(x) -> 1x1 drifted: got {got_pop_rgba:?}, ref {ref_pop:?}",
    );
}

#[test]
fn mip_chain_bytes_public_edge_cases() {
    assert_eq!(crate::mip_chain_bytes(0, 64), 0);
    assert_eq!(crate::mip_chain_bytes(64, 0), 0);
    assert_eq!(crate::mip_chain_bytes(0, 0), 0);
    assert_eq!(crate::mip_chain_bytes(1, 1), 4);
    assert_eq!(crate::mip_chain_bytes(4, 2), (4 * 2 + 2 + 1) * 4);
    assert_eq!(crate::mip_chain_bytes(5, 3), (5 * 3 + 2 + 1) * 4);
    assert_eq!(crate::mip_chain_bytes(128, 128), mips::mip_chain_bytes(128, 128));
    assert_eq!(crate::mip_chain_bytes(u32::MAX, u32::MAX), usize::MAX);
}

#[test]
fn mip_chain_from_owned_and_premul_readback_match_borrowed_paths() {
    let (w, h) = (32u32, 32u32);
    let mut src = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let a = if (x + y) % 5 == 0 { 0 } else if (x + y) % 3 == 0 { 255 } else { ((x * 7 + y * 5) % 253 + 1) as u8 };
            src.extend_from_slice(&[((x * 8) & 255) as u8, ((y * 8) & 255) as u8, 180, a]);
        }
    }
    let borrowed = mips::mip_chain_with_options_alive(
        w, h, &src, Some([16.0, 16.0]), crate::ColorGamut::Srgb, true, &|| true,
    ).unwrap().unwrap();
    let owned = mips::mip_chain_from_owned_alive(
        w, h, src.clone(), Some([16.0, 16.0]), crate::ColorGamut::Srgb, true, &|| true,
    ).unwrap().unwrap();
    assert_eq!(borrowed.opaque, owned.opaque);
    assert_eq!(borrowed.mips.first().unwrap().pixels, owned.mips.first().unwrap().pixels);

    // Direct linear-premul readback downsampling matches the replaced straight-alpha round-trip
    // (mip0 -> straight_rgba_for_gamut -> downsample_rgba_to) within ±2 LSB without a full-res copy.
    let (rw, rh, direct) = crate::readback::decoded_to_rgba(&owned).expect("readback");
    assert_eq!((rw, rh), (16, 16));
    let straight_mip0 = mips::straight_rgba_for_gamut(&owned.mips.first().unwrap().pixels, crate::ColorGamut::Srgb);
    let (_, _, reference) = mips::downsample_rgba_to(w, h, straight_mip0, 16, 16).unwrap();
    for (i, (a, b)) in direct.iter().zip(&reference).enumerate() {
        assert!(a.abs_diff(*b) <= 2, "channel {i}: direct={a}, ref={b}");
    }
}

#[test]
fn halve_2x2_preserves_prefix_and_emits_zero_for_transparent_cells() {
    let mut src = Vec::with_capacity(8 * 8 * 4);
    for y in 0..8u32 { for x in 0..8u32 {
        let px = match y {
            0 | 1 => [255, 0, 0, 255],
            2 | 3 if x >= 4 && x % 2 == 0 && y == 2 => [255, 128, 64, 1],
            2 | 3 => [255, 255, 255, 0],
            4 if x < 2 => [255, 255, 255, 1],
            6 | 7 if x >= 4 => [0, 0, 255, 255],
            _ => [0, 0, 0, 0],
        };
        src.extend_from_slice(&px);
    }}
    let Ok(whole) = mip_chain(8, 8, &src) else { panic!("mip_chain failed"); };
    let Ok(mut steps) = mips::MipSteps::new(8, 8, &src) else { panic!("MipSteps failed"); };
    while !steps.step(1) {}
    let sliced = steps.finish().mips;
    for lv in 0..whole.mips.len() { assert_eq!(sliced[lv].pixels.as_ref(), whole.mips[lv].pixels.as_ref(), "lv {lv}"); }
    assert!(sliced[1].pixels[..16].as_chunks::<4>().0.iter().all(|&p| p == [255, 0, 0, 255]));
    assert!(sliced[1].pixels[16..32].iter().all(|&b| b == 0));
    assert_eq!(&sliced[2].pixels[8..12], &[0, 0, 0, 0]);
    assert!(sliced[2].pixels[15] > 0);
    // 4x68 -> 2x34 crosses build_sub_mips's 32-row slice boundary with a non-empty `out` prefix.
    let mut base_px = vec![0u8; 4 * 68 * 4];
    base_px[..4 * 64 * 4].as_chunks_mut::<4>().0.fill([0, 255, 0, 255]);
    base_px[4 * 64 * 4..].as_chunks_mut::<4>().0.fill([255, 255, 255, 0]);
    base_px[4 * 64 * 4..4 * 64 * 4 + 4].copy_from_slice(&[200, 100, 50, 1]);
    let sub = mips::build_sub_mips(&Mip { width: 4, height: 68, pixels: base_px.into_boxed_slice() });
    assert_eq!((sub[0].width, sub[0].height, sub[0].pixels.len()), (2, 34, 2 * 34 * 4));
    assert!(sub[0].pixels[..32 * 2 * 4].as_chunks::<4>().0.iter().all(|&p| p == [0, 255, 0, 255]));
    assert!(sub[0].pixels[32 * 2 * 4..].iter().all(|&b| b == 0));
}
