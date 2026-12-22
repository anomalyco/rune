use super::*;

/// Real 3×2 lossless RGB bare JPEG XL codestream (ffmpeg libjxl, distance=0):
/// Row 0: [255,0,0], [0,255,0], [0,0,255]
/// Row 1: [255,255,0], [0,255,255], [255,0,255]
pub(crate) const RGB_LOSSLESS_3X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x40, 0x10, 0x09, 0x08, 0x02, 0x01, 0x00, 0xe4, 0x02, 0x4b, 0x18, 0x9b, 0x9c,
    0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00, 0x20, 0x44,
    0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0xf9, 0x97, 0x7b, 0xfa, 0x1e, 0x5a, 0x67, 0xef, 0x53,
    0x55, 0x75, 0x6f, 0x92, 0x24, 0x09, 0x01, 0x75, 0x77, 0x77, 0x77, 0x77, 0xf7, 0xff, 0xff, 0xff,
    0x5b, 0xf5, 0x66, 0x66, 0x66, 0x66, 0xe0, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39, 0xe7,
    0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff, 0xff,
    0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc, 0x39,
    0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5, 0xff,
    0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc,
    0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5,
    0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0x2f, 0x10, 0x07, 0x00, 0x87, 0xbf, 0xa3,
    0xdf, 0xe1, 0xcf, 0xd1, 0xef, 0xf0, 0xc7, 0xe1, 0x7f, 0xf4, 0x1f, 0xfe, 0x47, 0xff, 0xe1, 0x7f,
    0xf4, 0x87, 0x90, 0x0a, 0x19,
];

/// Real 8×8 lossy XYB RGB bare JPEG XL codestream (red left half, blue right half).
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const RGB_LOSSY_8X8: &[u8] = &[
    0xff, 0x0a, 0x41, 0x06, 0x00, 0x13, 0x08, 0x01, 0x00, 0x4c, 0x01, 0x67, 0x13, 0x28, 0x01, 0x00,
    0x50, 0xa1, 0x32, 0xca, 0xb8, 0xc1, 0xcb, 0xb9, 0x9e, 0x2f, 0x3f, 0x74, 0x58, 0x4c, 0xdb, 0xb8,
    0xce, 0xd0, 0x56, 0xdb, 0x16, 0x96, 0x24, 0x8a, 0x8c, 0x63, 0x93, 0x74, 0x02, 0x87, 0x24, 0xb1,
    0x08, 0x6c, 0x5c, 0x80, 0x0c, 0x00, 0x20, 0xc0, 0xcc, 0x21, 0xe9, 0xc0, 0x00, 0xb3, 0x92, 0x44,
    0x4a, 0xc2, 0x6e, 0x87, 0xbd, 0xe0, 0x45, 0x01, 0x8b, 0x1a, 0xf0, 0x03, 0xe0, 0x02, 0x00, 0x27,
    0x0a, 0xc0, 0x1b, 0x80, 0x05, 0x00, 0x26, 0x5a, 0xc0, 0x02, 0x30, 0x00, 0x40, 0x00,
];

/// Real 2×2 lossless straight-alpha RGBA bare JPEG XL codestream:
/// [200, 100, 50, 128], [0, 0, 0, 0], [255, 0, 0, 255], [0, 0, 255, 64]
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const RGBA_STRAIGHT_2X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x10, 0xb0, 0x12, 0x08, 0x08, 0x10, 0x00, 0xcc, 0x02, 0x4b, 0x18, 0x9b, 0x9c,
    0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00, 0x20, 0x44,
    0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0x79, 0xe4, 0x9e, 0xbe, 0xa0, 0x73, 0xef, 0xad, 0xaa,
    0xaa, 0x7a, 0x49, 0x92, 0x24, 0x04, 0xd4, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0x33, 0x33, 0xf3, 0xaa,
    0xfe, 0xee, 0xee, 0xee, 0x2e, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c, 0x6b,
    0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff, 0x9f,
    0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7, 0x5c,
    0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff, 0xff,
    0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7,
    0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff,
    0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0xf7, 0x05, 0x84, 0x00, 0xe0, 0x09, 0x79, 0x77, 0x79,
    0x1c, 0x9f, 0x35, 0x9e, 0xfe, 0xcf, 0x4c, 0x9e, 0x7d, 0x0f, 0xce, 0x53, 0x2c, 0xb8, 0x01,
];

