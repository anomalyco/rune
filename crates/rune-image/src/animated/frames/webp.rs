#![forbid(unsafe_code)]
//! Direct animated WebP frame iterator over `rune-webp`.

use std::sync::Arc;

use super::{RawAnimFrame, blend_over, copy_into_vec, over_budget, zero_transparent_rgb};
use crate::{ImageError, ImageLimits};

/// Fixed scratch headroom allowing `rune-webp`'s VP8L prefix-code lookup tables, optional color
/// cache, and transform planes even when a caller sets a tight frame-buffer `max_alloc`. Canvas
/// and yielded frame buffers remain strictly bounded by `max_alloc` below.
const WEBP_DECODE_SCRATCH_BYTES: u64 = 64 * 1024;

#[inline]
pub(in crate::animated) fn webp_decode_limits(
    max_side: u32,
    max_pixels: u64,
    max_alloc: u64,
) -> rune_webp::DecodeLimits {
    let cap = max_alloc.saturating_add(max_alloc / 2).saturating_add(WEBP_DECODE_SCRATCH_BYTES);
    rune_webp::DecodeLimits::new(max_side, max_side, max_pixels, usize::try_from(cap).unwrap_or(usize::MAX))
}

#[inline]
pub(in crate::animated) fn map_webp_err(err: rune_webp::WebpError) -> ImageError {
    match err {
        rune_webp::WebpError::DimensionsExceeded { .. }
        | rune_webp::WebpError::PixelsExceeded { .. }
        | rune_webp::WebpError::MemoryLimitExceeded { .. }
        | rune_webp::WebpError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    }
}

#[derive(Clone, Copy)]
enum WebPFrameState {
    Start,
    Ready,
    PendingDispose { x: u32, y: u32, width: u32, height: u32 },
    Done,
}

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
    pub(in crate::animated) canvas: Vec<u8>,
    frame_buf: Vec<u8>,
    state: WebPFrameState,
}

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

        let webp_limits = webp_decode_limits(max_side, max_pixels, max_alloc);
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
        let num_frames = if limits.first_frame_only() { info.num_frames.min(1) } else { info.num_frames };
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

    pub(in crate::animated) fn next(&mut self) -> Option<Result<RawAnimFrame, ImageError>> {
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

        let info = decoded.info;
        let mut src = decoded.pixels;
        let (cw, ch) = (self.width as usize, self.height as usize);
        let (fx, fy, fw, fh) =
            (info.x as usize, info.y as usize, info.width as usize, info.height as usize);
        if fw.checked_mul(fh).and_then(|n| n.checked_mul(4)) != Some(src.len()) {
            self.state = WebPFrameState::Done;
            return Some(Err(ImageError("WebP frame buffer length mismatch".into())));
        }
        let is_last = self.current + 1 == self.num_frames;
        let is_start = matches!(self.state, WebPFrameState::Start);
        let full = fx == 0 && fy == 0 && fw == cw && fh == ch;
        let delay_ms = f64::from(info.duration_ms);
        if full && (is_start || info.blend == rune_webp::BlendOp::None) {
            // `BlendOp::Alpha` over a transparent-black canvas zeroes RGB on `a == 0` pixels;
            // `BlendOp::None` overwrites the whole canvas verbatim and skips any pending dispose.
            if info.blend == rune_webp::BlendOp::Alpha {
                zero_transparent_rgb(&mut src);
            }
            if is_last {
                (self.canvas, self.frame_buf, self.state) =
                    (Vec::new(), Vec::new(), WebPFrameState::Done);
            } else {
                match info.dispose {
                    rune_webp::DisposeOp::Background => {
                        self.canvas = Vec::new();
                        self.state = WebPFrameState::Start;
                    }
                    rune_webp::DisposeOp::None => {
                        if let Err(err) = copy_into_vec(&mut self.canvas, &src) {
                            self.state = WebPFrameState::Done;
                            return Some(Err(err));
                        }
                        self.state = WebPFrameState::Ready;
                    }
                }
            }
            self.current += 1;
            return Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba: src, delay_ms }));
        }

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
                let (rx, ry, rw, rh) =
                    (x as usize, y as usize, width as usize, height as usize);
                for row in 0..rh {
                    let start = ((ry + row) * cw + rx) * 4;
                    self.canvas[start..start + rw * 4].fill(0);
                }
            }
            WebPFrameState::Done => return None,
        }
        for row in 0..fh {
            let dst_start = ((fy + row) * cw + fx) * 4;
            let src_start = row * fw * 4;
            let dst_row = &mut self.canvas[dst_start..dst_start + fw * 4];
            let src_row = &src[src_start..src_start + fw * 4];
            match info.blend {
                rune_webp::BlendOp::None => dst_row.copy_from_slice(src_row),
                rune_webp::BlendOp::Alpha => {
                    for (d, s) in
                        dst_row.as_chunks_mut::<4>().0.iter_mut().zip(src_row.as_chunks::<4>().0)
                    {
                        blend_over(d, *s);
                    }
                }
            }
        }

        self.current += 1;
        let out = if is_last {
            self.state = WebPFrameState::Done;
            self.frame_buf = Vec::new();
            core::mem::take(&mut self.canvas)
        } else if full && info.dispose == rune_webp::DisposeOp::Background {
            self.state = WebPFrameState::Start;
            core::mem::take(&mut self.canvas)
        } else {
            self.state = match info.dispose {
                rune_webp::DisposeOp::None => WebPFrameState::Ready,
                rune_webp::DisposeOp::Background => WebPFrameState::PendingDispose {
                    x: info.x,
                    y: info.y,
                    width: info.width,
                    height: info.height,
                },
            };
            let mut out = Vec::new();
            if out.try_reserve_exact(canvas_len).is_err() {
                self.state = WebPFrameState::Done;
                return Some(Err(over_budget()));
            }
            out.extend_from_slice(&self.canvas);
            out
        };
        Some(Ok(RawAnimFrame { width: self.width, height: self.height, rgba: out, delay_ms }))
    }
}
