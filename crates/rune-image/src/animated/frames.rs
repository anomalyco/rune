#![forbid(unsafe_code)]
//! Direct animated frame iterators over `rune-codecs` (GIF and APNG) and `rune-webp` without
//! pulling `dep:image`. Each iterator composites frames onto an RGBA8 canvas according to the
//! format's disposal/blending semantics and yields [`RawAnimFrame`] values (`width`, `height`,
//! `rgba`, `delay_ms`).

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif")
))]
use std::sync::Arc;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
mod webp;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
pub(crate) use webp::WebPFrames;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
pub(super) use webp::{map_webp_err, webp_decode_limits};

use crate::ImageError;
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif")
))]
use crate::ImageLimits;

/// One composited RGBA8 animation frame and its frame delay in milliseconds.
pub(crate) struct RawAnimFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) delay_ms: f64,
}

#[cold]
#[inline(never)]
#[allow(dead_code)]
pub(super) fn over_budget() -> ImageError {
    ImageError("animation is too large".into())
}

#[inline]
#[allow(dead_code)]
pub(super) fn copy_into_vec(dst: &mut Vec<u8>, src: &[u8]) -> Result<(), ImageError> {
    if dst.len() == src.len() {
        dst.copy_from_slice(src);
        return Ok(());
    }
    dst.clear();
    if dst.try_reserve_exact(src.len()).is_err() {
        return Err(over_budget());
    }
    dst.extend_from_slice(src);
    Ok(())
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
    #[cfg(all(
        feature = "avif",
        not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
    ))]
    Avif(Box<crate::avif::AvifFrames>),
    #[cfg(all(feature = "heif", any(unix, windows)))]
    Heif(crate::heif::HeifFrames),
    #[cfg(all(feature = "webm", any(unix, windows)))]
    Webm(Box<crate::webm::WebmFrames>),
}

impl Iterator for CodecFrames {
    type Item = Result<RawAnimFrame, ImageError>;

    fn next(&mut self) -> Option<Self::Item> {
        match self {
            #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
            Self::Gif(g) => g.next_frame(),
            #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
            Self::WebP(w) => w.next(),
            #[cfg(feature = "png")]
            Self::Apng(p) => p.next_frame(),
            #[cfg(all(
                feature = "avif",
                not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
            ))]
            Self::Avif(a) => a.next_frame(),
            #[cfg(all(feature = "heif", any(unix, windows)))]
            Self::Heif(h) => h.next_frame().map(|res| {
                res.map(|f| RawAnimFrame {
                    width: f.width,
                    height: f.height,
                    rgba: f.rgba,
                    delay_ms: f.delay_ms,
                })
                .map_err(ImageError::from)
            }),
            #[cfg(all(feature = "webm", any(unix, windows)))]
            Self::Webm(w) => w.next_frame().map(|res| {
                res.map(|f| RawAnimFrame {
                    width: f.width,
                    height: f.height,
                    rgba: f.rgba,
                    delay_ms: f.delay_ms,
                })
                .map_err(ImageError::from)
            }),
        }
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
pub(crate) struct GifFrames<B = Arc<[u8]>> {
    reader: rune_codecs::gif::OwnedGifDecoder<B>,
    width: u32,
    height: u32,
    pub(super) canvas: Option<Vec<u8>>,
    canvas_clean: bool,
    pub(super) frame_buf: Vec<u8>,
    max_alloc: u64,
    first_frame_only: bool,
    ended: bool,
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
impl<B: AsRef<[u8]>> GifFrames<B> {
    pub(crate) fn open(
        bytes: B,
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
        let first_frame_only = limits.first_frame_only();
        Ok((
            Self { reader, width: w, height: h, canvas: None, canvas_clean: true, frame_buf: Vec::new(), max_alloc, first_frame_only, ended: false },
            (w, h),
            icc,
            plays,
        ))
    }