/// Real 2×2 lossless grayscale bare JPEG XL codestream: [0, 85, 170, 255].
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const GRAY_2X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x10, 0x10, 0x14, 0x37, 0x02, 0x08, 0x02, 0x01, 0x00, 0x9c, 0x02, 0x4b, 0x18,
    0x9b, 0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
    0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0x79, 0xe4, 0x9e, 0xbe, 0xa0, 0x73, 0xef,
    0xad, 0xaa, 0xaa, 0x7a, 0x49, 0x92, 0x24, 0x04, 0xd4, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0x33, 0x33,
    0xf3, 0xaa, 0xfe, 0xee, 0xee, 0xee, 0x2e, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7,
    0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff,
    0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39,
    0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe,
    0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d,
    0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
    0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0xf7, 0x05, 0x80, 0x00, 0xf0, 0x50, 0x3d,
    0x54, 0x0f, 0x15, 0x16, 0x0c,
];

/// Real 2×2 lossless grayscale+alpha bare JPEG XL codestream:
/// [200, 128], [0, 0], [100, 255], [255, 64]
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const GRAY_ALPHA_2X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x10, 0xb0, 0x28, 0x6e, 0x04, 0x08, 0x08, 0x10, 0x00, 0xb8, 0x02, 0x4b, 0x18,
    0x9b, 0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
    0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0x79, 0xe4, 0x9e, 0xbe, 0xa0, 0x73, 0xef,
    0xad, 0xaa, 0xaa, 0x7a, 0x49, 0x92, 0x24, 0x04, 0xd4, 0xdd, 0xdd, 0xdd, 0xdd, 0xdd, 0x33, 0x33,
    0xf3, 0xaa, 0xfe, 0xee, 0xee, 0xee, 0x2e, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39, 0xe7,
    0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe, 0xff,
    0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d, 0x39,
    0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa, 0xfe,
    0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0x37, 0xfc, 0xbf, 0x7f, 0xcf, 0x7f, 0x0f, 0x8d,
    0x39, 0xe7, 0x5c, 0x6b, 0x9f, 0x7b, 0x93, 0x24, 0x49, 0x08, 0xa8, 0xaa, 0xaa, 0xaa, 0xaa, 0xaa,
    0xfe, 0xff, 0xff, 0x9f, 0x7b, 0x5f, 0x77, 0x77, 0x77, 0xf7, 0x05, 0x0e, 0x00, 0x10, 0x00, 0x9e,
    0xfe, 0xf7, 0xf6, 0x71, 0xf4, 0xec, 0x7b, 0x00, 0x9e, 0x36, 0xc1, 0x0d,
];

/// Real 2×2 animated 2-frame JPEG XL codestream (frame 0 red, frame 1 blue).
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const ANIM_2FRAME_2X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x10, 0x41, 0x13, 0x00, 0x88, 0x09, 0x08, 0x00, 0x01, 0x00, 0x44, 0x00, 0x4b,
    0x12, 0xa5, 0x42, 0x85, 0x24, 0xd6, 0x68, 0x60, 0xfb, 0xc6, 0x07, 0x20, 0xc7, 0x7d, 0xac, 0x03,
    0x08, 0x00, 0x05, 0x00, 0x44, 0x00, 0x4b, 0x12, 0xa5, 0x42, 0x85, 0x24, 0xd6, 0x68, 0x60, 0xfb,
    0xc6, 0x07, 0x20, 0xc7, 0x7b, 0xac, 0x03,
];

