//! Shared pure-Rust / direct-codec test fixture encoders for `rune-image` unit tests
//! (zero dependency on `image` or `moxcms`).
#![forbid(unsafe_code)]
#![allow(dead_code)]

#[cfg(feature = "icc")]
mod icc_builders {
use crate::icc::math::{D65_XY, Mat3, rgb_to_xyz_d50};

fn push_s15_fixed_16(out: &mut Vec<u8>, v: f64) {
    let fixed = (v * 65536.0).round() as i32;
    out.extend_from_slice(&fixed.to_be_bytes());
}

/// Encodes a 20-byte ICC `XYZ ` tag.
pub(crate) fn encode_xyz_tag(xyz: [f64; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    out.extend_from_slice(b"XYZ ");
    out.extend_from_slice(&[0u8; 4]);
    for c in xyz {
        push_s15_fixed_16(&mut out, c);
    }
    out
}

/// Encodes a 44-byte ICC `sf32` (`chad`) tag.
pub(crate) fn encode_chad_tag(m: Mat3) -> Vec<u8> {
    let mut out = Vec::with_capacity(44);
    out.extend_from_slice(b"sf32");
    out.extend_from_slice(&[0u8; 4]);
    for row in m {
        for c in row {
            push_s15_fixed_16(&mut out, c);
        }
    }
    out
}

/// Encodes an ICC `curv` identity tag (`count = 0`).
pub(crate) fn encode_curv_identity_tag() -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(b"curv");
    out.extend_from_slice(&[0u8; 8]);
    out
}

/// Encodes an ICC `curv` single-gamma tag (`count = 1`, `u8Fixed8Number`).
pub(crate) fn encode_curv_gamma_tag(gamma: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(14);
    out.extend_from_slice(b"curv");
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&1u32.to_be_bytes());
    let u8f8 = (gamma * 256.0).round().clamp(1.0, 65535.0) as u16;
    out.extend_from_slice(&u8f8.to_be_bytes());
    out
}

/// Encodes an ICC `curv` 1D LUT tag (`count >= 2`, big-endian `u16` entries).
pub(crate) fn encode_curv_lut_tag(lut: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + lut.len() * 2);
    out.extend_from_slice(b"curv");
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&(lut.len() as u32).to_be_bytes());
    for &v in lut {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}

/// Encodes an ICC `para` parametric curve tag (`kind = 0..=4`).
pub(crate) fn encode_para_tag(kind: u16, params: &[f64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + params.len() * 4);
    out.extend_from_slice(b"para");
    out.extend_from_slice(&[0u8; 4]);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&[0u8; 2]);
    for &p in params {
        push_s15_fixed_16(&mut out, p);
    }
    out
}

/// Assembles a valid ICC binary profile with an explicit 32-bit version field (e.g. `0x0430_0000`
/// for ICC v4.3 or `0x0210_0000` for ICC v2.1).
pub(crate) fn assemble_icc_with_version(
    version_be: u32,
    color_space: &[u8; 4],
    pcs: &[u8; 4],
    tags: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    let dir_size = 4 + tags.len() * 12;
    let mut data_offset = 128 + dir_size;
    // Align first tag payload to 4-byte boundary.
    data_offset = (data_offset + 3) & !3;

    let mut offsets = Vec::with_capacity(tags.len());
    let mut cursor = data_offset;
    for &(_, body) in tags {
        offsets.push((cursor as u32, body.len() as u32));
        cursor += (body.len() + 3) & !3;
    }

    let mut out = vec![0u8; cursor];
    out[0..4].copy_from_slice(&(cursor as u32).to_be_bytes());
    out[8..12].copy_from_slice(&version_be.to_be_bytes());
    out[12..16].copy_from_slice(b"mntr");
    out[16..20].copy_from_slice(color_space);
    out[20..24].copy_from_slice(pcs);
    out[36..40].copy_from_slice(b"acsp");
    // D50 PCS illuminant at header bytes 68..80.
    out[68..72].copy_from_slice(&0x0000_F6D6u32.to_be_bytes());
    out[72..76].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    out[76..80].copy_from_slice(&0x0000_D32Du32.to_be_bytes());

    out[128..132].copy_from_slice(&(tags.len() as u32).to_be_bytes());
    for (i, (&(sig, body), &(off, size))) in tags.iter().zip(offsets.iter()).enumerate() {
        let entry = 132 + i * 12;
        out[entry..entry + 4].copy_from_slice(sig);
        out[entry + 4..entry + 8].copy_from_slice(&off.to_be_bytes());
        out[entry + 8..entry + 12].copy_from_slice(&size.to_be_bytes());
        let start = off as usize;
        out[start..start + body.len()].copy_from_slice(body);
    }
    out
}

