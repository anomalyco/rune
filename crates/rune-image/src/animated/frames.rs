#![forbid(unsafe_code)]
//! Direct animated frame iterators over `gif`, `image-webp`, and `png` (APNG) without pulling
//! `dep:image`. Each iterator composites frames onto an RGBA8 canvas according to the format's
//! disposal/blending semantics and yields [`RawAnimFrame`] values (`width`, `height`, `rgba`,
//! `delay_ms`).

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
    reader: gif::Decoder<Cursor<Arc<[u8]>>>,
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
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let Some(mem_limit) = std::num::NonZeroU64::new(max_alloc) else {
            return Err(over_budget());
        };
        opts.set_memory_limit(gif::MemoryLimit::Bytes(mem_limit));
        let reader = opts
            .read_info(Cursor::new(bytes))
            .map_err(|e| ImageError(e.to_string()))?;

        let w = u32::from(reader.width());
        let h = u32::from(reader.height());
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let icc = reader.icc_profile().map(<[u8]>::to_vec);
        let plays = match reader.repeat() {
            gif::Repeat::Finite(n @ 1..) => Some(u32::from(n).saturating_add(1)),
            gif::Repeat::Finite(0) | gif::Repeat::Infinite => None,
        };
        Ok((
            Self { reader, width: w, height: h, canvas: None, max_alloc, ended: false },
            (w, h),
            icc,
            plays,
        ))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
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

        let (left, top, fw, fh, dispose, delay_ms) = match self.reader.next_frame_info() {
            Ok(Some(f)) => (
                u32::from(f.left) as usize,
                u32::from(f.top) as usize,
                u32::from(f.width) as usize,
                u32::from(f.height) as usize,
                f.dispose,
                f64::from(u32::from(f.delay) * 10),
            ),
            Ok(None) => return None,
            Err(e) => {
                if matches!(e, gif::DecodingError::Io(ref io) if io.kind() == std::io::ErrorKind::UnexpectedEof) {
                    self.ended = true;
                }
                return Some(Err(ImageError(e.to_string())));
            }
        };

        let frame_bytes = self.reader.buffer_size();
        if (frame_bytes as u64) > self.max_alloc {
            return Some(Err(over_budget()));
        }
        let mut frame_buf = Vec::new();
        if frame_buf.try_reserve_exact(frame_bytes).is_err() {
            return Some(Err(over_budget()));
        }
        frame_buf.resize(frame_bytes, 0);
        if let Err(e) = self.reader.read_into_buffer(&mut frame_buf) {
            return Some(Err(ImageError(e.to_string())));
        }
        if fw.checked_mul(fh).and_then(|n| n.checked_mul(4)) != Some(frame_buf.len()) {
            return Some(Err(ImageError("GIF frame buffer size mismatch".into())));
        }

        let blend_and_dispose = |dispose: gif::DisposalMethod, prev: &mut [u8; 4], cur: &mut [u8; 4]| {
            if cur[3] == 0 {
                *cur = *prev;
            }
            match dispose {
                gif::DisposalMethod::Any | gif::DisposalMethod::Keep => *prev = *cur,
                gif::DisposalMethod::Background => *prev = [0, 0, 0, 0],
                gif::DisposalMethod::Previous => {}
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

#[cfg(feature = "png")]
pub(crate) struct ApngFrames {
    reader: png::Reader<Cursor<Arc<[u8]>>>,
    width: u32,
    height: u32,
    color_type: png::ColorType,
    current: Option<Vec<u8>>,
    previous: Option<Vec<u8>>,
    dispose: png::DisposeOp,
    dispose_region: Option<(u32, u32, u32, u32)>,
    remaining: u32,
    has_thumbnail: bool,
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
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        let png_limit = usize::try_from(max_alloc).unwrap_or(usize::MAX);
        let mut decoder = png::Decoder::new_with_limits(Cursor::new(Arc::clone(&bytes)), png::Limits { bytes: png_limit });
        decoder.set_ignore_text_chunk(true);
        decoder.set_transformations(png::Transformations::normalize_to_color8());

        let header = decoder.read_header_info().map_err(|e| ImageError(e.to_string()))?;
        let (w, h) = (header.width, header.height);
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let reader = decoder.read_info().map_err(|e| ImageError(e.to_string()))?;
        let Some(actl) = reader.info().animation_control() else {
            return Ok(None);
        };
        let (color_type, bit_depth) = reader.output_color_type();
        if bit_depth != png::BitDepth::Eight {
            return Err(ImageError("unsupported APNG bit depth".into()));
        }
        let icc = reader.info().icc_profile.as_deref().map(<[u8]>::to_vec);
        let mut orientation = reader
            .info()
            .exif_metadata
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms);
        if orientation == crate::decode::orient::Orientation::NoTransforms {
            orientation = crate::scaled::png_exif_orientation(&bytes);
        }
        let plays = if actl.num_plays == 0 { None } else { Some(actl.num_plays) };
        let remaining = actl.num_frames;
        let has_thumbnail = reader.info().frame_control().is_none();

        Ok(Some((
            Self {
                reader,
                width: w,
                height: h,
                color_type,
                current: None,
                previous: None,
                dispose: png::DisposeOp::Background,
                dispose_region: None,
                remaining,
                has_thumbnail,
                max_alloc,
            },
            (w, h),
            icc,
            orientation,
            plays,
        )))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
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

        if self.has_thumbnail {
            let Some(thumb_len) = self.reader.output_buffer_size() else {
                return Some(Err(over_budget()));
            };
            if (thumb_len as u64) > self.max_alloc {
                return Some(Err(over_budget()));
            }
            let mut thumb = Vec::new();
            if thumb.try_reserve_exact(thumb_len).is_err() {
                return Some(Err(over_budget()));
            }
            thumb.resize(thumb_len, 0);
            if let Err(e) = self.reader.next_frame(&mut thumb) {
                return Some(Err(ImageError(e.to_string())));
            }
            self.has_thumbnail = false;
        }

        let previous = self.previous.as_mut().unwrap();
        let current = self.current.as_mut().unwrap();
        match self.dispose {
            png::DisposeOp::None => previous.copy_from_slice(current),
            png::DisposeOp::Background => {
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
            png::DisposeOp::Previous => {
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

        let Some(raw_len) = self.reader.output_buffer_size() else {
            return Some(Err(over_budget()));
        };
        if (raw_len as u64) > self.max_alloc {
            return Some(Err(over_budget()));
        }
        let mut raw = Vec::new();
        if raw.try_reserve_exact(raw_len).is_err() {
            return Some(Err(over_budget()));
        }
        raw.resize(raw_len, 0);
        let out_info = match self.reader.next_frame(&mut raw) {
            Ok(i) => i,
            Err(e) => return Some(Err(ImageError(e.to_string()))),
        };
        raw.truncate(out_info.buffer_size());

        let info = self.reader.info();
        let (fw, fh, px, py, blend, delay_ms) = match info.frame_control() {
            None => (info.width, info.height, 0, 0, png::BlendOp::Source, 0.0),
            Some(fc) => {
                self.dispose = fc.dispose_op;
                let den = if fc.delay_den == 0 { 100.0 } else { f64::from(fc.delay_den) };
                let ms = f64::from(fc.delay_num) * 1_000.0 / den;
                (fc.width, fc.height, fc.x_offset, fc.y_offset, fc.blend_op, ms)
            }
        };
        self.dispose_region = Some((px, py, fw, fh));

        let src_rgba = match crate::decode::png_buffer_to_rgba8(fw, fh, self.color_type, raw) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };

        let (fwu, fhu, pxu, pyu) = (fw as usize, fh as usize, px as usize, py as usize);
        if pxu.checked_add(fwu).is_none_or(|e| e > w) || pyu.checked_add(fhu).is_none_or(|e| e > h) {
            return Some(Err(ImageError("APNG frame rectangle exceeds canvas bounds".into())));
        }
        let src_px = src_rgba.as_chunks::<4>().0;
        let dst_px = current.as_chunks_mut::<4>().0;
        match blend {
            png::BlendOp::Source => {
                for fy in 0..fhu {
                    let s = fy * fwu;
                    let d = (pyu + fy) * w + pxu;
                    dst_px[d..d + fwu].copy_from_slice(&src_px[s..s + fwu]);
                }
            }
            png::BlendOp::Over => {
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