/// Real 2×2 lossless RGB JPEG XL codestream tagged with Display P3 primaries and sRGB TRC:
/// [255, 0, 0], [0, 255, 0], [0, 0, 255], [180, 90, 40]
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
const DISPLAY_P3_2X2: &[u8] = &[
    0xff, 0x0a, 0x08, 0x10, 0x10, 0x90, 0xc9, 0x8d, 0x08, 0x02, 0x01, 0x00, 0xd4, 0x02, 0x4b, 0x18,
    0x9b, 0x9c, 0x71, 0x84, 0x03, 0x38, 0x80, 0x03, 0x38, 0x20, 0x4a, 0xc0, 0x39, 0x05, 0x01, 0x00,
    0x20, 0x44, 0x80, 0x08, 0x10, 0x01, 0x22, 0x40, 0xe4, 0xf9, 0x97, 0x7b, 0xfa, 0x1e, 0x5a, 0x67,
    0xef, 0x53, 0x55, 0x75, 0x6f, 0x92, 0x24, 0x09, 0x01, 0x75, 0x77, 0x77, 0x77, 0x77, 0xf7, 0xff,
    0xff, 0xff, 0x5b, 0xf5, 0x66, 0x66, 0x66, 0x66, 0xe0, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68, 0xcc,
    0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55, 0xf5,
    0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b, 0x68,
    0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55, 0x55,
    0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0xe1, 0xff, 0xfd, 0x7b, 0xfe, 0x7b,
    0x68, 0xcc, 0x39, 0xe7, 0x5a, 0xfb, 0xdc, 0x9b, 0x24, 0x49, 0x42, 0x40, 0x55, 0x55, 0x55, 0x55,
    0x55, 0xf5, 0xff, 0xff, 0xff, 0xdc, 0xfb, 0xba, 0xbb, 0xbb, 0xbb, 0x2f, 0x10, 0x05, 0x00, 0x87,
    0xff, 0xb3, 0x72, 0x9c, 0x71, 0xf4, 0x3f, 0x69, 0x87, 0xbf, 0xc3, 0xff, 0xe8, 0x7f, 0x8c, 0x47,
    0x66, 0x08, 0x02,
];