/// Assembles a valid ICC v4.3 binary profile from a header colour space, PCS, and tag list.
pub(crate) fn assemble_icc(
    color_space: &[u8; 4],
    pcs: &[u8; 4],
    tags: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    assemble_icc_with_version(0x0430_0000, color_space, pcs, tags)
}

/// Assembles a valid ICC v2.1 binary profile (`0x0210_0000`).
pub(crate) fn assemble_icc_v2(
    color_space: &[u8; 4],
    pcs: &[u8; 4],
    tags: &[(&[u8; 4], &[u8])],
) -> Vec<u8> {
    assemble_icc_with_version(0x0210_0000, color_space, pcs, tags)
}

fn build_rgb_matrix_profile(m: Mat3, trc: &[u8], wtpt: [f64; 3]) -> Vec<u8> {
    let r = encode_xyz_tag([m[0][0], m[1][0], m[2][0]]);
    let g = encode_xyz_tag([m[0][1], m[1][1], m[2][1]]);
    let b = encode_xyz_tag([m[0][2], m[1][2], m[2][2]]);
    let wp = encode_xyz_tag(wtpt);
    assemble_icc(
        b"RGB ",
        b"XYZ ",
        &[
            (b"wtpt", &wp),
            (b"rXYZ", &r),
            (b"gXYZ", &g),
            (b"bXYZ", &b),
            (b"rTRC", trc),
            (b"gTRC", trc),
            (b"bTRC", trc),
        ],
    )
}

fn srgb_para_tag() -> Vec<u8> {
    encode_para_tag(3, &[2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045])
}

/// Canonical sRGB ICC v4 profile.
pub(crate) fn icc_srgb() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    build_rgb_matrix_profile(m, &srgb_para_tag(), [0.9504559, 1.0, 1.0890578])
}

/// Canonical Display P3 ICC v4 profile (parametric sRGB TRC).
pub(crate) fn icc_display_p3() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY).unwrap();
    build_rgb_matrix_profile(m, &srgb_para_tag(), [0.9504559, 1.0, 1.0890578])
}

/// Apple-style Display P3 ICC profile using a 1024-entry `curv` LUT TRC.
pub(crate) fn icc_display_p3_lut1024() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY).unwrap();
    let lut: Vec<u16> = (0..1024)
        .map(|i| (rune_core::color::srgb_decode(i as f32 / 1023.0) * 65535.0).round() as u16)
        .collect();
    let trc = encode_curv_lut_tag(&lut);
    build_rgb_matrix_profile(m, &trc, [0.9504559, 1.0, 1.0890578])
}

/// Canonical Adobe RGB (1998) ICC profile (`gamma = 563 / 256 = 2.19921875`).
pub(crate) fn icc_adobe_rgb() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.21, 0.71), (0.15, 0.06), D65_XY).unwrap();
    let trc = encode_curv_gamma_tag(563.0 / 256.0);
    build_rgb_matrix_profile(m, &trc, [0.9504559, 1.0, 1.0890578])
}

/// Canonical DCI-P3 (SMPTE RP 431-2, gamma 2.6, theater white `(0.314, 0.351)`) ICC profile.
pub(crate) fn icc_dci_p3() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), (0.314, 0.351)).unwrap();
    let trc = encode_curv_gamma_tag(2.6);
    build_rgb_matrix_profile(m, &trc, [0.8945869, 1.0, 0.9544160])
}

/// Canonical ITU-R BT.2020 ICC profile.
pub(crate) fn icc_bt2020() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.708, 0.292), (0.170, 0.797), (0.131, 0.046), D65_XY).unwrap();
    let trc = encode_para_tag(
        3,
        &[1.0 / 0.45, 1.0 / 1.0993, 0.0993 / 1.0993, 1.0 / 4.5, 0.08145],
    );
    build_rgb_matrix_profile(m, &trc, [0.9504559, 1.0, 1.0890578])
}

/// Canonical ITU-R BT.709 ICC profile (BT.709 transfer curve, distinct from sRGB).
pub(crate) fn icc_rec709() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    let trc = encode_para_tag(
        3,
        &[1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081],
    );
    build_rgb_matrix_profile(m, &trc, [0.9504559, 1.0, 1.0890578])
}