    pub(super) fn next_frame(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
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
        let (left, top, fw, fh, dispose, delay_ms) = match self.reader.next_frame_into(&mut self.frame_buf) {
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

        if (self.frame_buf.len() as u64) > self.max_alloc {
            return Some(Err(over_budget()));
        }
        if fw.checked_mul(fh).and_then(|n| n.checked_mul(4)) != Some(self.frame_buf.len()) {
            return Some(Err(ImageError("GIF frame buffer size mismatch".into())));
        }

        // `rune_codecs::gif` already emits `[0, 0, 0, 0]` for transparent pixels and opaque RGB
        // with alpha `255`, matching compositing onto a fresh transparent-black canvas.
        let full = left == 0 && top == 0 && fw == w && fh == h;
        if self.canvas_clean && full {
            if self.first_frame_only {
                self.ended = true;
                self.canvas = None;
            } else {
                match dispose {
                    DisposalMethod::Background | DisposalMethod::Previous => {
                        self.canvas = None;
                    }
                    DisposalMethod::None | DisposalMethod::Keep => {
                        if let Err(err) =
                            copy_into_vec(self.canvas.get_or_insert_default(), &self.frame_buf)
                        {
                            self.canvas = None;
                            return Some(Err(err));
                        }
                        self.canvas_clean = false;
                    }
                }
            }
            return Some(Ok(RawAnimFrame {
                width: self.width,
                height: self.height,
                rgba: core::mem::take(&mut self.frame_buf),
                delay_ms,
            }));
        }
        let non_disposed = match self.canvas.as_mut() {
            Some(buf) => buf,
            None => {
                let mut buf = Vec::new();
                if buf.try_reserve_exact(canvas_len).is_err() { return Some(Err(over_budget())); }
                buf.resize(canvas_len, 0);
                self.canvas.insert(buf)
            }
        };

        let out = if full {
            match dispose {
                DisposalMethod::Background | DisposalMethod::Previous => {
                    for (prev, cur) in non_disposed
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(self.frame_buf.as_chunks_mut::<4>().0.iter_mut())
                    {
                        if cur[3] == 0 {
                            *cur = *prev;
                        }
                    }
                    if dispose == DisposalMethod::Background {
                        self.canvas = None;
                        self.canvas_clean = true;
                    }
                }
                DisposalMethod::None | DisposalMethod::Keep => {
                    for (prev, cur) in non_disposed
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(self.frame_buf.as_chunks_mut::<4>().0.iter_mut())
                    {
                        if cur[3] == 0 {
                            *cur = *prev;
                        } else {
                            *prev = *cur;
                        }
                    }
                }
            }
            core::mem::take(&mut self.frame_buf)
        } else {
            let mut composed = Vec::new();
            if composed.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            composed.extend_from_slice(non_disposed);
            let frame_px = self.frame_buf.as_chunks::<4>().0;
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
                    if cur[3] == 0 {
                        cur = prev_px[idx];
                    }
                    match dispose {
                        DisposalMethod::None | DisposalMethod::Keep => prev_px[idx] = cur,
                        DisposalMethod::Background => prev_px[idx] = [0, 0, 0, 0],
                        DisposalMethod::Previous => {}
                    }
                    out_px[idx] = cur;
                }
            }
            if matches!(dispose, DisposalMethod::None | DisposalMethod::Keep) {
                self.canvas_clean = false;
            }
            composed
        };
        if self.first_frame_only {
            self.ended = true;
            (self.canvas, self.frame_buf) = (None, Vec::new());
            self.canvas_clean = true;
        }

        Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba: out, delay_ms }))
    }
}

#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp")))]
#[inline]
pub(super) fn zero_transparent_rgb(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        if px[3] == 0 { *px = [0, 0, 0, 0]; }
    }
}