fn bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn wrap_in_jxl_container(boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut out = JXL_CONTAINER_SIG.to_vec();
    out.extend_from_slice(&bmff_box(b"ftyp", b"jxl \0\0\0\0jxl "));
    for b in boxes {
        out.extend_from_slice(b);
    }
    out
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
struct BitWriter {
    bytes: Vec<u8>,
    bit_pos: usize,
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
impl BitWriter {
    fn new() -> Self {
        Self { bytes: Vec::new(), bit_pos: 0 }
    }

    fn push(&mut self, val: u32, n: usize) {
        for i in 0..n {
            if self.bit_pos.is_multiple_of(8) {
                self.bytes.push(0);
            }
            if (val >> i) & 1 != 0 {
                let idx = self.bit_pos / 8;
                self.bytes[idx] |= 1 << (self.bit_pos % 8);
            }
            self.bit_pos += 1;
        }
    }

    fn push_u32_9bit(&mut self, val: u32) {
        self.push(0, 2); // selector 0: 1 + u(9)
        self.push(val - 1, 9);
    }

    fn zero_pad_to_byte(self) -> Vec<u8> {
        self.bytes
    }
}

/// Builds a 3×2 bare JPEG XL codestream with the given `orientation` (`1..=8`) by writing a valid
/// `ImageHeader` (`extra_fields = true`) followed by `RGB_LOSSLESS_3X2`'s frame bytes (starting at
/// byte offset 6).
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn rgb_3x2_with_orientation(orientation: u32) -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push(0x0aff, 16); // JXL signature
    // SizeHeader: div8 = 0, height = 2, ratio = 0, width = 3
    bw.push(0, 1);
    bw.push_u32_9bit(2);
    bw.push(0, 3);
    bw.push_u32_9bit(3);
    // ImageMetadata:
    bw.push(0, 1); // all_default = false
    bw.push(1, 1); // extra_fields = true
    bw.push(orientation - 1, 3); // orientation = 1 + u(3)
    bw.push(0, 1); // have_intrinsic_size = false
    bw.push(0, 1); // have_preview = false
    bw.push(0, 1); // have_animation = false
    // BitDepth: float_sample = 0, bits_per_sample = 8 (selector 0 -> 8)
    bw.push(0, 1);
    bw.push(0, 2);
    bw.push(1, 1); // modular_16bit_buffers = true
    bw.push(0, 2); // num_extra = 0 (selector 0)
    bw.push(0, 1); // xyb_encoded = false
    bw.push(1, 1); // colour_encoding.all_default = true (sRGB)
    bw.push(1, 1); // tone_mapping.all_default = true (present because extra_fields = true)
    bw.push(0, 2); // extensions = 0 (U64 selector 0)
    bw.push(1, 1); // default_m = true (no preview/transform metadata)
    let mut out = bw.zero_pad_to_byte();
    out.extend_from_slice(&RGB_LOSSLESS_3X2[6..]);
    out
}

/// Builds a 2×2 bare JPEG XL codestream with `alpha_associated = true` (premultiplied alpha) using
/// `RGBA_STRAIGHT_2X2`'s frame bytes (starting at byte offset 6).
#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn rgba_2x2_premultiplied() -> Vec<u8> {
    let mut bw = BitWriter::new();
    bw.push(0x0aff, 16); // JXL signature
    // SizeHeader: div8 = 0, height = 2, ratio = 1 (square 2x2)
    bw.push(0, 1);
    bw.push_u32_9bit(2);
    bw.push(1, 3);
    // ImageMetadata:
    bw.push(0, 1); // all_default = false
    bw.push(0, 1); // extra_fields = false
    bw.push(0, 1); // BitDepth: float_sample = 0
    bw.push(0, 2); // bits_per_sample = 8
    bw.push(1, 1); // modular_16bit_buffers = true
    bw.push(1, 2); // num_extra = 1 (selector 1)
    // ExtraChannelInfo:
    bw.push(0, 1); // default_alpha_channel = false
    bw.push(0, 2); // ty = Alpha (enum selector 0 -> 0)
    bw.push(0, 1); // BitDepth: float_sample = 0
    bw.push(0, 2); // bits_per_sample = 8
    bw.push(0, 2); // dim_shift = 0 (selector 0)
    bw.push(0, 2); // name len = 0 (U32 selector 0)
    bw.push(1, 1); // alpha_associated = true
    bw.push(0, 1); // xyb_encoded = false
    bw.push(1, 1); // colour_encoding.all_default = true (sRGB)
    bw.push(0, 2); // extensions = 0
    bw.push(1, 1); // default_m = true
    let mut out = bw.zero_pad_to_byte();
    out.extend_from_slice(&RGBA_STRAIGHT_2X2[6..]);
    out
}

#[test]
fn jxl_sniffing_detects_bare_codestream_and_container_only() {
    assert!(is_jxl(RGB_LOSSLESS_3X2));
    assert!(is_jxl(&wrap_in_jxl_container(&[bmff_box(b"jxlc", RGB_LOSSLESS_3X2)])));
    assert!(!is_jxl(b""));
    assert!(!is_jxl(b"\x89PNG\r\n\x1a\n"));
    assert!(!is_jxl(&[0xff, 0xd8, 0xff, 0xe0]));
    assert!(!is_jxl(b"\x00\x00\x00\x1cftypavif\x00\x00\x00\x00"));
}

