#![forbid(unsafe_code)]
//! Baseline JFIF/JPEG (`SOF0`, 4:4:4) encoding of in-memory RGB8 pixels.
//!
//! Pure Rust with zero external codec dependencies, compiling identically on native and `wasm32`
//! targets behind the opt-in `jpeg-encode` Cargo feature. Uses 4:4:4 (`1×1`) chroma sampling so
//! vector graphics, UI captures, and sharp text edges retain full colour resolution.

use crate::ImageError;

/// Maximum image width or height allowed by the JPEG `SOF0` 16-bit dimension header.
#[cfg(feature = "jpeg-encode")]
const MAX_JPEG_SIDE: u32 = 65_535;

/// Maximum input RGB8 buffer length (`64 MiB`, `MAX_ALLOC / 4`).
///
/// Caps input buffers comfortably within Rune's `256 MiB` [`crate::MAX_ALLOC`] ceiling so the
/// output JPEG buffer and input slice stay bounded without an [`crate::ImageCache`].
#[cfg(feature = "jpeg-encode")]
const MAX_JPEG_INPUT_BYTES: u64 = crate::MAX_ALLOC / 4;

#[cfg(not(feature = "jpeg-encode"))]
#[cold]
#[inline(never)]
fn needs_jpeg_encode_feature() -> ImageError {
    ImageError("JPEG encoding needs rune's `jpeg-encode` feature".into())
}

#[cfg(feature = "jpeg-encode")]
fn validate_jpeg_rgb8_args(
    width: u32,
    height: u32,
    byte_len: usize,
    quality: u8,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError("JPEG image dimensions must be non-zero".into()));
    }
    if width > MAX_JPEG_SIDE || height > MAX_JPEG_SIDE {
        return Err(ImageError(
            "JPEG dimensions exceed 65535 pixels a side".into(),
        ));
    }
    if !(1..=100).contains(&quality) {
        return Err(ImageError("JPEG quality must be in 1..=100".into()));
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(3)));
    if expected != Some(byte_len) {
        return Err(ImageError(
            "RGB buffer length does not match width * height * 3".into(),
        ));
    }
    if (byte_len as u64) > MAX_JPEG_INPUT_BYTES {
        return Err(ImageError(
            "JPEG image exceeds maximum 64 MiB input allocation budget".into(),
        ));
    }
    Ok(())
}

/// Encodes in-memory sRGB RGB8 pixels (`width * height * 3` bytes, rows top first) into a baseline
/// JFIF/JPEG (`SOF0`) image with 4:4:4 (`1×1`) chroma sampling.
///
/// Validates arguments before encoding so malformed or oversized inputs return [`ImageError`]
/// instead of panicking:
/// - Rejects zero width or height.
/// - Rejects dimensions exceeding JPEG's 65,535 px-per-side limit.
/// - Rejects `quality` outside `1..=100` (standard IJG quality scale).
/// - Rejects buffers whose byte length does not equal `width * height * 3` (checked for overflow).
/// - Rejects RGB buffers exceeding `64 MiB` (`MAX_ALLOC / 4`).
/// - Returns an [`ImageError`] naming `` `jpeg-encode` `` when the opt-in `jpeg-encode` Cargo
///   feature is disabled.
pub fn encode_jpeg_rgb8(
    width: u32,
    height: u32,
    rgb: &[u8],
    quality: u8,
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "jpeg-encode"))]
    {
        let _ = (width, height, rgb, quality);
        Err(needs_jpeg_encode_feature())
    }
    #[cfg(feature = "jpeg-encode")]
    {
        validate_jpeg_rgb8_args(width, height, rgb.len(), quality)?;
        Ok(encode_baseline_444(width, height, rgb, quality))
    }
}

