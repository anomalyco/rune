#![cfg(all(
    feature = "png",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]

use std::sync::Arc;

use rune_codecs::png::{
    BitDepth, ColorType, EncodeOptions, FilterStrategy, encode_raw, encode_rgb8_with_options,
    encode_rgba8_with_options,
};
use rune_image::{ImageCache, ImageLimits, SurfaceFit, downsample_rgba, png_rgba_bytes};

fn pack_row(bits: u8, indices: &[u8], pad_ones: bool) -> Vec<u8> {
    let ppb = 8 / usize::from(bits);
    let mut out = vec![0u8; indices.len().div_ceil(ppb)];
    for (x, &idx) in indices.iter().enumerate() {
        let shift = 8 - usize::from(bits) * ((x % ppb) + 1);
        out[x / ppb] |= idx << shift;
    }
    if pad_ones {
        let rem = indices.len() % ppb;
        if rem > 0 {
            let pad_bits = 8 - usize::from(bits) * rem;
            *out.last_mut().expect("non-empty row") |= ((1u16 << pad_bits) - 1) as u8;
        }
    }
    out
}

fn make_palette(len: usize) -> Vec<[u8; 3]> {
    (0..len)
        .map(|i| [((i * 73 + 11) & 0xff) as u8, ((i * 37 + 91) & 0xff) as u8, ((i * 131 + 23) & 0xff) as u8])
        .collect()
}

fn build_pair(
    w: u32,
    h: u32,
    depth: BitDepth,
    pal: &[[u8; 3]],
    filter: FilterStrategy,
) -> (Vec<u8>, Vec<u8>) {
    let mut packed = Vec::new();
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        let idxs: Vec<u8> = (0..w)
            .map(|x| ((x * 13 + y * 7 + (x ^ y) * 3) as usize % pal.len()) as u8)
            .collect();
        for &idx in &idxs {
            rgb.extend_from_slice(&pal[idx as usize]);
        }
        packed.extend_from_slice(&pack_row(depth.bits(), &idxs, true));
    }
    let opts = EncodeOptions { compression: 1, filter, ..Default::default() };
    let indexed = encode_raw(w, h, ColorType::Indexed, depth, &packed, Some(pal), None, &opts).unwrap();
    let rgb_png = encode_rgb8_with_options(w, h, &rgb, &opts).unwrap();
    (indexed, rgb_png)
}

fn load_scaled_rgba(cache: &ImageCache, png: &[u8], max_px: u32) -> (u32, u32, Vec<u8>) {
    let img = cache.load_scaled_with_limits(png, max_px as f32, 1.0, ImageLimits::new().with_mips(false));
    img.wait().expect("scaled decode should succeed");
    img.pixels().to_rgba().expect("decoded pixels")
}

#[test]
fn opaque_indexed_scaled_matches_rgb8_and_full_downscale() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let cases = [
        (37u32, 23u32, 11u32, true),
        (17, 13, 5, true),
        (1, 19, 5, true),
        (19, 1, 5, true),
        (3, 3, 1, true),
        (5, 7, 3, true),
        (15, 9, 4, true),
        (32, 32, 8, false),
        (257, 193, 7, true),
    ];
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight] {
        let pal = make_palette(1usize << depth.bits());
        for (w, h, max_px, non_dyadic) in cases {
            let (idx_png, rgb_png) = build_pair(w, h, depth, &pal, FilterStrategy::Sub);
            let got = load_scaled_rgba(&cache, &idx_png, max_px);
            let expected_rgb = load_scaled_rgba(&cache, &rgb_png, max_px);
            assert_eq!(got, expected_rgb, "bit-exact RGB8 parity {}bpp {w}x{h}->{max_px}", depth.bits());
            let (fw, fh, full_rgba) = png_rgba_bytes(&idx_png).expect("full decode");
            let ref_area = downsample_rgba(fw, fh, &full_rgba, got.0, got.1).unwrap();
            if non_dyadic {
                assert_eq!(got.2, ref_area, "area parity {}bpp {w}x{h}->{}x{}", depth.bits(), got.0, got.1);
            } else {
                let diff = got.2.iter().zip(&ref_area).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
                assert!(diff <= 1, "dyadic LSB diff {diff} > 1 for {}bpp", depth.bits());
            }
        }
    }
}

#[test]
fn indexed_scaled_short_palette_padding_oob_and_trns() {
    let cache = ImageCache::new(Arc::new(|| {}));
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight] {
        let bits = depth.bits();
        let plen = (1usize << bits) - 1;
        let pal = make_palette(plen);
        let (ok_idx, ok_rgb) = build_pair(13, 11, depth, &pal, FilterStrategy::None);
        assert_eq!(load_scaled_rgba(&cache, &ok_idx, 5), load_scaled_rgba(&cache, &ok_rgb, 5));

        let mut packed = pack_row(bits, &[0u8; 13], true);
        let mut bad_row = [0u8; 13];
        bad_row[12] = plen as u8;
        packed.extend_from_slice(&pack_row(bits, &bad_row, false));
        let bad_png = encode_raw(13, 2, ColorType::Indexed, depth, &packed, Some(&pal), None, &opts).unwrap();
        let img = cache.load_resized(bad_png.as_slice(), [5.0, 1.0], 1.0, SurfaceFit::Stretch);
        assert!(img.wait().is_err(), "oob index must fail for {bits}bpp");
    }

    // Translucent tRNS indexed PNG stays on the RGBA path and matches RGBA8 scaled decode exactly.
    let pal = make_palette(8);
    let trns = [0u8, 80, 160, 255];
    let mut packed = Vec::new();
    for y in 0..19u32 {
        let idxs: Vec<u8> = (0..23u32).map(|x| ((x + y * 5) % 8) as u8).collect();
        packed.extend_from_slice(&pack_row(4, &idxs, true));
    }
    let trns_png = encode_raw(23, 19, ColorType::Indexed, BitDepth::Four, &packed, Some(&pal), Some(&trns), &opts).unwrap();
    let (fw, fh, full) = png_rgba_bytes(&trns_png).expect("full trns decode");
    let rgba_png = encode_rgba8_with_options(fw, fh, &full, &opts).unwrap();
    assert_eq!(load_scaled_rgba(&cache, &trns_png, 7), load_scaled_rgba(&cache, &rgba_png, 7));
}
