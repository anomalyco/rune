//! Arbitrary-ratio area resampling of sRGB pixels in linear-premultiplied light.

use super::srgb::SRGB;
use super::{byte, col_spans};

pub(super) trait SourcePixel {
    const OPAQUE: bool;
    fn rgb(&self) -> [u8; 3];
    fn alpha(&self) -> f32;
}

impl SourcePixel for [u8; 4] {
    const OPAQUE: bool = false;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { [self[0], self[1], self[2]] }
    #[inline(always)]
    fn alpha(&self) -> f32 { self[3] as f32 / 255.0 }
}

impl SourcePixel for [u8; 3] {
    const OPAQUE: bool = true;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { *self }
    #[inline(always)]
    fn alpha(&self) -> f32 { 1.0 }
}

/// Area-resamples straight-alpha sRGB RGBA8 `(w × h)` down to `(nw × nh)` in linear-premultiplied
/// light, returning straight-alpha sRGB RGBA8.
pub(super) fn downsample_rgba(w: u32, h: u32, src: &[u8], nw: u32, nh: u32) -> Vec<u8> {
    downsample_area(w, h, src.as_chunks::<4>().0, nw, nh)
}

/// Area-resamples sRGB pixels (`[u8; 4]` straight RGBA8 or `[u8; 3]` opaque RGB8) from `(w × h)`
/// down to `(nw × nh)` in linear-premultiplied light, returning straight-alpha sRGB RGBA8.
pub(super) fn downsample_area<P: SourcePixel>(w: u32, h: u32, src: &[P], nw: u32, nh: u32) -> Vec<u8> {
    let srgb = &*SRGB;
    let spans = col_spans(w, nw);
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    let mut row_sum = vec![[0.0f64; 4]; nw as usize];
    let hf = f64::from(h);
    let nhf = f64::from(nh);
    let w_usize = w as usize;
    for y in 0..nh {
        row_sum.fill([0.0; 4]);
        let y0 = (f64::from(y) * hf / nhf).min(hf);
        let y1 = if y + 1 == nh { hf } else { (f64::from(y + 1) * hf / nhf).min(hf) };
        let sy_start = y0.floor() as u32;
        let sy_end = (y1.ceil() as u32).min(h);
        for sy in sy_start..sy_end {
            let wy = (f64::from(sy + 1).min(y1) - f64::from(sy).max(y0)).max(0.0);
            if wy == 0.0 { continue; }
            let src_row = &src[sy as usize * w_usize..(sy as usize + 1) * w_usize];
            for (span, acc) in spans.iter().zip(&mut row_sum) {
                for sx in span.sx_start..span.sx_end {
                    let wx = (f64::from(sx + 1).min(span.x1) - f64::from(sx).max(span.x0)).max(0.0);
                    let weight = wx * wy;
                    let p = &src_row[sx as usize];
                    let aw = if P::OPAQUE { weight } else { f64::from(p.alpha()) * weight };
                    let [r, g, b] = p.rgb();
                    acc[0] += f64::from(srgb.decode[r as usize]) * aw;
                    acc[1] += f64::from(srgb.decode[g as usize]) * aw;
                    acc[2] += f64::from(srgb.decode[b as usize]) * aw;
                    acc[3] += aw;
                }
            }
        }
        let y_span = (y1 - y0).max(f64::EPSILON);
        for (span, sum) in spans.iter().zip(&row_sum) {
            if P::OPAQUE {
                let inv_w = if sum[3] > 0.0 { 1.0 / sum[3] } else { 0.0 };
                out.extend_from_slice(&[
                    srgb.encode((sum[0] * inv_w) as f32, 255),
                    srgb.encode((sum[1] * inv_w) as f32, 255),
                    srgb.encode((sum[2] * inv_w) as f32, 255),
                    255,
                ]);
            } else {
                let area = (span.x1 - span.x0).max(f64::EPSILON) * y_span;
                let a = byte((sum[3] / area) as f32);
                if a == 0 || sum[3] <= 0.0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let inv_a = 1.0 / sum[3];
                    out.extend_from_slice(&[
                        srgb.encode((sum[0] * inv_a) as f32, 255),
                        srgb.encode((sum[1] * inv_a) as f32, 255),
                        srgb.encode((sum[2] * inv_a) as f32, 255),
                        a,
                    ]);
                }
            }
        }
    }
    out
}
