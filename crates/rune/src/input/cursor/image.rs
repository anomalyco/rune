//! [`Cursor::Image`](crate::Cursor::Image) pixels for the OS: decoding, scaling, and a bounded
//! cache of the OS cursors made from them. On web the browser decodes and scales the PNG
//! itself, from the CSS [`css`] writes.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;

use crate::cursor::CursorImage;

/// Pixels per point in a [`CursorImage`] PNG.
pub(crate) const SOURCE_SCALE: f32 = 2.0;
/// The largest side a cursor PNG may have, in pixels.
#[cfg(any(target_arch = "wasm32", feature = "png", test))]
const MAX_SIDE: u32 = 256;
pub(crate) const MAX_ENTRIES: usize = 32;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BYTES: usize = 8 << 20;

/// Why a `w` × `h` px cursor PNG is refused: `what` it is relative to [`MAX_SIDE`].
#[cfg(any(target_arch = "wasm32", feature = "png", test))]
#[cold]
#[inline(never)]
fn side_error(w: u32, h: u32, what: &str) -> String {
    format!("{w}×{h} px is {what} the {MAX_SIDE} px limit")
}

/// A PNG's size in pixels, read from its header.
#[cfg(any(target_arch = "wasm32", test))]
fn png_size(bytes: &[u8]) -> Option<[u32; 2]> {
    let header = bytes.get(..24)?;
    let side = |at: usize| u32::from_be_bytes(header[at..at + 4].try_into().unwrap());
    (header[..8] == *b"\x89PNG\r\n\x1a\n" && header[12..16] == *b"IHDR").then(|| [side(16), side(20)])
}

/// The CSS `cursor` value for `image` loaded from `url`: the PNG at its 2x, so the browser draws
/// it at its size in points on any display, with the hot spot clamped into it in CSS pixels.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn css(image: CursorImage, url: &str) -> Result<String, String> {
    let [w, h] = png_size(image.bytes()).ok_or("not a PNG")?;
    if w > MAX_SIDE || h > MAX_SIDE || w == 0 || h == 0 {
        return Err(side_error(w, h, "empty or over"));
    }
    let [x, y] = [(image.hot()[0], w), (image.hot()[1], h)]
        .map(|(p, side)| (p.floor().max(0.0) as u32).min((side as f32 / SOURCE_SCALE).ceil() as u32 - 1));
    Ok(format!("image-set(url(\"{url}\") {SOURCE_SCALE}x) {x} {y}, auto"))
}

/// A cursor image at `scale` pixels per point: straight-alpha RGBA, hot spot in pixels.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct Decoded {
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
pub(crate) fn decode(image: CursorImage, scale: f32) -> Result<Decoded, String> {
    #[cfg(feature = "png")]
    {
        let src = crate::image::png_rgba8(image.bytes()).map_err(|e| e.to_string())?;
        let (w, h) = src.dimensions();
        if w > MAX_SIDE || h > MAX_SIDE {
            return Err(side_error(w, h, "over"));
        }
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { SOURCE_SCALE };
        let k = scale / SOURCE_SCALE;
        let (width, height) = (((w as f32 * k).round() as u32).max(1), ((h as f32 * k).round() as u32).max(1));
        let rgba = match ((width, height) == (w, h), image.crisp()) {
            (true, _) => src.into_raw(),
            (false, true) => resize_nearest(src.as_raw(), w, h, width, height),
            (false, false) => resample_triangle_premul(src.as_raw(), w, h, width, height),
        };
        let hot = [(image.hot()[0], width), (image.hot()[1], height)].map(|(p, side)| ((p * scale).floor().max(0.0) as u32).min(side - 1));
        Ok(Decoded { rgba, width, height, hot, scale })
    }
    #[cfg(not(feature = "png"))]
    {
        let _ = (image, scale);
        Err("image cursors need rune's `png` feature".into())
    }
}

/// Nearest-neighbour RGBA8 resizer for crisp pixel-art cursors, mapping destination pixel centres
/// back to source pixels with exact integer arithmetic.
#[cfg(all(not(target_arch = "wasm32"), any(feature = "png", test)))]
fn resize_nearest(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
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
#[cfg(all(not(target_arch = "wasm32"), any(feature = "png", test)))]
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
#[cfg(all(not(target_arch = "wasm32"), any(feature = "png", test)))]
fn resample_triangle_premul(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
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
struct Entry<T> {
    key: (CursorImage, u32),
    /// `None` when the image didn't decode or the OS refused it: the arrow shows.
    cursor: Option<T>,
    bytes: usize,
}

/// OS cursors made from cursor images, oldest first, bounded in entries and decoded bytes.
/// A failure is kept too, so it's decoded and logged once.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct ImageCursors<T> {
    entries: VecDeque<Entry<T>>,
    bytes: usize,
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
        let made = decode(image, scale).and_then(|d| make(&d).map(|cursor| (cursor, d.rgba.len())));
        let (cursor, bytes) = match made {
            Ok((cursor, bytes)) => (Some(cursor), bytes),
            Err(problem) => {
                refused(image.bytes().len(), &problem);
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
fn refused(len: usize, problem: &str) {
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

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
