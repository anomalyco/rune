//! [`Cursor::Image`](crate::Cursor::Image) pixels for the OS: decoding, scaling, and a bounded
//! cache of the OS cursors made from them. On web the browser decodes and scales a PNG `Blob` URL
//! itself, from the CSS `format_css` writes.

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
use std::borrow::Cow;
#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::num::NonZeroU64;

use crate::cursor::{CursorImage, CursorSource};
#[cfg(any(target_arch = "wasm32", feature = "png", test, feature = "test-hooks"))]
use crate::cursor::MAX_SIDE;

/// Pixels per point in a [`CursorImage::png`] PNG.
#[doc(hidden)] pub const SOURCE_SCALE: f32 = 2.0;
#[doc(hidden)] pub const MAX_ENTRIES: usize = 32;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const MAX_BYTES: usize = 8 << 20;
/// Largest side a resampled cursor output may reach, in pixels (lets 256 px 1x cursors scale
/// cleanly up to 4x high-DPI displays such as 512 px at 2x while capping extreme scale ratios
/// well within [`MAX_BYTES`]).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const MAX_RESAMPLED_SIDE: u32 = 1024;

/// Why a `w` × `h` px cursor PNG is refused: `what` it is relative to [`MAX_SIDE`].
#[cfg(any(target_arch = "wasm32", feature = "png", test, feature = "test-hooks"))]
#[cold]
#[inline(never)]
fn side_error(w: u32, h: u32, what: &str) -> String {
    format!("{w}×{h} px is {what} the {MAX_SIDE} px limit")
}

/// A PNG's size in pixels, read from its header.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn png_size(bytes: &[u8]) -> Option<[u32; 2]> {
    let header = bytes.get(..24)?;
    let side = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    (header[..8] == *b"\x89PNG\r\n\x1a\n" && header[12..16] == *b"IHDR").then(|| [side(16), side(20)])
}

/// Formats the CSS `cursor` value for a cursor image loaded from `url` at `scale` pixels per
/// point, clamping its hot spot (in CSS pixels / points) into the logical image bounds.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn format_css(size: [u32; 2], hot_pt: [f32; 2], scale: f32, url: &str) -> String {
    let [x, y] = [(hot_pt[0], size[0]), (hot_pt[1], size[1])].map(|(p, side)| {
        let max = ((side as f32 / scale).ceil().max(1.0) as u32) - 1;
        (p.floor().max(0.0) as u32).min(max)
    });
    format!("image-set(url(\"{url}\") {scale}x) {x} {y}, auto")
}

/// Prepares `image` for a web CSS `Blob` URL: validates static PNG bytes directly, or encodes an
/// interned RGBA cursor into PNG bytes (via `png` when enabled, or the dependency-free stored-block
/// PNG writer otherwise). Returns `(png_bytes, [w, h], hot_pt, scale)` on success or
/// `(diagnostic_byte_len, problem)` on failure.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn web_prepare(
    image: CursorImage,
) -> Result<(Cow<'static, [u8]>, [u32; 2], [f32; 2], f32), (usize, String)> {
    match image.source() {
        CursorSource::Png { bytes, hot_pt, .. } => {
            let [w, h] = png_size(bytes).ok_or_else(|| (bytes.len(), "not a PNG".to_string()))?;
            if w > MAX_SIDE || h > MAX_SIDE || w == 0 || h == 0 {
                return Err((bytes.len(), side_error(w, h, "empty or over")));
            }
            Ok((Cow::Borrowed(bytes), [w, h], hot_pt, SOURCE_SCALE))
        }
        CursorSource::Rgba { id, hot_px, scale_bits, .. } => {
            let entry = crate::cursor::lookup_rgba(id)
                .ok_or_else(|| (0, "RGBA cursor image was evicted from the pool".to_string()))?;
            let len = entry.rgba.len();
            let png = rune_transfer::drag_out::encode_png(entry.width, entry.height, &entry.rgba)
                .ok_or_else(|| (len, "failed to encode RGBA cursor image as PNG".to_string()))?;
            let scale = f32::from_bits(scale_bits);
            let hot_pt = [f32::from(hot_px[0]) / scale, f32::from(hot_px[1]) / scale];
            Ok((Cow::Owned(png), [entry.width, entry.height], hot_pt, scale))
        }
    }
}