#[test]
fn working_memory_budget_scales_for_multimegapixel_photos_and_bounds_extremes() {
    // 12 MP (4000×3000) fits in Rune's 256 MiB RGBA8 limit (48 MB) and needs ~26-48 B/px of
    // f32 working planes in jxl-oxide (~312-576 MB).
    let twelve_mp = working_memory_budget(4000, 3000);
    assert!(
        twelve_mp >= 400 * 1024 * 1024,
        "12 MP working budget must comfortably exceed 26 B/px (~312 MB), got {twelve_mp}"
    );
    assert_eq!(working_memory_budget(1, 1), (MIN_WORKING_BYTES + WORKING_BYTES_PER_PIXEL) as usize);
    assert_eq!(
        working_memory_budget(u32::MAX, u32::MAX) as u64,
        MAX_WORKING_BYTES.min(usize::MAX as u64)
    );
}

#[cfg(not(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn jxl_without_feature_returns_actionable_error() {
    let err = rgba_with_limits(RGB_LOSSLESS_3X2, ImageLimits::new()).unwrap_err();
    assert!(err.0.contains("`jxl`"), "unexpected error: {err}");
    let container = wrap_in_jxl_container(&[bmff_box(b"jxlc", RGB_LOSSLESS_3X2)]);
    let err = rgba_with_limits(&container, ImageLimits::new()).unwrap_err();
    assert!(err.0.contains("`jxl`"), "unexpected error: {err}");
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_decodes_bare_codestream_and_isobmff_jxlc_and_split_jxlp_containers() {
    let expected = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255,
        255, 255, 0, 255, 0, 255, 255, 255, 255, 0, 255, 255,
    ];
    assert_eq!(rgba_with_limits(RGB_LOSSLESS_3X2, ImageLimits::new()), Ok((3, 2, expected.clone())));

    let jxlc = wrap_in_jxl_container(&[bmff_box(b"jxlc", RGB_LOSSLESS_3X2)]);
    assert_eq!(rgba_with_limits(&jxlc, ImageLimits::new()), Ok((3, 2, expected.clone())));

    // Split across two `jxlp` boxes with an unrelated metadata box in between.
    let mut p0 = 0u32.to_be_bytes().to_vec();
    p0.extend_from_slice(&RGB_LOSSLESS_3X2[..32]);
    let mut p1 = (1u32 | 0x8000_0000).to_be_bytes().to_vec();
    p1.extend_from_slice(&RGB_LOSSLESS_3X2[32..]);
    let split = wrap_in_jxl_container(&[
        bmff_box(b"jxll", &[5]),
        bmff_box(b"jxlp", &p0),
        bmff_box(b"jxlp", &p1),
    ]);
    assert_eq!(rgba_with_limits(&split, ImageLimits::new()), Ok((3, 2, expected)));
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_decodes_lossy_xyb_and_downscales_via_image_cache() {
    let (w, h, rgba) = rgba_with_limits(RGB_LOSSY_8X8, ImageLimits::new()).unwrap();
    assert_eq!((w, h), (8, 8));
    let left = &rgba[(4 * 8 + 1) * 4..][..4];
    let right = &rgba[(4 * 8 + 6) * 4..][..4];
    assert!(left[0] > 200 && left[2] < 50 && left[3] == 255, "left red: {left:?}");
    assert!(right[2] > 200 && right[0] < 50 && right[3] == 255, "right blue: {right:?}");

    let decoded = crate::decode_scaled(RGB_LOSSY_8X8, 4).unwrap();
    assert_eq!((decoded.mips[0].width, decoded.mips[0].height), (4, 4));
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_decodes_straight_alpha_premultiplied_alpha_gray_and_gray_alpha() {
    assert_eq!(
        rgba_with_limits(RGBA_STRAIGHT_2X2, ImageLimits::new()),
        Ok((
            2,
            2,
            vec![
                200, 100, 50, 128, 0, 0, 0, 0,
                255, 0, 0, 255, 0, 0, 255, 64,
            ]
        ))
    );

    // Same stored channel samples interpreted as associated (premultiplied) alpha:
    // pixel 0 (a=128/255): (200/128 -> 255, 100/128*255 = 199, 50/128*255 = 100, 128)
    // pixel 1 (a=0): [0, 0, 0, 0]
    // pixel 2 (a=255): [255, 0, 0, 255]
    // pixel 3 (a=64/255): (0, 0, 255/64 -> 255, 64)
    let premul = rgba_2x2_premultiplied();
    let (pw, ph, prgba) = rgba_with_limits(&premul, ImageLimits::new()).unwrap();
    assert_eq!((pw, ph), (2, 2));
    assert_eq!(&prgba[0..4], &[255, 199, 100, 128], "unpremultiplied pixel 0");
    assert_eq!(&prgba[4..8], &[0, 0, 0, 0], "zero alpha stays zero");
    assert_eq!(&prgba[8..12], &[255, 0, 0, 255], "opaque pixel unchanged");
    assert_eq!(&prgba[12..16], &[0, 0, 255, 64], "saturated premul blue clamps to 255");

    assert_eq!(
        rgba_with_limits(GRAY_2X2, ImageLimits::new()),
        Ok((
            2,
            2,
            vec![
                0, 0, 0, 255, 85, 85, 85, 255,
                170, 170, 170, 255, 255, 255, 255, 255,
            ]
        ))
    );

    assert_eq!(
        rgba_with_limits(GRAY_ALPHA_2X2, ImageLimits::new()),
        Ok((
            2,
            2,
            vec![
                200, 200, 200, 128, 0, 0, 0, 0,
                100, 100, 100, 255, 255, 255, 255, 64,
            ]
        ))
    );
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_applies_orientation_once_even_with_matching_exif_box() {
    use std::sync::Arc;

    // 3×2 stored image with orientation = 6 (rotate 90° CW -> 2×3):
    // Stored rows:
    //   y=0: [R, G, B]
    //   y=1: [Y, C, M]
    // After 90° CW rotation (2×3):
    //   y=0: [Y, R]
    //   y=1: [C, G]
    //   y=2: [M, B]
    let oriented_cs = rgb_3x2_with_orientation(6);
    let expected = vec![
        255, 255, 0, 255, 255, 0, 0, 255,
        0, 255, 255, 255, 0, 255, 0, 255,
        255, 0, 255, 255, 0, 0, 255, 255,
    ];
    assert_eq!(rgba_with_limits(&oriented_cs, ImageLimits::new()), Ok((2, 3, expected.clone())));

    // Wrap the oriented codestream in an ISO-BMFF container that ALSO carries an Exif box with
    // Orientation = 6 (the exact double-rotation trap described in issue #3440).
    let mut exif = vec![0, 0, 0, 0]; // 4-byte TIFF offset in JXL Exif box
    exif.extend_from_slice(b"II*\0");
    exif.extend_from_slice(&8u32.to_le_bytes());
    exif.extend_from_slice(&1u16.to_le_bytes());
    exif.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
    exif.extend_from_slice(&0u32.to_le_bytes());
    let with_exif = wrap_in_jxl_container(&[
        bmff_box(b"Exif", &exif),
        bmff_box(b"jxlc", &oriented_cs),
    ]);

    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let img = cache.load(with_exif);
    assert_eq!(img.wait(), Ok([2, 3]), "orientation must be applied once, not twice");
    let (w, h, rgba) = img.to_rgba().unwrap();
    assert_eq!((w, h), (2, 3));
    assert_eq!(rgba, expected);
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_converts_display_p3_to_srgb_and_decodes_animated_first_frame() {
    // Display P3 [180, 90, 40] shifts when converted to sRGB (more red, less green).
    let (w, h, p3_rgba) = rgba_with_limits(DISPLAY_P3_2X2, ImageLimits::new()).unwrap();
    assert_eq!((w, h), (2, 2));
    let warm = &p3_rgba[12..16];
    assert!(
        warm[0] > 180 && warm[1] < 90 && warm[3] == 255,
        "Display P3 warm orange must convert to sRGB, got {warm:?}"
    );

    // Animated 2-frame JXL (frame 0 red, frame 1 blue) decodes keyframe 0 cleanly.
    let (aw, ah, anim_rgba) = rgba_with_limits(ANIM_2FRAME_2X2, ImageLimits::new()).unwrap();
    assert_eq!((aw, ah), (2, 2));
    assert_eq!(&anim_rgba[0..4], &[255, 0, 0, 255], "animated JXL must render frame 0");
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_enforces_image_limits_before_allocating_while_allowing_exact_rgba_budget() {
    // Tighter side, pixel, and alloc caps reject before decoding.
    assert!(rgba_with_limits(RGB_LOSSLESS_3X2, ImageLimits::new().with_max_side(2)).is_err());
    assert!(rgba_with_limits(RGB_LOSSLESS_3X2, ImageLimits::new().with_max_pixels(5)).is_err());
    assert!(rgba_with_limits(RGB_LOSSLESS_3X2, ImageLimits::new().with_max_alloc(3 * 2 * 4 - 1)).is_err());

    // Exact decoded RGBA8 budget (24 bytes!) must succeed — working planes are budgeted
    // separately from the 4 B/px RGBA8 ceiling (issue #3440).
    let exact = ImageLimits::new()
        .with_max_side(3)
        .with_max_pixels(6)
        .with_max_alloc(3 * 2 * 4);
    assert_eq!(rgba_with_limits(RGB_LOSSLESS_3X2, exact).map(|(w, h, _)| (w, h)), Ok((3, 2)));

    // Oversized header (above MAX_SIDE) is rejected in preflight without allocating.
    let huge = [0xff, 0x0a, 0x00, 0x00, 0x04, 0x00, 0x00, 0x01]; // truncated/oversized
    assert!(rgba_with_limits(&huge, ImageLimits::new()).is_err());

    // Truncated codestream fails cleanly with no panic.
    assert!(rgba_with_limits(&RGB_LOSSLESS_3X2[..8], ImageLimits::new()).is_err());
}

#[cfg(all(feature = "jxl", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[test]
fn jxl_rgba_stream_handles_multi_chunk_parity_and_rejects_short_or_trailing() {
    let scratch = codec::STREAM_SCRATCH_SAMPLES;
    assert_eq!(scratch % 4, 0);
    let incomplete = Err(ImageError("JPEG XL: incomplete RGBA pixel stream".into()));

    let run = |src: &[u8], rgba_len: usize, chunk_cap: usize| -> Result<Vec<u8>, ImageError> {
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(rgba_len).unwrap();
        let cap = pixels.capacity();
        let mut pos = 0usize;
        let res = codec::read_rgba_stream(&mut pixels, rgba_len, |buf| {
            assert!(!buf.is_empty() && buf.len() <= scratch);
            assert_eq!(buf.len() % 4, 0);
            let n = (src.len() - pos).min(buf.len()).min(chunk_cap);
            buf[..n].copy_from_slice(&src[pos..pos + n]);
            pos += n;
            n
        });
        assert_eq!(pixels.capacity(), cap, "must not reallocate past reserved rgba_len");
        res.map(|()| pixels)
    };

    for rgba_len in [0usize, 16, scratch, scratch * 2 + 12] {
        let expected: Vec<u8> = (0..rgba_len)
            .map(|i| ((i.wrapping_mul(37)) ^ (i >> 4)).wrapping_add(1) as u8)
            .collect();
        for chunk_cap in [scratch, 100, 4] {
            assert_eq!(run(&expected, rgba_len, chunk_cap), Ok(expected.clone()));
            if rgba_len >= 4 {
                assert_eq!(run(&expected[..rgba_len - 4], rgba_len, chunk_cap), incomplete);
                assert_eq!(run(&[], rgba_len, chunk_cap), incomplete);
            }
            for extra in [1usize, 4] {
                let mut trailing = expected.clone();
                trailing.extend(std::iter::repeat_n(0xA5, extra));
                assert_eq!(run(&trailing, rgba_len, chunk_cap), incomplete);
            }
        }
    }
}