/// Canonical ProPhoto RGB (ROMM RGB, D50 white, gamma 1.8 piecewise) ICC profile.
pub(crate) fn icc_prophoto() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.7347, 0.2653), (0.1596, 0.8404), (0.0366, 0.0001), (0.3457, 0.3585))
        .unwrap();
    let trc = encode_para_tag(3, &[1.8, 1.0, 0.0, 1.0 / 16.0, 16.0 / 512.0]);
    build_rgb_matrix_profile(m, &trc, [0.9642029, 1.0, 0.8249054])
}

/// Linear sRGB / BT.709 ICC profile (`curv` identity TRC).
pub(crate) fn icc_linear_srgb() -> Vec<u8> {
    let m = rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).unwrap();
    let trc = encode_curv_identity_tag();
    build_rgb_matrix_profile(m, &trc, [0.9504559, 1.0, 1.0890578])
}

/// Grayscale ICC profile with single-gamma `kTRC`.
pub(crate) fn icc_gray_gamma(gamma: f64) -> Vec<u8> {
    let wp = encode_xyz_tag([0.9642029, 1.0, 0.8249054]);
    let ktrc = encode_curv_gamma_tag(gamma);
    assemble_icc(b"GRAY", b"XYZ ", &[(b"wtpt", &wp), (b"kTRC", &ktrc)])
}

}
#[cfg(feature = "icc")]
pub(crate) use icc_builders::*;

/// Wraps `raw` in a valid RFC 1950 zlib stream using uncompressed stored deflate blocks.
pub(crate) fn zlib_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 32);
    out.extend_from_slice(&[0x78, 0x01]);
    let mut pos = 0;
    loop {
        let len = (raw.len() - pos).min(65_535);
        let is_final = pos + len == raw.len();
        out.push(u8::from(is_final));
        let len16 = len as u16;
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        out.extend_from_slice(&raw[pos..pos + len]);
        pos += len;
        if is_final {
            break;
        }
    }
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in raw {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

pub(crate) fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let mut c = !0u32;
    for &b in kind.iter().chain(body.iter()) {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(c & 1));
        }
    }
    out.extend_from_slice(&(!c).to_be_bytes());
}