#[cfg(any(all(test, feature = "runtime"), feature = "jpeg-encode"))]
mod encoder {
    /// ITU-T T.81 Annex K Table K.1: standard luminance quantization table (natural 8×8 order).
    pub(super) const LUMA_QUANT: [u8; 64] = [
        16, 11, 10, 16,  24,  40,  51,  61,
        12, 12, 14, 19,  26,  58,  60,  55,
        14, 13, 16, 24,  40,  57,  69,  56,
        14, 17, 22, 29,  51,  87,  80,  62,
        18, 22, 37, 56,  68, 109, 103,  77,
        24, 35, 55, 64,  81, 104, 113,  92,
        49, 64, 78, 87, 103, 121, 120, 101,
        72, 92, 95, 98, 112, 100, 103,  99,
    ];

    /// ITU-T T.81 Annex K Table K.2: standard chrominance quantization table (natural 8×8 order).
    pub(super) const CHROMA_QUANT: [u8; 64] = [
        17, 18, 24, 47, 99, 99, 99, 99,
        18, 21, 26, 66, 99, 99, 99, 99,
        24, 26, 56, 99, 99, 99, 99, 99,
        47, 66, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
        99, 99, 99, 99, 99, 99, 99, 99,
    ];

    /// Zigzag scan order mapping scan position `0..64` to natural row-major `row * 8 + col`.
    static ZIGZAG: [usize; 64] = [
         0,  1,  8, 16,  9,  2,  3, 10,
        17, 24, 32, 25, 18, 11,  4,  5,
        12, 19, 26, 33, 40, 48, 41, 34,
        27, 20, 13,  6,  7, 14, 21, 28,
        35, 42, 49, 56, 57, 50, 43, 36,
        29, 22, 15, 23, 30, 37, 44, 51,
        58, 59, 52, 45, 38, 31, 39, 46,
        53, 60, 61, 54, 47, 55, 62, 63,
    ];

    /// ITU-T T.81 Annex K Table K.3: DC luminance Huffman bit counts and values.
    const DC_LUMA_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
    const DC_LUMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    /// ITU-T T.81 Annex K Table K.4: DC chrominance Huffman bit counts and values.
    const DC_CHROMA_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
    const DC_CHROMA_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

    /// ITU-T T.81 Annex K Table K.5: AC luminance Huffman bit counts and values.
    const AC_LUMA_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
    static AC_LUMA_VALS: [u8; 162] = [
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12,
        0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
        0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
        0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
        0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16,
        0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
        0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
        0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
        0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
        0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
        0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
        0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
        0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98,
        0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
        0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6,
        0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
        0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4,
        0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
        0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
        0xf9, 0xfa,
    ];

    /// ITU-T T.81 Annex K Table K.6: AC chrominance Huffman bit counts and values.
    const AC_CHROMA_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
    static AC_CHROMA_VALS: [u8; 162] = [
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21,
        0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
        0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91,
        0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
        0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34,
        0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
        0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38,
        0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
        0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58,
        0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
        0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
        0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
        0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96,
        0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
        0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4,
        0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
        0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2,
        0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
        0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9,
        0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
        0xf9, 0xfa,
    ];

    const fn build_huff_table<const N: usize>(bits: &[u8; 16], vals: &[u8]) -> [(u16, u8); N] {
        let mut table = [(0u16, 0u8); N];
        let mut code: u32 = 0;
        let mut idx = 0usize;
        let mut len = 1usize;
        while len <= 16 {
            let count = bits[len - 1] as usize;
            let mut j = 0usize;
            while j < count {
                let sym = vals[idx] as usize;
                table[sym] = (code as u16, len as u8);
                code += 1;
                idx += 1;
                j += 1;
            }
            code <<= 1;
            len += 1;
        }
        table
    }

    const DC_LUMA_TABLE: [(u16, u8); 12] = build_huff_table(&DC_LUMA_BITS, &DC_LUMA_VALS);
    const DC_CHROMA_TABLE: [(u16, u8); 12] = build_huff_table(&DC_CHROMA_BITS, &DC_CHROMA_VALS);
    static AC_LUMA_TABLE: [(u16, u8); 256] = build_huff_table(&AC_LUMA_BITS, &AC_LUMA_VALS);
    static AC_CHROMA_TABLE: [(u16, u8); 256] = build_huff_table(&AC_CHROMA_BITS, &AC_CHROMA_VALS);

