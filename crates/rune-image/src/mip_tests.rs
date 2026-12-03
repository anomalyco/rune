#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use super::*;

// The crate's `image` module shadows the `image` crate that `use super::*` brings in.
use ::image;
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
        let pixels = linear.iter().flat_map(|p| {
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
        for (level, (g, r)) in got.iter().zip(&want).enumerate() {
            assert_eq!((g.width, g.height), (r.width, r.height), "{w}x{h} mip {level}: size");
            let worst = g.pixels.iter().zip(&r.pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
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
    let output: usize = mips.mips.iter().map(|m| m.pixels.len()).sum();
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
            for (level, (s, o)) in sliced.iter().zip(&whole).enumerate() {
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

    #[cfg(not(target_arch = "wasm32"))]
    {
        use image::ImageEncoder;
        // Encode a 1024x1024 opaque RGB8 JPEG (3 MiB RGB8; expanding to RGBA8 alongside it would
        // spike peak live heap past 7 MiB).
        let mut jpeg = Vec::new();
        let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85);
        enc.write_image(&rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();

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
        let mut rgb_png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut rgb_png)
            .write_image(&small_rgb, pw, ph, image::ExtendedColorType::Rgb8)
            .unwrap();
        let mut rgba_png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut rgba_png)
            .write_image(&small_rgba, pw, ph, image::ExtendedColorType::Rgba8)
            .unwrap();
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
    let mut mips = vec![Mip { width, height, pixels: top }];
    loop {
        let last = mips.last().unwrap();
        let (w, h) = (last.width, last.height);
        if w == 1 && h == 1 { break; }
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let is_mip1 = mips.len() == 1;
        let src = if is_mip1 { bytes } else { &last.pixels }.as_chunks::<4>().0;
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
        mips.push(Mip { width: nw, height: nh, pixels });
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
        for (level, (g, r)) in got.iter().zip(&want).enumerate() {
            assert_eq!((g.width, g.height), (r.width, r.height), "{w}x{h} mip {level}: size");
            let worst = g.pixels.iter().zip(&r.pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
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
            for (level, (s, o)) in sliced.iter().zip(&whole).enumerate() {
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
    assert_eq!(mips[1].pixels, [188, 188, 188, 255]);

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
    assert_eq!(sub_mips[1].pixels, [0, 0, 0, 0]);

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
    for (level, (g, r)) in got.iter().zip(&want).enumerate() {
        let worst = g.pixels.iter().zip(&r.pixels).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
        assert!(worst <= 1, "4x4 quad mip {level}: off by {worst}");
    }
}
