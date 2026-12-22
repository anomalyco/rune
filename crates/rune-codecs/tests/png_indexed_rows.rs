use rune_codecs::png::{
    BitDepth, ColorType, EncodeOptions, FilterStrategy, PngStreamReader,
    decode_premultiplied_rgba8, decode_rgb8, decode_rgba8, encode_raw,
};
use rune_codecs::{CodecError, DecodeLimits, premultiply_channel};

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
        .map(|i| [((i * 53 + 17) & 0xff) as u8, ((i * 97 + 41) & 0xff) as u8, ((i * 29 + 113) & 0xff) as u8])
        .collect()
}

#[test]
fn indexed_subbyte_and_8bit_expand_and_next_row_raw_parity() {
    let lim = DecodeLimits::default();
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::Sub, ..Default::default() };
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight] {
        let bits = depth.bits();
        let pal = make_palette(1usize << bits);
        for w in [1u32, 2, 3, 5, 7, 8, 9, 13, 17] {
            let h = 3u32;
            let mut packed = Vec::new();
            let mut rows = Vec::new();
            let mut exp_rgb = Vec::new();
            let mut exp_rgba = Vec::new();
            for y in 0..h {
                let idxs: Vec<u8> = (0..w).map(|x| ((x * 5 + y * 3 + 1) as usize % pal.len()) as u8).collect();
                for &idx in &idxs {
                    let c = pal[idx as usize];
                    exp_rgb.extend_from_slice(&c);
                    exp_rgba.extend_from_slice(&[c[0], c[1], c[2], 255]);
                }
                let row = pack_row(bits, &idxs, true);
                packed.extend_from_slice(&row);
                rows.push(row);
            }
            let png = encode_raw(w, h, ColorType::Indexed, depth, &packed, Some(&pal), None, &opts).unwrap();
            assert_eq!(decode_rgb8(&png, lim).unwrap().pixels, exp_rgb, "rgb8 {bits}bpp w={w}");
            assert_eq!(decode_rgba8(&png, lim).unwrap().pixels, exp_rgba, "rgba8 {bits}bpp w={w}");

            let mut raw_r = PngStreamReader::new(&png, lim).unwrap();
            let mut rgb_r = PngStreamReader::new(&png, lim).unwrap();
            let mut rgb_row = vec![0u8; w as usize * 3];
            assert_eq!(raw_r.raw_row_bytes(), rows[0].len());
            for (y, expected) in rows.iter().enumerate() {
                assert_eq!(raw_r.next_row_raw().unwrap(), Some(expected.as_slice()));
                assert!(rgb_r.next_row_rgb8(&mut rgb_row).unwrap());
                assert_eq!(rgb_row, exp_rgb[y * w as usize * 3..(y + 1) * w as usize * 3]);
            }
            assert_eq!(raw_r.next_row_raw().unwrap(), None);
            assert_eq!(raw_r.next_row_raw().unwrap(), None);
        }
    }
}

#[test]
fn indexed_short_palette_ignores_padding_and_rejects_oob_index() {
    let lim = DecodeLimits::default();
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    for depth in [BitDepth::One, BitDepth::Two, BitDepth::Four, BitDepth::Eight] {
        let bits = depth.bits();
        let plen = (1usize << bits) - 1;
        let pal = make_palette(plen);
        let ok_idxs: Vec<u8> = (0..5).map(|x| (x % plen) as u8).collect();
        let ok_png = encode_raw(5, 1, ColorType::Indexed, depth, &pack_row(bits, &ok_idxs, true), Some(&pal), None, &opts).unwrap();
        assert!(decode_rgb8(&ok_png, lim).is_ok(), "padding bits ignored {bits}bpp");
        assert!(decode_rgba8(&ok_png, lim).is_ok(), "padding bits ignored rgba {bits}bpp");

        for (w, bad_pos) in [(10u32, 0usize), (5, 4)] {
            let mut idxs = vec![0u8; w as usize];
            idxs[bad_pos] = plen as u8;
            let bad_png = encode_raw(w, 1, ColorType::Indexed, depth, &pack_row(bits, &idxs, false), Some(&pal), None, &opts).unwrap();
            assert_eq!(decode_rgb8(&bad_png, lim).unwrap_err(), CodecError::InvalidPalette);
            assert_eq!(decode_rgba8(&bad_png, lim).unwrap_err(), CodecError::InvalidPalette);
            let mut r = PngStreamReader::new(&bad_png, lim).unwrap();
            let mut buf = vec![0u8; w as usize * 3];
            assert_eq!(r.next_row_rgb8(&mut buf).unwrap_err(), CodecError::InvalidPalette);
            assert_eq!(r.next_row_raw().unwrap_err(), CodecError::InvalidPalette);
        }
    }
}

#[test]
fn indexed_short_trns_and_grayscale_subbyte_expand() {
    let lim = DecodeLimits::default();
    let opts = EncodeOptions { compression: 1, filter: FilterStrategy::None, ..Default::default() };
    let pal = make_palette(6);
    let trns = [0u8, 64, 192];
    let idxs = [0u8, 1, 2, 3, 4, 5, 2];
    let png = encode_raw(7, 1, ColorType::Indexed, BitDepth::Four, &pack_row(4, &idxs, true), Some(&pal), Some(&trns), &opts).unwrap();
    let straight = decode_rgba8(&png, lim).unwrap().pixels;
    let premul = decode_premultiplied_rgba8(&png, lim).unwrap().pixels;
    for (i, &idx) in idxs.iter().enumerate() {
        let [r, g, b] = pal[idx as usize];
        let a = trns.get(idx as usize).copied().unwrap_or(255);
        assert_eq!(&straight[i * 4..i * 4 + 4], &[r, g, b, a]);
        let pr = if a == 0 { 0 } else if a == 255 { r } else { premultiply_channel(r, a) };
        let pg = if a == 0 { 0 } else if a == 255 { g } else { premultiply_channel(g, a) };
        let pb = if a == 0 { 0 } else if a == 255 { b } else { premultiply_channel(b, a) };
        assert_eq!(&premul[i * 4..i * 4 + 4], &[pr, pg, pb, a]);
    }
    for (depth, scale) in [(BitDepth::One, 255u8), (BitDepth::Two, 85), (BitDepth::Four, 17)] {
        let vals: Vec<u8> = (0..13).map(|x| (x % (1 << depth.bits())) as u8).collect();
        let raw = pack_row(depth.bits(), &vals, true);
        let op = encode_raw(13, 1, ColorType::Grayscale, depth, &raw, None, None, &opts).unwrap();
        let tr = encode_raw(13, 1, ColorType::Grayscale, depth, &raw, None, Some(&[0, 1]), &opts).unwrap();
        let rgb = decode_rgb8(&op, lim).unwrap().pixels;
        let rgba = decode_rgba8(&tr, lim).unwrap().pixels;
        for (i, &v) in vals.iter().enumerate() {
            let g = v * scale;
            assert_eq!(&rgb[i * 3..i * 3 + 3], &[g, g, g]);
            assert_eq!(&rgba[i * 4..i * 4 + 4], &[g, g, g, if v == 1 { 0 } else { 255 }]);
        }
    }
}