    // Orthonormal 1D DCT-II basis constants: C0 = 1 / (2 * sqrt(2)), Ck = 0.5 * cos(k * pi / 16).
    const C0: f32 = 0.353_553_38;
    const C1: f32 = 0.490_392_63;
    const C2: f32 = 0.461_939_75;
    const C3: f32 = 0.415_734_8;
    const C5: f32 = 0.277_785_12;
    const C6: f32 = 0.191_341_71;
    const C7: f32 = 0.097_545_16;

    /// Standard IJG baseline quantization scaling (`quality` in `1..=100`, entries in `1..=255`).
    pub(super) fn scale_quant_table(base: &[u8; 64], quality: u8) -> [u8; 64] {
        let scale: u32 = if quality < 50 {
            5000 / u32::from(quality)
        } else {
            200 - 2 * u32::from(quality)
        };
        let mut out = [0u8; 64];
        for i in 0..64 {
            let scaled = (u32::from(base[i]) * scale + 50) / 100;
            out[i] = scaled.clamp(1, 255) as u8;
        }
        out
    }

    /// Precomputes `1.0 / quant[i]` once per image to replace per-coefficient `fdiv` with multiply.
    pub(super) fn reciprocal_quant_table(quant: &[u8; 64]) -> [f32; 64] {
        let mut out = [0.0f32; 64];
        for i in 0..64 {
            assert!(quant[i] >= 1, "JPEG quantization divisor must be >= 1");
            out[i] = 1.0 / f32::from(quant[i]);
        }
        out
    }

    /// ITU-R BT.601 full-range RGB -> level-shifted `[-128, 127]` YCbCr.
    #[inline]
    fn rgb_to_ycbcr(r: u8, g: u8, b: u8) -> (f32, f32, f32) {
        let r = f32::from(r);
        let g = f32::from(g);
        let b = f32::from(b);
        (
            0.299 * r + 0.587 * g + 0.114 * b - 128.0,
            -0.168_736 * r - 0.331_264 * g + 0.5 * b,
            0.5 * r - 0.418_688 * g - 0.081_312 * b,
        )
    }

    #[inline]
    fn fdct_1d(x: [f32; 8]) -> [f32; 8] {
        let s0 = x[0] + x[7];
        let s1 = x[1] + x[6];
        let s2 = x[2] + x[5];
        let s3 = x[3] + x[4];
        let d0 = x[0] - x[7];
        let d1 = x[1] - x[6];
        let d2 = x[2] - x[5];
        let d3 = x[3] - x[4];
        [
            C0 * (s0 + s1 + s2 + s3),
            C1 * d0 + C3 * d1 + C5 * d2 + C7 * d3,
            C2 * (s0 - s3) + C6 * (s1 - s2),
            C3 * d0 - C7 * d1 - C1 * d2 - C5 * d3,
            C0 * (s0 - s1 - s2 + s3),
            C5 * d0 - C1 * d1 + C7 * d2 + C3 * d3,
            C6 * (s0 - s3) - C2 * (s1 - s2),
            C7 * d0 - C5 * d1 + C3 * d2 - C1 * d3,
        ]
    }

    fn fdct_8x8(samples: &[f32; 64]) -> [f32; 64] {
        let mut tmp = [0.0f32; 64];
        for r in 0..8 {
            let i = r * 8;
            let row = fdct_1d([
                samples[i],
                samples[i + 1],
                samples[i + 2],
                samples[i + 3],
                samples[i + 4],
                samples[i + 5],
                samples[i + 6],
                samples[i + 7],
            ]);
            tmp[i..i + 8].copy_from_slice(&row);
        }
        let mut out = [0.0f32; 64];
        for c in 0..8 {
            let col = fdct_1d([
                tmp[c],
                tmp[8 + c],
                tmp[16 + c],
                tmp[24 + c],
                tmp[32 + c],
                tmp[40 + c],
                tmp[48 + c],
                tmp[56 + c],
            ]);
            for r in 0..8 {
                out[r * 8 + c] = col[r];
            }
        }
        out
    }