/// Non-premultiplied Porter-Duff source-over blending (RFC 9649 Section 2.7.1.2 / APNG `Over`).
#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp")
))]
#[inline]
pub(super) fn blend_over(dst: &mut [u8; 4], src: [u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 || dst[3] == 0 {
        *dst = src;
        return;
    }
    let da_eff = u32::from(dst[3]) * (255 - sa);
    let sa_255 = sa * 255;
    let out_a_255 = sa_255 + da_eff;
    let half = out_a_255 / 2;
    dst[0] = ((u32::from(src[0]) * sa_255 + u32::from(dst[0]) * da_eff + half) / out_a_255) as u8;
    dst[1] = ((u32::from(src[1]) * sa_255 + u32::from(dst[1]) * da_eff + half) / out_a_255) as u8;
    dst[2] = ((u32::from(src[2]) * sa_255 + u32::from(dst[2]) * da_eff + half) / out_a_255) as u8;
    dst[3] = ((out_a_255 + 127) / 255) as u8;
}

/// APNG frame iterator yielding straight-alpha RGBA8 canvases.
///
/// 16-bit PNG samples are rounded to 8 bits via `(v + 128) / 257` (nearest-integer PNG spec
/// scaling, matching still PNG decode) rather than truncated to the high byte.
#[cfg(feature = "png")]
pub(crate) struct ApngFrames<B = Arc<[u8]>> {
    reader: rune_codecs::png::OwnedApngDecoder<B>,
    width: u32,
    height: u32,
    pub(super) current: Option<Vec<u8>>,
    pub(super) previous: Vec<u8>,
    dispose: rune_codecs::png::DisposeOp,
    dispose_region: Option<(u32, u32, u32, u32)>,
    remaining: u32,
    max_alloc: u64,
}

#[cfg(feature = "png")]
impl<B: AsRef<[u8]>> ApngFrames<B> {
    pub(crate) fn open(
        bytes: B,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<Option<(Self, (u32, u32), Option<Vec<u8>>, crate::decode::orient::Orientation, Option<u32>)>, ImageError> {
        let max_side = if scaled { limits.max_source_side() } else { limits.max_side() };
        let max_pixels = if scaled { limits.max_source_pixels() } else { limits.max_pixels() };
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };

        let raw = bytes.as_ref();
        let header = rune_codecs::png::read_header(raw).map_err(map_codec_err)?;
        let (w, h) = (header.width, header.height);
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let overhead = crate::decode::png_filter_overhead(h, header.interlace);
        let max_bytes = usize::try_from(max_alloc.saturating_add(overhead)).unwrap_or(usize::MAX);
        let decode_limits = rune_codecs::DecodeLimits::new(max_side, max_side, max_pixels, max_bytes);

        let fallback_orient = if super::decode::has_png_actl(raw) {
            crate::scaled::png_exif_orientation(raw)
        } else {
            crate::decode::orient::Orientation::NoTransforms
        };
        let reader = match rune_codecs::png::OwnedApngDecoder::new(bytes, decode_limits) {
            Ok(r) => r,
            Err(rune_codecs::CodecError::MissingData) => return Ok(None),
            Err(e) => return Err(map_codec_err(e)),
        };
        let actl = reader.animation_control();
        let icc = reader.info().icc_profile().map(<[u8]>::to_vec);
        let orientation = match reader
            .info()
            .exif
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
        {
            Some(o) if o != crate::decode::orient::Orientation::NoTransforms => o,
            _ => fallback_orient,
        };
        let plays = if actl.num_plays == 0 { None } else { Some(actl.num_plays) };
        let remaining = if limits.first_frame_only() { actl.num_frames.min(1) } else { actl.num_frames };

        Ok(Some((
            Self {
                reader,
                width: w,
                height: h,
                current: None,
                previous: Vec::new(),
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

    pub(super) fn next_frame(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        use rune_codecs::png::{BlendOp, DisposeOp};

        let remaining = self.remaining.checked_sub(1)?;
        self.remaining = 0;

        let w = self.width as usize;
        let h = self.height as usize;
        let canvas_len = match w.checked_mul(h).and_then(|n| n.checked_mul(4)) {
            Some(n) if (n as u64) <= self.max_alloc => n,
            _ => return Some(Err(over_budget())),
        };
        let frame = match self.reader.next_frame(rune_codecs::AlphaMode::Straight) {
            Ok(Some(f)) => f,
            Ok(None) => return None,
            Err(e) => return Some(Err(map_codec_err(e))),
        };
        let fc = frame.control;
        let delay_ms = fc.delay_ms();
        let (fw, fh, px, py, blend) = (fc.width, fc.height, fc.x_offset, fc.y_offset, fc.blend_op);
        let mut src_rgba = frame.pixels;
        let (fwu, fhu, pxu, pyu) = (fw as usize, fh as usize, px as usize, py as usize);
        if pxu.checked_add(fwu).is_none_or(|e| e > w) || pyu.checked_add(fhu).is_none_or(|e| e > h) {
            return Some(Err(ImageError("APNG frame rectangle exceeds canvas bounds".into())));
        }
        if fwu * fhu * 4 != src_rgba.len() {
            return Some(Err(ImageError("APNG frame buffer length mismatch".into())));
        }

        let full = pxu == 0 && pyu == 0 && fwu == w && fhu == h;
        let is_start = self.current.is_none();
        let next_dispose = if is_start && fc.dispose_op == DisposeOp::Previous {
            DisposeOp::Background
        } else {
            fc.dispose_op
        };
        if full
            && (is_start || blend == BlendOp::Source)
            && (remaining == 0 || next_dispose != DisposeOp::Previous)
        {
            if blend == BlendOp::Over {
                zero_transparent_rgb(&mut src_rgba);
            }
            if remaining == 0 || next_dispose == DisposeOp::Background {
                (self.current, self.previous) = (None, Vec::new());
                self.dispose = DisposeOp::Background;
                self.dispose_region = None;
            } else {
                self.previous.clear();
                if let Err(err) = copy_into_vec(self.current.get_or_insert_default(), &src_rgba) {
                    self.current = None;
                    return Some(Err(err));
                }
                self.dispose = next_dispose;
                self.dispose_region = Some((px, py, fw, fh));
            }
            self.remaining = remaining;
            return Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba: src_rgba, delay_ms }));
        }

        if let Some(current) = self.current.as_mut() {
            if let Some((dx, dy, dw, dh)) = self.dispose_region {
                let (dx, dy, dw, dh) = (dx as usize, dy as usize, dw as usize, dh as usize);
                match self.dispose {
                    DisposeOp::None => {}
                    DisposeOp::Background => {
                        for y in dy..dy.saturating_add(dh).min(h) {
                            let start = (y * w + dx) * 4;
                            let end = (y * w + dx.saturating_add(dw).min(w)) * 4;
                            current[start..end].fill(0);
                        }
                    }
                    DisposeOp::Previous => {
                        for y in 0..dh {
                            let dst = ((dy + y) * w + dx) * 4;
                            let src = y * dw * 4;
                            current[dst..dst + dw * 4].copy_from_slice(&self.previous[src..src + dw * 4]);
                        }
                        self.previous.clear();
                    }
                }
            }
        } else {
            let mut cur = Vec::new();
            if cur.try_reserve_exact(canvas_len).is_err() {
                return Some(Err(over_budget()));
            }
            cur.resize(canvas_len, 0);
            self.current = Some(cur);
        }

        if remaining > 0 && next_dispose == DisposeOp::Previous {
            if let Some(current) = self.current.as_ref() {
                self.previous.clear();
                if self.previous.try_reserve_exact(fwu * fhu * 4).is_err() {
                    return Some(Err(over_budget()));
                }
                for fy in 0..fhu {
                    let start = ((pyu + fy) * w + pxu) * 4;
                    self.previous.extend_from_slice(&current[start..start + fwu * 4]);
                }
            }
        }

        if let Some(current) = self.current.as_mut() {
            let src_px = src_rgba.as_chunks::<4>().0;
            let dst_px = current.as_chunks_mut::<4>().0;
            for fy in 0..fhu {
                let s = fy * fwu;
                let d = (pyu + fy) * w + pxu;
                match blend {
                    BlendOp::Source => dst_px[d..d + fwu].copy_from_slice(&src_px[s..s + fwu]),
                    BlendOp::Over => {
                        for fx in 0..fwu {
                            blend_over(&mut dst_px[d + fx], src_px[s + fx]);
                        }
                    }
                }
            }
        }

        let Some(cur) = self.current.take() else { return Some(Err(over_budget())); };
        let rgba = if remaining == 0 || (full && next_dispose == DisposeOp::Background) {
            self.previous = Vec::new();
            self.dispose = DisposeOp::Background;
            self.dispose_region = None;
            cur
        } else {
            let mut out = Vec::new();
            if out.try_reserve_exact(canvas_len).is_err() { return Some(Err(over_budget())); }
            out.extend_from_slice(&cur);
            self.current = Some(cur);
            self.dispose = next_dispose;
            self.dispose_region = Some((px, py, fw, fh));
            out
        };
        self.remaining = remaining;
        Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba, delay_ms }))
    }
}