fn inject_png_iccp(png: &[u8], icc: &[u8]) -> Vec<u8> {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let ihdr_len = u32::from_be_bytes(png[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let mut iccp = b"ICC\0".to_vec();
    iccp.push(0); // deflate compression
    iccp.extend_from_slice(&zlib_stored(icc));
    let mut out = Vec::with_capacity(png.len() + iccp.len() + 16);
    out.extend_from_slice(&png[..split]);
    push_png_chunk(&mut out, b"iCCP", &iccp);
    out.extend_from_slice(&png[split..]);
    out
}

#[cfg(feature = "png")]
pub(crate) fn encode_png_rgba(w: u32, h: u32, rgba: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let out = rune_codecs::png::encode_rgba8(w, h, rgba).unwrap();
    match icc {
        Some(profile) => inject_png_iccp(&out, profile),
        None => out,
    }
}

#[cfg(feature = "png")]
pub(crate) fn encode_png_rgb(w: u32, h: u32, rgb: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let out = rune_codecs::png::encode_rgb8(w, h, rgb).unwrap();
    match icc {
        Some(profile) => inject_png_iccp(&out, profile),
        None => out,
    }
}

#[cfg(feature = "png")]
pub(crate) fn encode_png_solid(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let raw = rgba.repeat((w * h) as usize);
    encode_png_rgba(w, h, &raw, None)
}

/// Encodes an RGB8 baseline JPEG using Rune's pure-Rust encoder, optionally splicing APP2
/// `ICC_PROFILE` segments right after SOI (`FF D8`).
pub(crate) fn encode_jpeg_rgb(
    w: u32,
    h: u32,
    rgb: &[u8],
    quality: u8,
    icc: Option<&[u8]>,
) -> Vec<u8> {
    let base = crate::jpeg_encode::encode_jpeg_rgb8_for_test(w, h, rgb, quality);
    let Some(profile) = icc else {
        return base;
    };
    const MAX_CHUNK: usize = 65_519;
    let chunks: Vec<&[u8]> = profile.chunks(MAX_CHUNK).collect();
    let total = chunks.len().max(1) as u8;
    let mut out = Vec::with_capacity(base.len() + profile.len() + 32 * chunks.len());
    out.extend_from_slice(&base[..2]);
    for (idx, chunk) in chunks.iter().enumerate() {
        let mut payload = Vec::with_capacity(14 + chunk.len());
        payload.extend_from_slice(b"ICC_PROFILE\0");
        payload.push((idx + 1) as u8);
        payload.push(total);
        payload.extend_from_slice(chunk);
        out.extend_from_slice(&[0xff, 0xe2]);
        out.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&payload);
    }
    out.extend_from_slice(&base[2..]);
    out
}

/// Encodes a valid baseline 1-component (grayscale) `8×8` solid-value JPEG (`SOF0`).
pub(crate) fn encode_jpeg_solid_luma_8x8(luma: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xff, 0xd8]); // SOI
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]); // DQT table 0, all 1s
    out.extend_from_slice(&[1u8; 64]);
    // SOF0: 8-bit, 8x8, 1 component (id 1, 1x1 sampling, qtable 0)
    out.extend_from_slice(&[0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x08, 0x00, 0x08, 0x01, 1, 0x11, 0]);
    // DHT DC table 0: symbols 0..=11 with 4-bit fixed codes
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x1f, 0x00]);
    out.extend_from_slice(&[0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    // DHT AC table 0: symbol 0x00 (EOB) with 1-bit code `0`
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x10]);
    out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // SOS: 1 component
    out.extend_from_slice(&[0xff, 0xda, 0x00, 0x08, 0x01, 1, 0x00, 0x00, 0x3f, 0x00]);

    let mut bits = Vec::new();
    let push_bits = |bits: &mut Vec<u8>, val: u32, len: u8| {
        for shift in (0..len).rev() {
            bits.push(((val >> shift) & 1) as u8);
        }
    };
    let dc = (i32::from(luma) - 128) * 8;
    if dc == 0 {
        push_bits(&mut bits, 0, 4);
    } else {
        let mag = dc.unsigned_abs();
        let cat = (32 - mag.leading_zeros()) as u8;
        push_bits(&mut bits, u32::from(cat), 4);
        let encoded = if dc > 0 { mag } else { ((1u32 << cat) - 1) ^ mag };
        push_bits(&mut bits, encoded, cat);
    }
    push_bits(&mut bits, 0, 1); // AC EOB
    while bits.len() % 8 != 0 {
        bits.push(1);
    }
    for chunk in bits.chunks_exact(8) {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | bit;
        }
        out.push(b);
        if b == 0xff {
            out.push(0x00);
        }
    }
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

#[cfg(feature = "gif")]
fn gif_lzw_encode(indices: &[u8], min_code_size: u8) -> Vec<u8> {
    let clear = 1u16 << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut next_code = eoi + 1;
    let mut dict: rune_core::HashMap<(u16, u8), u16> = rune_core::HashMap::default();
    let mut bytes = Vec::new();
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut write_code = |code: u16, width: u8| {
        buf |= u32::from(code) << bits;
        bits += width;
        while bits >= 8 {
            bytes.push((buf & 0xff) as u8);
            buf >>= 8;
            bits -= 8;
        }
    };
    write_code(clear, code_size);
    if let Some((&first, rest)) = indices.split_first() {
        let mut prefix = u16::from(first);
        for &k in rest {
            if let Some(&c) = dict.get(&(prefix, k)) {
                prefix = c;
            } else {
                write_code(prefix, code_size);
                if next_code < 4096 {
                    dict.insert((prefix, k), next_code);
                    if next_code == (1u16 << code_size) && code_size < 12 {
                        code_size += 1;
                    }
                    next_code += 1;
                } else {
                    write_code(clear, code_size);
                    dict.clear();
                    code_size = min_code_size + 1;
                    next_code = eoi + 1;
                }
                prefix = u16::from(k);
            }
        }
        write_code(prefix, code_size);
    }
    write_code(eoi, code_size);
    if bits > 0 {
        bytes.push((buf & 0xff) as u8);
    }
    bytes
}

