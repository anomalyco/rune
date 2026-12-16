#![forbid(unsafe_code)]
//! Direct animated frame iterators over `rune-codecs` (GIF and APNG) and `rune-webp` without
//! pulling `dep:image`. Each iterator composites frames onto an RGBA8 canvas according to the
//! format's disposal/blending semantics and yields [`RawAnimFrame`] values (`width`, `height`,
//! `rgba`, `delay_ms`).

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

/// Fixed scratch headroom allowing `rune-webp`'s VP8L prefix-code lookup tables, optional color
/// cache, and transform planes even when a caller sets a tight frame-buffer `max_alloc`. Canvas
/// and yielded frame buffers remain strictly bounded by `max_alloc` below.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
const WEBP_DECODE_SCRATCH_BYTES: u64 = 64 * 1024;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
#[inline]
fn map_webp_err(err: rune_webp::WebpError) -> ImageError {
    match err {
        rune_webp::WebpError::DimensionsExceeded { .. }
        | rune_webp::WebpError::PixelsExceeded { .. }
        | rune_webp::WebpError::MemoryLimitExceeded { .. }
        | rune_webp::WebpError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
#[derive(Clone, Copy)]
enum WebPFrameState {
    Start,
    Ready,
    PendingDispose { x: u32, y: u32, width: u32, height: u32 },
    Done,
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
pub(crate) struct WebPFrames {
    bytes: Arc<[u8]>,
    riff_end: usize,
    chunk_pos: usize,
    vp8x_flags: u8,
    width: u32,
    height: u32,
    current: u32,
    num_frames: u32,
    max_alloc: u64,
    limits: rune_webp::DecodeLimits,
    canvas: Vec<u8>,
    frame_buf: Vec<u8>,
    state: WebPFrameState,
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
impl WebPFrames {
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<Option<(Self, (u32, u32), Option<Vec<u8>>, crate::decode::orient::Orientation, Option<u32>)>, ImageError> {
        let max_side = if scaled { limits.max_source_side() } else { limits.max_side() };
        let max_pixels = if scaled { limits.max_source_pixels() } else { limits.max_pixels() };
        let max_alloc = if scaled { limits.max_source_alloc() } else { limits.max_alloc() };
        if max_alloc == 0 {
            return Err(over_budget());
        }

        let decode_max_bytes = usize::try_from(
            max_alloc
                .saturating_add(max_alloc / 2)
                .saturating_add(WEBP_DECODE_SCRATCH_BYTES),
        )
        .unwrap_or(usize::MAX);
        let webp_limits =
            rune_webp::DecodeLimits::new(max_side, max_side, max_pixels, decode_max_bytes);
        let info = rune_webp::decode_info(&bytes, webp_limits).map_err(map_webp_err)?;
        if !info.is_animated {
            return Ok(None);
        }
        let (w, h) = info.dimensions();
        if w == 0 || h == 0 || w > max_side || h > max_side {
            return Err(over_budget());
        }
        let plays = match info.loop_count {
            rune_webp::LoopCount::Forever => None,
            rune_webp::LoopCount::Times(n) => Some(u32::from(n.get())),
        };
        let num_frames = info.num_frames;
        let mut orientation = info
            .exif
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms);
        let icc = info.icc_profile;
        if orientation == crate::decode::orient::Orientation::NoTransforms {
            orientation = crate::scaled::webp_exif_orientation(&bytes);
        }

        if bytes.len() < 30 || &bytes[12..16] != b"VP8X" {
            return Err(ImageError("invalid animated WebP header".into()));
        }
        let riff_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let riff_end = usize::try_from(riff_size)
            .ok()
            .and_then(|n| n.checked_add(8))
            .filter(|&end| end >= 30 && end <= bytes.len())
            .ok_or_else(|| ImageError("invalid animated WebP RIFF size".into()))?;
        let vp8x_size = u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let vp8x_usize = usize::try_from(vp8x_size)
            .map_err(|_| ImageError("invalid animated WebP VP8X chunk".into()))?;
        let vp8x_padded = vp8x_usize
            .checked_add(vp8x_usize & 1)
            .ok_or_else(|| ImageError("invalid animated WebP VP8X chunk".into()))?;
        let chunk_pos = 20usize
            .checked_add(vp8x_padded)
            .filter(|&p| p <= riff_end)
            .ok_or_else(|| ImageError("invalid animated WebP VP8X chunk".into()))?;
        let vp8x_flags = bytes[20];

        Ok(Some((
            Self {
                bytes,
                riff_end,
                chunk_pos,
                vp8x_flags,
                width: w,
                height: h,
                current: 0,
                num_frames,
                max_alloc,
                limits: webp_limits,
                canvas: Vec::new(),
                frame_buf: Vec::new(),
                state: WebPFrameState::Start,
            },
            (w, h),
            icc,
            orientation,
            plays,
        )))
    }

    fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
        if matches!(self.state, WebPFrameState::Done) || self.current >= self.num_frames {
            return None;
        }
        let (anmf_start, anmf_end) = loop {
            let Some(hdr_end) = self.chunk_pos.checked_add(8).filter(|&e| e <= self.riff_end) else {
                self.state = WebPFrameState::Done;
                return None;
            };
            let start = self.chunk_pos;
            let fourcc = &self.bytes[start..start + 4];
            let raw_size = u32::from_le_bytes([
                self.bytes[start + 4],
                self.bytes[start + 5],
                self.bytes[start + 6],
                self.bytes[start + 7],
            ]);
            let Ok(size) = usize::try_from(raw_size) else {
                self.state = WebPFrameState::Done;
                return Some(Err(ImageError("truncated WebP ANMF chunk".into())));
            };
            let padded = size.checked_add(size & 1).unwrap_or(usize::MAX);
            let Some(next_pos) = hdr_end.checked_add(padded).filter(|&e| e <= self.riff_end) else {
                self.state = WebPFrameState::Done;
                return Some(Err(ImageError("truncated WebP ANMF chunk".into())));
            };
            self.chunk_pos = next_pos;
            if fourcc == b"ANMF" {
                break (start, next_pos);
            }
        };

        let anmf_len = anmf_end - anmf_start;
        let Some(riff_body_len) = anmf_len.checked_add(36).and_then(|n| u32::try_from(n).ok()) else {
            self.state = WebPFrameState::Done;
            return Some(Err(over_budget()));
        };
        let Some(total_len) = anmf_len.checked_add(44) else {
            self.state = WebPFrameState::Done;
            return Some(Err(over_budget()));
        };
        let canvas_len = match (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|n| n.checked_mul(4))
        {
            Some(n) if (n as u64) <= self.max_alloc => n,
            _ => {
                self.state = WebPFrameState::Done;
                return Some(Err(over_budget()));
            }
        };

        // Wrap the single ANMF chunk in a minimal VP8X + ANIM container (transparent background) so
        // `rune_webp::AnimDecoder` decodes one sub-frame at a time without retaining a borrow.
        self.frame_buf.clear();
        if self.frame_buf.try_reserve(total_len).is_err() {
            self.state = WebPFrameState::Done;
            return Some(Err(over_budget()));
        }
        let wm1 = (self.width - 1).to_le_bytes();
        let hm1 = (self.height - 1).to_le_bytes();
        let vp8x = [
            (self.vp8x_flags & 0x10) | 0x02,
            0,
            0,
            0,
            wm1[0],
            wm1[1],
            wm1[2],
            hm1[0],
            hm1[1],
            hm1[2],
        ];
        self.frame_buf.extend_from_slice(b"RIFF");
        self.frame_buf.extend_from_slice(&riff_body_len.to_le_bytes());
        self.frame_buf.extend_from_slice(b"WEBPVP8X");
        self.frame_buf.extend_from_slice(&10u32.to_le_bytes());
        self.frame_buf.extend_from_slice(&vp8x);
        self.frame_buf.extend_from_slice(b"ANIM");
        self.frame_buf.extend_from_slice(&6u32.to_le_bytes());
        self.frame_buf.extend_from_slice(&[0u8; 6]);
        self.frame_buf.extend_from_slice(&self.bytes[anmf_start..anmf_end]);

        let mut decoder = match rune_webp::AnimDecoder::new(&self.frame_buf, self.limits) {
            Ok(d) => d,
            Err(e) => {
                self.state = WebPFrameState::Done;
                return Some(Err(map_webp_err(e)));
            }
        };
        let decoded = match decoder.next_frame() {
            Some(Ok(frame)) => frame,
            Some(Err(e)) => {
                self.state = WebPFrameState::Done;
                return Some(Err(map_webp_err(e)));
            }
            None => {
                self.state = WebPFrameState::Done;
                return None;
            }
        };

        let cw = self.width as usize;
        match self.state {
            WebPFrameState::Start => {
                if self.canvas.try_reserve_exact(canvas_len).is_err() {
                    self.state = WebPFrameState::Done;
                    return Some(Err(over_budget()));
                }
                self.canvas.resize(canvas_len, 0);
            }
            WebPFrameState::Ready => {}
            WebPFrameState::PendingDispose { x, y, width, height } => {
                let (rx, ry, rw, rh) = (x as usize, y as usize, width as usize, height as usize);
                for row in 0..rh {
                    let start = ((ry + row) * cw + rx) * 4;
                    self.canvas[start..start + rw * 4].fill(0);
                }
            }
            WebPFrameState::Done => return None,
        }

        let info = decoded.info;
        let src = decoded.pixels;
        let (fx, fy, fw, fh) =
            (info.x as usize, info.y as usize, info.width as usize, info.height as usize);
        for row in 0..fh {
            let dst_start = ((fy + row) * cw + fx) * 4;
            let src_start = row * fw * 4;
            let dst_row = &mut self.canvas[dst_start..dst_start + fw * 4];
            let src_row = &src[src_start..src_start + fw * 4];
            match info.blend {
                rune_webp::BlendOp::None => dst_row.copy_from_slice(src_row),
                rune_webp::BlendOp::Alpha => {
                    for (d, s) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
                        webp_blend_over(d, s);
                    }
                }
            }
        }

        self.state = match info.dispose {
            rune_webp::DisposeOp::None => WebPFrameState::Ready,
            rune_webp::DisposeOp::Background => WebPFrameState::PendingDispose {
                x: info.x,
                y: info.y,
                width: info.width,
                height: info.height,
            },
        };
        self.current += 1;

        let mut out = Vec::new();
        if out.try_reserve_exact(canvas_len).is_err() {
            self.state = WebPFrameState::Done;
            return Some(Err(over_budget()));
        }
        out.extend_from_slice(&self.canvas);
        Some(Ok(RawAnimFrame {
            width: self.width,
            height: self.height,
            rgba: out,
            delay_ms: f64::from(info.duration_ms),
        }))
    }
}

/// Non-premultiplied Porter-Duff source-over blending (RFC 9649 Section 2.7.1.2).
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
#[inline]
fn webp_blend_over(dst: &mut [u8], src: &[u8]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 {
        dst.copy_from_slice(src);
        return;
    }
    let da = u32::from(dst[3]);
    if da == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let da_eff = da * (255 - sa);
    let out_a_255 = sa * 255 + da_eff;
    let out_a = (out_a_255 + 127) / 255;
    let half = out_a_255 / 2;
    let sa_255 = sa * 255;
    dst[0] = ((u32::from(src[0]) * sa_255 + u32::from(dst[0]) * da_eff + half) / out_a_255) as u8;
    dst[1] = ((u32::from(src[1]) * sa_255 + u32::from(dst[1]) * da_eff + half) / out_a_255) as u8;
    dst[2] = ((u32::from(src[2]) * sa_255 + u32::from(dst[2]) * da_eff + half) / out_a_255) as u8;
    dst[3] = out_a as u8;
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
