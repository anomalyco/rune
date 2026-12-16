#![forbid(unsafe_code)]
#![allow(dead_code)]

//! PNG decode/encode test helpers for `rune` unit tests backed directly by `rune-codecs`.
//!
//! Available under `cfg(all(test, not(target_arch = "wasm32")))` so tests continue to compile and
//! run with `--no-default-features` without pulling the external `image` or `png` crates.

use std::ops::Index;
use std::path::Path;

use rune_codecs::DecodeLimits;
use rune_codecs::png::{decode_rgba8, encode_gray8, encode_rgba8, read_header};

/// Single straight-alpha RGBA8 pixel matching the `.0` tuple field and indexing ergonomics of
/// `image::Rgba<u8>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rgba(pub(crate) [u8; 4]);

impl Index<usize> for Rgba {
    type Output = u8;

    #[inline]
    fn index(&self, index: usize) -> &u8 {
        &self.0[index]
    }
}

/// Straight-alpha RGBA8 pixel buffer for unit-test snapshots and synthetic PNG fixtures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RgbaImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

impl RgbaImage {
    #[inline]
    pub(crate) fn from_pixel(width: u32, height: u32, pixel: [u8; 4]) -> Self {
        Self { width, height, data: pixel.repeat((width as usize) * (height as usize)) }
    }

    #[inline]
    pub(crate) fn from_fn(width: u32, height: u32, mut f: impl FnMut(u32, u32) -> [u8; 4]) -> Self {
        let mut data = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&f(x, y));
            }
        }
        Self { width, height, data }
    }

    pub(crate) fn save(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let bytes = encode_rgba8(self.width, self.height, &self.data).map_err(|e| e.to_string())?;
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    pub(crate) fn to_png(&self) -> Result<Vec<u8>, String> {
        encode_rgba8(self.width, self.height, &self.data).map_err(|e| e.to_string())
    }

    #[inline]
    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub(crate) fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    pub(crate) fn as_raw(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub(crate) fn into_raw(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub(crate) fn get_pixel(&self, x: u32, y: u32) -> Rgba {
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        Rgba([self.data[off], self.data[off + 1], self.data[off + 2], self.data[off + 3]])
    }

    #[inline]
    pub(crate) fn pixels(&self) -> impl Iterator<Item = Rgba> {
        self.data.as_chunks::<4>().0.iter().copied().map(Rgba)
    }

    pub(crate) fn crop(&self, x: u32, y: u32, width: u32, height: u32) -> Self {
        let src_stride = (self.width as usize) * 4;
        let row_bytes = (width as usize) * 4;
        let x_off = (x as usize) * 4;
        let mut data = Vec::with_capacity(row_bytes * (height as usize));
        for row in 0..(height as usize) {
            let start = ((y as usize) + row) * src_stride + x_off;
            data.extend_from_slice(&self.data[start..start + row_bytes]);
        }
        Self { width, height, data }
    }
}

pub(crate) fn open(path: impl AsRef<Path>) -> Result<RgbaImage, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    load_from_memory(&bytes)
}

pub(crate) fn load_from_memory(bytes: &[u8]) -> Result<RgbaImage, String> {
    let decoded = decode_rgba8(bytes, DecodeLimits::default()).map_err(|e| e.to_string())?;
    Ok(RgbaImage { width: decoded.info.width, height: decoded.info.height, data: decoded.pixels })
}

pub(crate) fn dimensions(path: impl AsRef<Path>) -> Result<(u32, u32), String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let header = read_header(&bytes).map_err(|e| e.to_string())?;
    Ok((header.width, header.height))
}

pub(crate) fn save_gray8(
    path: impl AsRef<Path>,
    width: u32,
    height: u32,
    gray: &[u8],
) -> Result<(), String> {
    let bytes = encode_gray8(width, height, gray).map_err(|e| e.to_string())?;
    std::fs::write(path, bytes).map_err(|e| e.to_string())
}

pub(crate) fn encode_solid_rgba(width: u32, height: u32, pixel: [u8; 4]) -> Vec<u8> {
    encode_rgba8(width, height, &pixel.repeat((width as usize) * (height as usize)))
        .expect("encode solid RGBA8 PNG")
}

pub(crate) fn encode_solid_apng(
    width: u32,
    height: u32,
    frames: &[([u8; 4], u16, u16)],
) -> Vec<u8> {
    let png_chunks = |data: &[u8]| -> Vec<([u8; 4], Vec<u8>)> {
        let mut out = Vec::new();
        let mut pos = 8;
        while pos + 12 <= data.len() {
            let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
            let body = data[pos + 8..pos + 8 + len].to_vec();
            out.push((kind, body));
            pos += 12 + len;
        }
        out
    };
    let push_chunk = |out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let mut crc = !0u32;
        for &b in kind.iter().chain(body.iter()) {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        out.extend_from_slice(&(!crc).to_be_bytes());
    };
    let fctl = |seq: u32, num: u16, den: u16| {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&width.to_be_bytes());
        b.extend_from_slice(&height.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&num.to_be_bytes());
        b.extend_from_slice(&den.to_be_bytes());
        b.push(0); // dispose_op = APNG_DISPOSE_OP_NONE
        b.push(0); // blend_op = APNG_BLEND_OP_SOURCE
        b
    };

    let p0 = png_chunks(&encode_solid_rgba(width, height, frames[0].0));
    let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
    let ihdr = &p0.iter().find(|(k, _)| k == b"IHDR").expect("IHDR").1;
    push_chunk(&mut apng, b"IHDR", ihdr);
    let mut actl = [0u8; 8];
    actl[0..4].copy_from_slice(&(frames.len() as u32).to_be_bytes());
    push_chunk(&mut apng, b"acTL", &actl);
    push_chunk(&mut apng, b"fcTL", &fctl(0, frames[0].1, frames[0].2));
    for (k, body) in &p0 {
        if k == b"IDAT" {
            push_chunk(&mut apng, b"IDAT", body);
        }
    }
    let mut seq = 1u32;
    for &(rgba, num, den) in &frames[1..] {
        push_chunk(&mut apng, b"fcTL", &fctl(seq, num, den));
        seq += 1;
        let pi = png_chunks(&encode_solid_rgba(width, height, rgba));
        for (k, body) in &pi {
            if k == b"IDAT" {
                let mut fdat = Vec::with_capacity(4 + body.len());
                fdat.extend_from_slice(&seq.to_be_bytes());
                fdat.extend_from_slice(body);
                push_chunk(&mut apng, b"fdAT", &fdat);
                seq += 1;
            }
        }
    }
    push_chunk(&mut apng, b"IEND", &[]);
    apng
}