/// The CSS `cursor` value for `image` loaded from `url`, with the hot spot clamped into it in
/// CSS pixels.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn css(image: CursorImage, url: &str) -> Result<String, String> {
    match image.source() {
        CursorSource::Png { bytes, hot_pt, .. } => {
            let [w, h] = png_size(bytes).ok_or("not a PNG")?;
            if w > MAX_SIDE || h > MAX_SIDE || w == 0 || h == 0 {
                return Err(side_error(w, h, "empty or over"));
            }
            Ok(format_css([w, h], hot_pt, SOURCE_SCALE, url))
        }
        CursorSource::Rgba { id, hot_px, scale_bits, .. } => {
            let entry = crate::cursor::lookup_rgba(id)
                .ok_or_else(|| "RGBA cursor image was evicted from the pool".to_string())?;
            let scale = f32::from_bits(scale_bits);
            let hot_pt = [f32::from(hot_px[0]) / scale, f32::from(hot_px[1]) / scale];
            Ok(format_css([entry.width, entry.height], hot_pt, scale, url))
        }
    }
}

/// A cursor image at `scale` pixels per point: straight-alpha RGBA, hot spot in pixels.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct Decoded {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub hot: [u32; 2],
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub scale: f32,
}

/// Decodes `image` and resamples it to `scale` pixels per point (the OS cursor's own scale),
/// clamping its hot spot into the result.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn decode(image: CursorImage, scale: f32) -> Result<Decoded, String> {
    match image.source() {
        CursorSource::Png { bytes, hot_pt, crisp } => decode_png(bytes, hot_pt, crisp, scale),
        CursorSource::Rgba { id, hot_px, scale_bits, .. } => {
            decode_rgba(id, hot_px, f32::from_bits(scale_bits), scale)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_png(bytes: &'static [u8], hot_pt: [f32; 2], crisp: bool, scale: f32) -> Result<Decoded, String> {
    #[cfg(feature = "png")]
    {
        let src = crate::image::png_rgba8(bytes).map_err(|e| e.to_string())?;
        let (w, h) = src.dimensions();
        if w > MAX_SIDE || h > MAX_SIDE {
            return Err(side_error(w, h, "over"));
        }
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { SOURCE_SCALE };
        let k = scale / SOURCE_SCALE;
        let (width, height) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let rgba = match ((width, height) == (w, h), crisp) {
            (true, _) => src.into_raw(),
            (false, true) => resize_nearest(src.as_raw(), w, h, width, height),
            (false, false) => resample_triangle_premul(src.as_raw(), w, h, width, height),
        };
        let hot = [(hot_pt[0], width), (hot_pt[1], height)]
            .map(|(p, side)| ((p * scale).floor().max(0.0) as u32).min(side - 1));
        Ok(Decoded { rgba, width, height, hot, scale })
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (bytes, hot_pt, crisp, scale);
        Err("image cursors need rune's `png` feature".into())
    }
}

/// Decodes a runtime RGBA cursor directly without requiring the `png` feature, resampling via
/// [`resample_triangle_premul`] only when `target_scale != src_scale`.
#[cfg(not(target_arch = "wasm32"))]
fn decode_rgba(
    id: NonZeroU64,
    hot_px: [u16; 2],
    src_scale: f32,
    scale: f32,
) -> Result<Decoded, String> {
    let entry = crate::cursor::lookup_rgba(id)
        .ok_or_else(|| "RGBA cursor image was evicted from the pool".to_string())?;
    let target_scale = if scale.is_finite() && scale > 0.0 { scale } else { src_scale };
    if target_scale == src_scale {
        let hot = [
            u32::from(hot_px[0]).min(entry.width - 1),
            u32::from(hot_px[1]).min(entry.height - 1),
        ];
        return Ok(Decoded {
            rgba: entry.rgba.to_vec(),
            width: entry.width,
            height: entry.height,
            hot,
            scale: target_scale,
        });
    }
    let raw_k = target_scale / src_scale;
    let max_k = MAX_RESAMPLED_SIDE as f32 / entry.width.max(entry.height) as f32;
    let k = raw_k.min(max_k);
    let effective_scale = if raw_k <= max_k { target_scale } else { src_scale * k };
    let width = ((entry.width as f32 * k).round() as u32).clamp(1, MAX_RESAMPLED_SIDE);
    let height = ((entry.height as f32 * k).round() as u32).clamp(1, MAX_RESAMPLED_SIDE);
    let rgba = if (width, height) == (entry.width, entry.height) {
        entry.rgba.to_vec()
    } else {
        resample_triangle_premul(&entry.rgba, entry.width, entry.height, width, height)
    };
    let hot = [(hot_px[0], width), (hot_px[1], height)].map(|(p, side)| {
        ((f32::from(p) * effective_scale / src_scale).floor().max(0.0) as u32).min(side - 1)
    });
    Ok(Decoded { rgba, width, height, hot, scale: effective_scale })
}

/// Nearest-neighbour RGBA8 resizer for crisp pixel-art cursors, mapping destination pixel centres
/// back to source pixels with exact integer arithmetic.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "png", test, feature = "test-hooks")))]
#[doc(hidden)] pub fn resize_nearest(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let sw = src_w as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let src_px = src.as_chunks::<4>().0;
    let x_map: Vec<usize> = (0..dst_w)
        .map(|dx| (((2 * u64::from(dx) + 1) * u64::from(src_w)) / (2 * u64::from(dst_w))).min(u64::from(src_w - 1)) as usize)
        .collect();
    let mut out = vec![0u8; dw * dh * 4];
    for (dy, dst_row) in out.chunks_exact_mut(dw * 4).enumerate() {
        let sy = (((2 * dy as u64 + 1) * u64::from(src_h)) / (2 * u64::from(dst_h))).min(u64::from(src_h - 1)) as usize;
        let src_row = &src_px[sy * sw..(sy + 1) * sw];
        for (&sx, dst_px) in x_map.iter().zip(dst_row.as_chunks_mut::<4>().0) {
            *dst_px = src_row[sx];
        }
    }
    out
}

/// 1D triangle (tent) filter taps for one destination axis of length `dst_len` sampling from
/// `src_len`, matching `image::imageops::FilterType::Triangle` (support radius `1.0` when
/// upscaling, stretched to `src_len / dst_len` when downscaling so shrinking avoids aliasing).
#[cfg(not(target_arch = "wasm32"))]
fn triangle_taps(src_len: u32, dst_len: u32) -> (Vec<(usize, usize, usize)>, Vec<f32>) {
    let ratio = src_len as f32 / dst_len as f32;
    let scale = ratio.max(1.0);
    let max_idx = (src_len - 1) as f32;
    let mut spans = Vec::with_capacity(dst_len as usize);
    let mut weights = Vec::with_capacity(dst_len as usize * (scale.ceil() as usize * 2 + 2));
    for i in 0..dst_len {
        let center = (i as f32 + 0.5) * ratio - 0.5;
        let left = (center - scale).floor().max(0.0) as usize;
        let right = (center + scale).ceil().min(max_idx) as usize;
        let start = weights.len();
        let mut sum = 0.0f32;
        for s in left..=right {
            let d = ((s as f32 - center) / scale).abs();
            let w = (1.0 - d).max(0.0);
            weights.push(w);
            sum += w;
        }
        if sum > 0.0 {
            let inv = 1.0 / sum;
            for w in &mut weights[start..] {
                *w *= inv;
            }
            spans.push((left, right - left + 1, start));
        } else {
            weights.truncate(start);
            let nearest = center.round().clamp(0.0, max_idx) as usize;
            weights.push(1.0);
            spans.push((nearest, 1, start));
        }
    }
    (spans, weights)
}

/// Resizes in premultiplied alpha with a separable triangle filter, keeping `[f32; 4]`
/// between passes (matching `image::imageops::FilterType::Triangle`'s `Rgba32FImage`
/// intermediate) so transparent pixels' colour never bleeds or quantizes prematurely.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn resample_triangle_premul(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Vec::new();
    }
    let sw = src_w as usize;
    let sh = src_h as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    let premul: Vec<[u8; 4]> = src
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| {
            let a = u32::from(p[3]);
            [
                ((u32::from(p[0]) * a + 127) / 255) as u8,
                ((u32::from(p[1]) * a + 127) / 255) as u8,
                ((u32::from(p[2]) * a + 127) / 255) as u8,
                p[3],
            ]
        })
        .collect();

    // Vertical pass: `sw × sh` -> `sw × dh` in f32 (no intermediate u8 quantization, matching `image`).
    let vert: Vec<[f32; 4]> = if sh == dh {
        premul
            .into_iter()
            .map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2]), f32::from(p[3])])
            .collect()
    } else {
        let (y_spans, y_weights) = triangle_taps(src_h, dst_h);
        let mut tmp = vec![[0.0f32; 4]; sw * dh];
        for (&(top, count, w_off), dst_row) in y_spans.iter().zip(tmp.chunks_exact_mut(sw)) {
            for (dy_off, &w) in y_weights[w_off..w_off + count].iter().enumerate() {
                if w == 0.0 {
                    continue;
                }
                let src_row = &premul[(top + dy_off) * sw..(top + dy_off + 1) * sw];
                for (acc, p) in dst_row.iter_mut().zip(src_row) {
                    acc[0] += f32::from(p[0]) * w;
                    acc[1] += f32::from(p[1]) * w;
                    acc[2] += f32::from(p[2]) * w;
                    acc[3] += f32::from(p[3]) * w;
                }
            }
        }
        tmp
    };

    // Horizontal pass: `sw × dh` -> `dw × dh`, rounding to u8 once at the end.
    let horiz: Vec<[u8; 4]> = if sw == dw {
        vert.into_iter()
            .map(|acc| [
                acc[0].clamp(0.0, 255.0).round() as u8,
                acc[1].clamp(0.0, 255.0).round() as u8,
                acc[2].clamp(0.0, 255.0).round() as u8,
                acc[3].clamp(0.0, 255.0).round() as u8,
            ])
            .collect()
    } else {
        let (x_spans, x_weights) = triangle_taps(src_w, dst_w);
        let mut tmp = vec![[0u8; 4]; dw * dh];
        for (src_row, dst_row) in vert.chunks_exact(sw).zip(tmp.chunks_exact_mut(dw)) {
            for (&(left, count, w_off), dst) in x_spans.iter().zip(dst_row.iter_mut()) {
                let mut acc = [0.0f32; 4];
                for (p, &w) in src_row[left..left + count].iter().zip(&x_weights[w_off..w_off + count]) {
                    acc[0] += p[0] * w;
                    acc[1] += p[1] * w;
                    acc[2] += p[2] * w;
                    acc[3] += p[3] * w;
                }
                *dst = [
                    acc[0].clamp(0.0, 255.0).round() as u8,
                    acc[1].clamp(0.0, 255.0).round() as u8,
                    acc[2].clamp(0.0, 255.0).round() as u8,
                    acc[3].clamp(0.0, 255.0).round() as u8,
                ];
            }
        }
        tmp
    };

    // Unpremultiply back to straight-alpha RGBA8.
    let mut out = vec![0u8; dw * dh * 4];
    for (p, dst) in horiz.iter().zip(out.as_chunks_mut::<4>().0) {
        let a = u32::from(p[3]);
        *dst = [
            ((u32::from(p[0]) * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8,
            ((u32::from(p[1]) * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8,
            ((u32::from(p[2]) * 255 + a / 2).checked_div(a).unwrap_or(0)).min(255) as u8,
            p[3],
        ];
    }
    out
}

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct Entry<T> {
    #[doc(hidden)] pub key: (CursorImage, u32),
    /// `None` when the image didn't decode or the OS refused it: the arrow shows.
    #[doc(hidden)] pub cursor: Option<T>,
    #[doc(hidden)] pub bytes: usize,
}

/// OS cursors made from cursor images, oldest first, bounded in entries and decoded bytes.
/// A failure is kept too, so it's decoded and logged once.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub struct ImageCursors<T> {
    #[doc(hidden)] pub entries: VecDeque<Entry<T>>,
    #[doc(hidden)] pub bytes: usize,
    pub decodes: usize,
}

#[cfg(not(target_arch = "wasm32"))]
impl<T: Clone> ImageCursors<T> {
    pub const fn new() -> Self {
        ImageCursors { entries: VecDeque::new(), bytes: 0, decodes: 0 }
    }

    /// `Some` once `image` at `scale` has been made: its cursor, or `None` if it failed.
    pub fn cached(&mut self, image: CursorImage, scale: f32) -> Option<Option<T>> {
        let key = (image, scale.to_bits());
        let i = self.entries.iter().position(|e| e.key == key)?;
        if i + 1 < self.entries.len()
            && let Some(entry) = self.entries.remove(i)
        {
            self.entries.push_back(entry);
        }
        Some(self.entries.back()?.cursor.clone())
    }

    /// The OS cursor for `image` at `scale`, decoded and handed to `make` the first time.
    pub fn get(&mut self, image: CursorImage, scale: f32, make: impl FnOnce(&Decoded) -> Result<T, String>) -> Option<T> {
        if let Some(cursor) = self.cached(image, scale) { return cursor; }
        self.decodes += 1;
        let (cursor, bytes) = match decode(image, scale) {
            Ok(d) => match make(&d) {
                Ok(cursor) => (Some(cursor), d.rgba.len()),
                Err(problem) => {
                    refused(d.rgba.len(), &problem);
                    (None, 0)
                }
            },
            Err(problem) => {
                refused(image.diagnostic_len(), &problem);
                (None, 0)
            }
        };
        self.bytes += bytes;
        self.entries.push_back(Entry { key: (image, scale.to_bits()), cursor: cursor.clone(), bytes });
        while self.entries.len() > 1 && (self.entries.len() > MAX_ENTRIES || self.bytes > MAX_BYTES) {
            if let Some(evicted) = self.entries.pop_front() {
                self.bytes -= evicted.bytes;
            }
        }
        cursor
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn refused(len: usize, problem: &str) {
    let msg = format!("cursor image ({len} bytes) shows the arrow instead: {problem}");
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Image,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::ImageCursorRejected,
        None,
        &msg,
    );
}
