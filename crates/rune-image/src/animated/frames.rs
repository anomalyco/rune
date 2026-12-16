#![forbid(unsafe_code)]
//! Direct animated frame iterators over `rune-codecs` (GIF and APNG) and `image-webp` without
//! pulling `dep:image`. Each iterator composites frames onto an RGBA8 canvas according to the
//! format's disposal/blending semantics and yields [`RawAnimFrame`] values (`width`, `height`,
//! `rgba`, `delay_ms`).

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
use std::io::Cursor;
use std::sync::Arc;

use crate::{ImageError, ImageLimits};

/// One composited RGBA8 animation frame and its frame delay in milliseconds.
pub(crate) struct RawAnimFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) delay_ms: f64,
}

#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("animation is too large".into())
}

/// Fixed scratch floor allowing `rune_codecs::gif`'s reusable 24 KiB LZW dictionary even when a
/// caller sets a tight frame-buffer `ImageLimits::max_alloc` (for example `1024` bytes for a tiny
/// GIF). Canvas, frame buffer, and ICC profile sizes stay strictly capped at `max_alloc`.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
const GIF_LZW_SCRATCH_BYTES: u64 = 32 * 1024;

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif")
))]
#[inline]
fn map_codec_err(err: rune_codecs::CodecError) -> ImageError {
    match err {
        rune_codecs::CodecError::DimensionsExceeded { .. }
        | rune_codecs::CodecError::PixelsExceeded { .. }
        | rune_codecs::CodecError::MemoryLimitExceeded { .. }
        | rune_codecs::CodecError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

/// Format-specific animated frame iterator holding no `image` crate types.
pub(crate) enum CodecFrames {
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
    Gif(GifFrames),
    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
    WebP(WebPFrames),
    #[cfg(feature = "png")]
    Apng(ApngFrames),
}

impl Iterator for CodecFrames {
    type Item = Result<RawAnimFrame, ImageError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
            Self::Gif(g) => g.next(),
            #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
            Self::WebP(w) => w.next(),
            #[cfg(feature = "png")]
            Self::Apng(p) => p.next(),
        }
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
pub(crate) struct GifFrames {
    reader: rune_codecs::gif::OwnedGifDecoder<Arc<[u8]>>,
    width: u32,
    height: u32,
    canvas: Option<Vec<u8>>,
    max_alloc: u64,
    ended: bool,
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
impl GifFrames {
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<(Self, (u32, u32), Option<Vec<u8>>, Option<u32>), ImageError> {
        let max_side = if scaled { limits.max_source_side() } else { limits.max_side() };
        let max_pixels = if scaled { limits.max_source_pixels() } else { limits.max_pixels() };
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        if max_alloc == 0 {
            return Err(over_budget());
        }
        let max_bytes = usize::try_from(max_alloc.max(GIF_LZW_SCRATCH_BYTES)).unwrap_or(usize::MAX);
        let decode_limits = rune_codecs::DecodeLimits::new(max_side, max_side, max_pixels, max_bytes);
        let reader = rune_codecs::gif::OwnedGifDecoder::new(bytes, decode_limits).map_err(map_codec_err)?;

        let w = u32::from(reader.width());
        let h = u32::from(reader.height());
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let icc = reader.icc_profile().map(<[u8]>::to_vec);
        if icc.as_ref().is_some_and(|p| (p.len() as u64) > max_alloc) {
            return Err(over_budget());
        }
        let plays = match reader.repeat() {
            rune_codecs::gif::Repeat::Finite(n @ 1..) => Some(u32::from(n).saturating_add(1)),
            rune_codecs::gif::Repeat::Finite(0) | rune_codecs::gif::Repeat::Infinite => None,
        };
        Ok((
            Self { reader, width: w, height: h, canvas: None, max_alloc, ended: false },
            (w, h),
            icc,
            plays,
        ))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        use rune_codecs::gif::DisposalMethod;

        if self.ended {
            return None;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let canvas_len = match w.checked_mul(h).and_then(|n| n.checked_mul(4)) {
            Some(n) if (n as u64) <= self.max_alloc => n,
            _ => return Some(Err(over_budget())),
        };
        if self.canvas.is_none() {
            let mut buf = Vec::new();
            if buf.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            buf.resize(canvas_len, 0);
            self.canvas = Some(buf);
        }
        let non_disposed = self.canvas.as_mut().unwrap();

        let mut frame_buf = Vec::new();
        let (left, top, fw, fh, dispose, delay_ms) = match self.reader.next_frame_into(&mut frame_buf) {
            Ok(Some(f)) => (
                u32::from(f.left) as usize,
                u32::from(f.top) as usize,
                u32::from(f.width) as usize,
                u32::from(f.height) as usize,
                f.dispose,
                f64::from(f.delay_ms()),
            ),
            Ok(None) => return None,
            Err(e) => {
                if matches!(e, rune_codecs::CodecError::UnexpectedEof) {
                    self.ended = true;
                }
                return Some(Err(map_codec_err(e)));
            }
        };

        if (frame_buf.len() as u64) > self.max_alloc {
            return Some(Err(over_budget()));
        }
        if fw.checked_mul(fh).and_then(|n| n.checked_mul(4)) != Some(frame_buf.len()) {
            return Some(Err(ImageError("GIF frame buffer size mismatch".into())));
        }

        let blend_and_dispose = |dispose: DisposalMethod, prev: &mut [u8; 4], cur: &mut [u8; 4]| {
            if cur[3] == 0 {
                *cur = *prev;
            }
            match dispose {
                DisposalMethod::None | DisposalMethod::Keep => *prev = *cur,
                DisposalMethod::Background => *prev = [0, 0, 0, 0],
                DisposalMethod::Previous => {}
            }
        };

        let out = if left == 0 && top == 0 && fw == w && fh == h {
            for (prev, cur) in non_disposed
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(frame_buf.as_chunks_mut::<4>().0.iter_mut())
            {
                blend_and_dispose(dispose, prev, cur);
            }
            frame_buf
        } else {
            let mut composed = Vec::new();
            if composed.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            composed.extend_from_slice(non_disposed);
            let frame_px = frame_buf.as_chunks::<4>().0;
            let prev_px = non_disposed.as_chunks_mut::<4>().0;
            let out_px = composed.as_chunks_mut::<4>().0;
            for fy in 0..fh {
                let y = top + fy;
                if y >= h {
                    break;
                }
                for fx in 0..fw {
                    let x = left + fx;
                    if x >= w {
                        break;
                    }
                    let idx = y * w + x;
                    let mut cur = frame_px[fy * fw + fx];
                    blend_and_dispose(dispose, &mut prev_px[idx], &mut cur);
                    out_px[idx] = cur;
                }
            }
            composed
        };

        Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba: out, delay_ms }))
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
pub(crate) struct WebPFrames {
    decoder: image_webp::WebPDecoder<Cursor<Arc<[u8]>>>,
    width: u32,
    height: u32,
    has_alpha: bool,
    current: u32,
    num_frames: u32,
    max_alloc: u64,
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
impl WebPFrames {
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<Option<(Self, (u32, u32), Option<Vec<u8>>, crate::decode::orient::Orientation, Option<u32>)>, ImageError> {
        let max_side = if scaled { limits.max_source_side() } else { limits.max_side() };
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        let mut decoder = image_webp::WebPDecoder::new(Cursor::new(Arc::clone(&bytes)))
            .map_err(|e| ImageError(e.to_string()))?;
        if !decoder.is_animated() {
            return Ok(None);
        }
        decoder.set_memory_limit(usize::try_from(max_alloc).unwrap_or(usize::MAX));
        let (w, h) = decoder.dimensions();
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let icc = decoder.icc_profile().ok().flatten();
        let mut orientation = decoder
            .exif_metadata()
            .ok()
            .flatten()
            .and_then(|e| crate::decode::orient::Orientation::from_exif_chunk(&e))
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms);
        if orientation == crate::decode::orient::Orientation::NoTransforms {
            orientation = crate::scaled::webp_exif_orientation(&bytes);
        }
        decoder
            .set_background_color([0, 0, 0, 0])
            .map_err(|e| ImageError(e.to_string()))?;
        let plays = match decoder.loop_count() {
            image_webp::LoopCount::Forever => None,
            image_webp::LoopCount::Times(n) => Some(u32::from(n.get())),
        };
        let has_alpha = decoder.has_alpha();
        let num_frames = decoder.num_frames();
        Ok(Some((
            Self { decoder, width: w, height: h, has_alpha, current: 0, num_frames, max_alloc },
            (w, h),
            icc,
            orientation,
            plays,
        )))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        if self.current >= self.num_frames {
            return None;
        }
        self.current += 1;
        let bpp = if self.has_alpha { 4usize } else { 3usize };
        let buf_len = match (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(bpp))
        {
            Some(n) if (n as u64) <= self.max_alloc => n,
            _ => return Some(Err(over_budget())),
        };
        let mut raw = Vec::new();
        if raw.try_reserve_exact(buf_len).is_err() {
            return Some(Err(over_budget()));
        }
        raw.resize(buf_len, 0);
        let delay_ms = match self.decoder.read_frame(&mut raw) {
            Ok(d) => f64::from(d),
            Err(image_webp::DecodingError::NoMoreFrames) => return None,
            Err(e) => return Some(Err(ImageError(e.to_string()))),
        };
        let rgba = if self.has_alpha {
            raw
        } else {
            let rgba_len = match (self.width as usize)
                .checked_mul(self.height as usize)
                .and_then(|n| n.checked_mul(4))
            {
                Some(n) if (n as u64) <= self.max_alloc => n,
                _ => return Some(Err(over_budget())),
            };
            let mut out = Vec::new();
            if out.try_reserve_exact(rgba_len).is_err() {
                return Some(Err(over_budget()));
            }
            for p in raw.as_chunks::<3>().0 {
                out.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            out
        };
        Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba, delay_ms }))
    }
}

/// APNG frame iterator yielding straight-alpha RGBA8 canvases.
///
/// 16-bit PNG samples are rounded to 8 bits via `(v + 128) / 257` (nearest-integer PNG spec
/// scaling, matching still PNG decode) rather than truncated to the high byte.
#[cfg(feature = "png")]
pub(crate) struct ApngFrames {
    reader: rune_codecs::png::OwnedApngDecoder<Arc<[u8]>>,
    width: u32,
    height: u32,
    current: Option<Vec<u8>>,
    previous: Option<Vec<u8>>,
    dispose: rune_codecs::png::DisposeOp,
    dispose_region: Option<(u32, u32, u32, u32)>,
    remaining: u32,
    max_alloc: u64,
}

#[cfg(feature = "png")]
impl ApngFrames {
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<Option<(Self, (u32, u32), Option<Vec<u8>>, crate::decode::orient::Orientation, Option<u32>)>, ImageError> {
        let max_side = if scaled { limits.max_source_side() } else { limits.max_side() };
        let max_pixels = if scaled { limits.max_source_pixels() } else { limits.max_pixels() };
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        let header = rune_codecs::png::read_header(&bytes).map_err(map_codec_err)?;
        let (w, h) = (header.width, header.height);
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let overhead = crate::decode::png_filter_overhead(h, header.interlace);
        let max_bytes = usize::try_from(max_alloc.saturating_add(overhead)).unwrap_or(usize::MAX);
        let decode_limits = rune_codecs::DecodeLimits::new(max_side, max_side, max_pixels, max_bytes);

        let reader = match rune_codecs::png::OwnedApngDecoder::new(Arc::clone(&bytes), decode_limits) {
            Ok(r) => r,
            Err(rune_codecs::CodecError::MissingData) => return Ok(None),
            Err(e) => return Err(map_codec_err(e)),
        };
        let actl = reader.animation_control();
        let icc = reader.info().icc_profile().map(<[u8]>::to_vec);
        let mut orientation = reader
            .info()
            .exif
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms);
        if orientation == crate::decode::orient::Orientation::NoTransforms {
            orientation = crate::scaled::png_exif_orientation(&bytes);
        }
        let plays = if actl.num_plays == 0 { None } else { Some(actl.num_plays) };
        let remaining = actl.num_frames;

        Ok(Some((
            Self {
                reader,
                width: w,
                height: h,
                current: None,
                previous: None,
                dispose: rune_codecs::png::DisposeOp::Background,
                dispose_region: None,
                remaining,
                max_alloc,
            },
            (w, h),
            icc,
            orientation,
            plays,
        )))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        use rune_codecs::png::{BlendOp, DisposeOp};

        let remaining = self.remaining.checked_sub(1)?;
        self.remaining = 0;

        let w = self.width as usize;
        let h = self.height as usize;
        let canvas_len = match w.checked_mul(h).and_then(|n| n.checked_mul(4)) {
            Some(n) if (n as u64) <= self.max_alloc => n,
            _ => return Some(Err(over_budget())),
        };
        if self.previous.is_none() {
            let mut prev = Vec::new();
            if prev.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            prev.resize(canvas_len, 0);
            self.previous = Some(prev);
        }
        if self.current.is_none() {
            let mut cur = Vec::new();
            if cur.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            cur.resize(canvas_len, 0);
            self.current = Some(cur);
        }

        let previous = self.previous.as_mut().unwrap();
        let current = self.current.as_mut().unwrap();
        match self.dispose {
            DisposeOp::None => previous.copy_from_slice(current),
            DisposeOp::Background => {
                previous.copy_from_slice(current);
                if let Some((px, py, rw, rh)) = self.dispose_region {
                    let (px, py, rw, rh) = (px as usize, py as usize, rw as usize, rh as usize);
                    for y in py..py.saturating_add(rh).min(h) {
                        let start = (y * w + px) * 4;
                        let end = (y * w + px.saturating_add(rw).min(w)) * 4;
                        current[start..end].fill(0);
                    }
                } else {
                    current.fill(0);
                }
            }
            DisposeOp::Previous => {
                if let Some((px, py, rw, rh)) = self.dispose_region {
                    let (px, py, rw, rh) = (px as usize, py as usize, rw as usize, rh as usize);
                    for y in py..py.saturating_add(rh).min(h) {
                        let start = (y * w + px) * 4;
                        let end = (y * w + px.saturating_add(rw).min(w)) * 4;
                        current[start..end].copy_from_slice(&previous[start..end]);
                    }
                }
            }
        }

        let frame = match self.reader.next_frame(rune_codecs::AlphaMode::Straight) {
            Ok(Some(f)) => f,
            Ok(None) => return None,
            Err(e) => return Some(Err(map_codec_err(e))),
        };
        let fc = frame.control;
        self.dispose = fc.dispose_op;
        let delay_ms = fc.delay_ms();
        let (fw, fh, px, py, blend) = (fc.width, fc.height, fc.x_offset, fc.y_offset, fc.blend_op);
        self.dispose_region = Some((px, py, fw, fh));

        let src_rgba = frame.pixels;
        let (fwu, fhu, pxu, pyu) = (fw as usize, fh as usize, px as usize, py as usize);
        if pxu.checked_add(fwu).is_none_or(|e| e > w) || pyu.checked_add(fhu).is_none_or(|e| e > h) {
            return Some(Err(ImageError("APNG frame rectangle exceeds canvas bounds".into())));
        }
        let src_px = src_rgba.as_chunks::<4>().0;
        let dst_px = current.as_chunks_mut::<4>().0;
        match blend {
            BlendOp::Source => {
                for fy in 0..fhu {
                    let s = fy * fwu;
                    let d = (pyu + fy) * w + pxu;
                    dst_px[d..d + fwu].copy_from_slice(&src_px[s..s + fwu]);
                }
            }
            BlendOp::Over => {
                for fy in 0..fhu {
                    let s = fy * fwu;
                    let d = (pyu + fy) * w + pxu;
                    for fx in 0..fwu {
                        blend_over(&mut dst_px[d + fx], src_px[s + fx]);
                    }
                }
            }
        }

        self.remaining = remaining;
        Some(Ok(RawAnimFrame {
            width: self.width,
            height: self.height,
            rgba: current.clone(),
            delay_ms,
        }))
    }
}

/// Straight-alpha Porter-Duff `SOURCE OVER` blending matching `image::Rgba::blend`.
#[cfg(feature = "png")]
#[inline]
fn blend_over(dst: &mut [u8; 4], src: [u8; 4]) {
    if src[3] == 0 {
        return;
    }
    if src[3] == 255 {
        *dst = src;
        return;
    }
    let bg_a = f32::from(dst[3]) / 255.0;
    let fg_a = f32::from(src[3]) / 255.0;
    let out_a = bg_a + fg_a - bg_a * fg_a;
    if out_a <= 0.0 {
        return;
    }
    let inv_out = 1.0 / out_a;
    let one_minus_fg = 1.0 - fg_a;
    for c in 0..3 {
        let bg = f32::from(dst[c]) / 255.0;
        let fg = f32::from(src[c]) / 255.0;
        let out_c = (fg * fg_a + bg * bg_a * one_minus_fg) * inv_out;
        dst[c] = (out_c.clamp(0.0, 1.0) * 255.0).round() as u8;
    }
    dst[3] = (out_a.clamp(0.0, 1.0) * 255.0).round() as u8;
}