    #[inline]
    fn category_and_bits(val: i32) -> (u32, u32) {
        if val == 0 {
            return (0, 0);
        }
        let abs = val.unsigned_abs();
        let cat = 32 - abs.leading_zeros();
        let bits = if val > 0 { abs } else { ((1u32 << cat) - 1) - abs };
        (cat, bits)
    }

    #[cold]
    #[inline(never)]
    fn push_stuffed_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
        for &byte in bytes {
            out.push(byte);
            if byte == 0xFF {
                out.push(0x00);
            }
        }
    }

    pub(super) struct BitWriter {
        out: Vec<u8>,
        buf: u64,
        bits: u32,
    }

    impl BitWriter {
        pub(super) fn new(out: Vec<u8>) -> Self {
            Self { out, buf: 0, bits: 0 }
        }

        #[inline]
        fn flush_six_bytes(&mut self) {
            let rem = self.bits - 48;
            let top6 = self.buf >> rem;
            let bytes = top6.to_be_bytes();
            // Zero iff none of the 6 low bytes in `top6` equals `0xFF`.
            let x = top6 ^ 0x0000_FFFF_FFFF_FFFF;
            let has_ff = x.wrapping_sub(0x0000_0101_0101_0101) & !x & 0x0000_8080_8080_8080;
            if has_ff == 0 {
                self.out.extend_from_slice(&bytes[2..]);
            } else {
                push_stuffed_bytes(&mut self.out, &bytes[2..]);
            }
            self.bits = rem;
            self.buf &= (1u64 << rem) - 1;
        }

        #[inline]
        pub(super) fn put_bits(&mut self, value: u32, nbits: u32) {
            if nbits == 0 {
                return;
            }
            debug_assert!(nbits <= 16);
            debug_assert!(self.bits < 48);
            self.buf = (self.buf << nbits) | u64::from(value & ((1u32 << nbits) - 1));
            self.bits += nbits;
            if self.bits >= 48 {
                self.flush_six_bytes();
            }
        }

        pub(super) fn flush_scan(&mut self) {
            while self.bits >= 8 {
                self.bits -= 8;
                let byte = ((self.buf >> self.bits) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
            if self.bits > 0 {
                let pad = 8 - self.bits;
                let byte = (((self.buf << pad) | ((1u64 << pad) - 1)) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
            self.bits = 0;
            self.buf = 0;
        }

        pub(super) fn finish(mut self) -> Vec<u8> {
            self.flush_scan();
            self.out.extend_from_slice(&[0xFF, 0xD9]); // EOI
            self.out
        }
    }

    fn write_app0_jfif(out: &mut Vec<u8>) {
        out.extend_from_slice(&[
            0xFF, 0xE0, // APP0
            0x00, 0x10, // length = 16
            b'J', b'F', b'I', b'F', 0x00,
            0x01, 0x01, // JFIF 1.01
            0x00,       // aspect ratio units (no units)
            0x00, 0x01, // Xdensity = 1
            0x00, 0x01, // Ydensity = 1
            0x00, 0x00, // no thumbnail
        ]);
    }

    fn write_dqt(out: &mut Vec<u8>, table_id: u8, quant: &[u8; 64]) {
        out.extend_from_slice(&[0xFF, 0xDB, 0x00, 0x43, table_id]);
        for &idx in &ZIGZAG {
            out.push(quant[idx]);
        }
    }

    fn write_sof0(out: &mut Vec<u8>, width: u16, height: u16) {
        let [hh, hl] = height.to_be_bytes();
        let [wh, wl] = width.to_be_bytes();
        out.extend_from_slice(&[
            0xFF, 0xC0, // SOF0 (Baseline DCT)
            0x00, 0x11, // length = 17
            0x08,       // 8-bit sample precision
            hh, hl,     // height
            wh, wl,     // width
            0x03,       // 3 components (Y, Cb, Cr)
            0x01, 0x11, 0x00, // Y:  1x1 sampling, quant table 0
            0x02, 0x11, 0x01, // Cb: 1x1 sampling, quant table 1
            0x03, 0x11, 0x01, // Cr: 1x1 sampling, quant table 1
        ]);
    }

    fn write_dht(out: &mut Vec<u8>, class_and_id: u8, bits: &[u8; 16], vals: &[u8]) {
        let len = (2 + 1 + 16 + vals.len()) as u16;
        let [lh, ll] = len.to_be_bytes();
        out.extend_from_slice(&[0xFF, 0xC4, lh, ll, class_and_id]);
        out.extend_from_slice(bits);
        out.extend_from_slice(vals);
    }

    fn write_sos(out: &mut Vec<u8>) {
        out.extend_from_slice(&[
            0xFF, 0xDA, // SOS
            0x00, 0x0C, // length = 12
            0x03,       // 3 components in scan
            0x01, 0x00, // Y:  DC table 0, AC table 0
            0x02, 0x11, // Cb: DC table 1, AC table 1
            0x03, 0x11, // Cr: DC table 1, AC table 1
            0x00, 0x3F, 0x00, // Ss = 0, Se = 63, Ah|Al = 0
        ]);
    }

    fn encode_block(
        writer: &mut BitWriter,
        samples: &[f32; 64],
        inv_quant: &[f32; 64],
        dc_table: &[(u16, u8); 12],
        ac_table: &[(u16, u8); 256],
        prev_dc: &mut i32,
    ) {
        let dct = fdct_8x8(samples);

        // DC differential coding: clamping `dc` to [-1024, 1023] keeps `diff` within [-2047, 2047]
        // (category 0..=11), matching Annex K DC Huffman tables without overflow.
        let dc = (dct[0] * inv_quant[0]).round().clamp(-1024.0, 1023.0) as i32;
        let diff = (dc - *prev_dc).clamp(-2047, 2047);
        *prev_dc = dc;
        let (dc_cat, dc_bits) = category_and_bits(diff);
        let (dc_code, dc_len) = dc_table[dc_cat as usize];
        writer.put_bits(u32::from(dc_code), u32::from(dc_len));
        if dc_cat > 0 {
            writer.put_bits(dc_bits, dc_cat);
        }

        // AC run-length coding in zigzag scan order.
        let mut zero_run = 0u8;
        for &idx in &ZIGZAG[1..] {
            let q = (dct[idx] * inv_quant[idx]).round().clamp(-1023.0, 1023.0) as i32;
            if q == 0 {
                zero_run += 1;
                continue;
            }
            while zero_run >= 16 {
                let (zrl_code, zrl_len) = ac_table[0xF0];
                writer.put_bits(u32::from(zrl_code), u32::from(zrl_len));
                zero_run -= 16;
            }
            let (ac_cat, ac_bits) = category_and_bits(q);
            let sym = usize::from((zero_run << 4) | (ac_cat as u8));
            let (ac_code, ac_len) = ac_table[sym];
            writer.put_bits(u32::from(ac_code), u32::from(ac_len));
            writer.put_bits(ac_bits, ac_cat);
            zero_run = 0;
        }

        if zero_run > 0 {
            let (eob_code, eob_len) = ac_table[0x00];
            writer.put_bits(u32::from(eob_code), u32::from(eob_len));
        }
    }

    pub(super) fn encode_baseline_444(
        width: u32,
        height: u32,
        rgb: &[u8],
        quality: u8,
    ) -> Vec<u8> {
        let q_luma = scale_quant_table(&LUMA_QUANT, quality);
        let q_chroma = scale_quant_table(&CHROMA_QUANT, quality);
        let inv_q_luma = reciprocal_quant_table(&q_luma);
        let inv_q_chroma = reciprocal_quant_table(&q_chroma);

        // Fixed headers take ~620 bytes; pre-reserve a conservative initial capacity.
        let mut out = Vec::with_capacity(640 + rgb.len() / 4);
        out.extend_from_slice(&[0xFF, 0xD8]); // SOI
        write_app0_jfif(&mut out);
        write_dqt(&mut out, 0, &q_luma);
        write_dqt(&mut out, 1, &q_chroma);
        write_sof0(&mut out, width as u16, height as u16);
        write_dht(&mut out, 0x00, &DC_LUMA_BITS, &DC_LUMA_VALS);
        write_dht(&mut out, 0x10, &AC_LUMA_BITS, &AC_LUMA_VALS);
        write_dht(&mut out, 0x01, &DC_CHROMA_BITS, &DC_CHROMA_VALS);
        write_dht(&mut out, 0x11, &AC_CHROMA_BITS, &AC_CHROMA_VALS);
        write_sos(&mut out);

        let mut writer = BitWriter::new(out);
        let w = width as usize;
        let h = height as usize;
        let max_x = w - 1;
        let max_y = h - 1;

        let mut prev_y = 0i32;
        let mut prev_cb = 0i32;
        let mut prev_cr = 0i32;

        let mut y_block = [0.0f32; 64];
        let mut cb_block = [0.0f32; 64];
        let mut cr_block = [0.0f32; 64];

        for mcu_y in (0..h).step_by(8) {
            for mcu_x in (0..w).step_by(8) {
                if mcu_x + 8 <= w && mcu_y + 8 <= h {
                    for by in 0..8 {
                        let row_start = ((mcu_y + by) * w + mcu_x) * 3;
                        let row = &rgb[row_start..row_start + 24];
                        let block_row = by * 8;
                        for (bx, px) in row.chunks_exact(3).enumerate() {
                            let bi = block_row + bx;
                            let (y, cb, cr) = rgb_to_ycbcr(px[0], px[1], px[2]);
                            y_block[bi] = y;
                            cb_block[bi] = cb;
                            cr_block[bi] = cr;
                        }
                    }
                } else {
                    for by in 0..8 {
                        let sy = (mcu_y + by).min(max_y);
                        let row_base = sy * w;
                        let block_row = by * 8;
                        for bx in 0..8 {
                            let sx = (mcu_x + bx).min(max_x);
                            let p = (row_base + sx) * 3;
                            let bi = block_row + bx;
                            let (y, cb, cr) = rgb_to_ycbcr(rgb[p], rgb[p + 1], rgb[p + 2]);
                            y_block[bi] = y;
                            cb_block[bi] = cb;
                            cr_block[bi] = cr;
                        }
                    }
                }
                encode_block(&mut writer, &y_block, &inv_q_luma, &DC_LUMA_TABLE, &AC_LUMA_TABLE, &mut prev_y);
                encode_block(&mut writer, &cb_block, &inv_q_chroma, &DC_CHROMA_TABLE, &AC_CHROMA_TABLE, &mut prev_cb);
                encode_block(&mut writer, &cr_block, &inv_q_chroma, &DC_CHROMA_TABLE, &AC_CHROMA_TABLE, &mut prev_cr);
            }
        }

        writer.finish()
    }
}

#[cfg(feature = "jpeg-encode")]
use encoder::encode_baseline_444;

#[cfg(all(test, feature = "runtime"))]
pub(crate) fn encode_jpeg_rgb8_for_test(width: u32, height: u32, rgb: &[u8], quality: u8) -> Vec<u8> {
    encoder::encode_baseline_444(width, height, rgb, quality)
}

#[cfg(test)]
#[path = "jpeg_encode_tests.rs"]
mod tests;