#[cfg(feature = "gif")]
pub(crate) fn encode_gif_frames(w: u16, h: u16, frames: &[(&[u8], u16)], repeat: bool) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&[0x70, 0, 0]);
    if repeat {
        out.extend_from_slice(&[0x21, 0xff, 0x0b]);
        out.extend_from_slice(b"NETSCAPE2.0");
        out.extend_from_slice(&[0x03, 0x01, 0x00, 0x00, 0x00]);
    }
    for &(rgba, delay_ms) in frames {
        let mut palette: Vec<u8> = Vec::new();
        let mut indices: Vec<u8> = Vec::with_capacity(usize::from(w) * usize::from(h));
        let mut transparent: Option<u8> = None;
        for px in rgba.as_chunks::<4>().0 {
            if px[3] == 0 {
                let idx = *transparent.get_or_insert_with(|| {
                    let i = (palette.len() / 3) as u8;
                    palette.extend_from_slice(&[0, 0, 0]);
                    i
                });
                indices.push(idx);
            } else {
                let rgb = [px[0], px[1], px[2]];
                let existing = palette
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .enumerate()
                    .find(|&(i, c)| Some(i as u8) != transparent && *c == rgb)
                    .map(|(i, _)| i as u8);
                let idx = match existing {
                    Some(i) => i,
                    None => {
                        let count = palette.len() / 3;
                        if count < 256 {
                            palette.extend_from_slice(&rgb);
                            count as u8
                        } else {
                            0
                        }
                    }
                };
                indices.push(idx);
            }
        }
        if palette.is_empty() {
            palette.extend_from_slice(&[0, 0, 0]);
        }
        let table_entries = (palette.len() / 3).next_power_of_two().max(2);
        palette.resize(table_entries * 3, 0);
        let color_bits = table_entries.trailing_zeros() as u8;
        let delay_cs = (delay_ms / 10).max(1);
        let gce_packed = u8::from(transparent.is_some());
        out.extend_from_slice(&[0x21, 0xf9, 0x04, gce_packed]);
        out.extend_from_slice(&delay_cs.to_le_bytes());
        out.push(transparent.unwrap_or(0));
        out.push(0x00);

        out.push(0x2c);
        out.extend_from_slice(&[0, 0, 0, 0]);
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.push(0x80 | (color_bits - 1));
        out.extend_from_slice(&palette);

        let min_code_size = color_bits.max(2);
        out.push(min_code_size);
        let lzw = gif_lzw_encode(&indices, min_code_size);
        for chunk in lzw.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0x00);
    }
    out.push(0x3b);
    out
}

#[cfg(feature = "gif")]
pub(crate) fn encode_gif_solid_frames(
    w: u16,
    h: u16,
    frames: &[([u8; 4], u16)],
    repeat: bool,
) -> Vec<u8> {
    let buffers: Vec<(Vec<u8>, u16)> = frames
        .iter()
        .map(|&(rgba, delay)| (rgba.repeat(usize::from(w) * usize::from(h)), delay))
        .collect();
    let refs: Vec<(&[u8], u16)> = buffers.iter().map(|(b, d)| (b.as_slice(), *d)).collect();
    encode_gif_frames(w, h, &refs, repeat)
}

#[cfg(feature = "webp")]
pub(crate) fn encode_webp_rgba(w: u32, h: u32, rgba: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let still = crate::encode_webp_lossless(w, h, rgba).unwrap();
    let Some(profile) = icc else {
        return still;
    };
    assert_eq!(&still[12..16], b"VP8L");
    let vp8l_chunk = &still[12..];
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 5); // alpha + icc
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    let push_riff = |dst: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]| {
        dst.extend_from_slice(fourcc);
        dst.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        dst.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            dst.push(0);
        }
    };
    push_riff(&mut body, b"VP8X", &vp8x);
    push_riff(&mut body, b"ICCP", profile);
    body.extend_from_slice(vp8l_chunk);
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

#[cfg(feature = "webp")]
pub(crate) fn encode_webp_rgb(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for px in rgb.chunks_exact(3) {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    crate::webp::encode_webp_lossless_with_alpha_flag(w, h, &rgba, false).unwrap()
}

/// Encodes a 32-bit BGRA uncompressed BMP (`BITMAPINFOHEADER`).
pub(crate) fn encode_bmp_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let pixel_bytes = (w * h * 4) as usize;
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    for px in rgba.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

/// Encodes a single-entry PNG-in-ICO file.
#[cfg(feature = "png")]
pub(crate) fn encode_ico_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let png = encode_png_rgba(w, h, rgba, None);
    let mut out = Vec::with_capacity(22 + png.len());
    out.extend_from_slice(&[0, 0, 1, 0, 1, 0]); // ICONDIR: reserved=0, type=1, count=1
    out.push(if w >= 256 { 0 } else { w as u8 });
    out.push(if h >= 256 { 0 } else { h as u8 });
    out.push(0); // color count
    out.push(0); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bpp
    out.extend_from_slice(&(png.len() as u32).to_le_bytes());
    out.extend_from_slice(&22u32.to_le_bytes()); // offset
    out.extend_from_slice(&png);
    out
}