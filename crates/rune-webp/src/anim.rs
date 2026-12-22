//! Streaming `ANIM` / `ANMF` animated WebP frame decoder and canvas compositor
//! (RFC 9649 Sections 2.7.1.1 and 2.7.1.2).

use alloc::vec::Vec;

use crate::error::{ChunkBudget, DecodeLimits, WebpError, try_alloc_vec};
use crate::riff::{
    Bitstream, ChunkIter, ParsedPayload, WebpInfo, parse_container, validate_anmf_bounds,
};
use crate::{
    ALPHA_MASK_U64, AlphaMode, decode_bitstream_rgba8, decode_bitstream_rgba8_alloc,
    load_u64_pair_le, premultiply_rgba8, premultiply_rgba8_into, vp8, vp8l,
};

/// Stack tile size (256 RGBA8 pixels = 1 KiB) for single-pass fill and premultiply emission.
const RGBA_TILE_BYTES: usize = 1024;

/// Frame blending method from an `ANMF` header (RFC 9649 Section 2.7.1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlendOp {
    /// Non-premultiplied Porter-Duff source-over alpha blending (wire bit `0`).
    Alpha,
    /// Overwrite destination pixels directly without blending (wire bit `1`).
    None,
}

/// Frame disposal method from an `ANMF` header (RFC 9649 Section 2.7.1.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisposeOp {
    /// Leave the canvas unmodified after displaying this frame (wire bit `0`).
    None,
    /// Clear this frame's rectangle to the background color before drawing the next frame (`1`).
    Background,
}

/// Descriptor for one decoded `ANMF` sub-frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    /// Horizontal offset on the canvas in pixels (always even, `frame_x * 2`).
    pub x: u32,
    /// Vertical offset on the canvas in pixels (always even, `frame_y * 2`).
    pub y: u32,
    /// Sub-frame width in pixels (`>= 1`).
    pub width: u32,
    /// Sub-frame height in pixels (`>= 1`).
    pub height: u32,
    /// Display duration in milliseconds.
    pub duration_ms: u32,
    /// Blending mode applied when compositing this sub-frame onto the canvas.
    pub blend: BlendOp,
    /// Disposal action applied to this sub-frame's rectangle after it is displayed.
    pub dispose: DisposeOp,
}

/// One decoded raw `ANMF` sub-frame (not composited onto the full canvas).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedFrame {
    /// Geometry, timing, blending, and disposal metadata for this sub-frame.
    pub info: FrameInfo,
    /// Straight-alpha packed `RGBA8` pixels of length `info.width * info.height * 4`.
    pub pixels: Vec<u8>,
}

/// One composited full-canvas animation frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompositedFrame {
    /// Canvas width in pixels.
    pub width: u32,
    /// Canvas height in pixels.
    pub height: u32,
    /// Display duration in milliseconds.
    pub duration_ms: u32,
    /// Packed `RGBA8` pixels of length `width * height * 4`.
    pub pixels: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct FrameRect {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

#[derive(Clone, Copy, Debug)]
enum DecoderState {
    Start,
    Ready,
    PendingDispose(FrameRect),
    Done,
}

/// Lazy, streaming frame-by-frame decoder for animated WebP (`VP8X` + `ANIM` + `ANMF`).
///
/// Call [`Self::next_frame`] to iterate raw decoded sub-frames, or [`Self::next_composited`] /
/// [`Self::read_frame_rgba8`] to composite frames onto the canvas with RFC 9649 blending and
/// disposal rules.
#[derive(Clone, Debug)]
pub struct AnimDecoder<'a> {
    info: WebpInfo,
    limits: DecodeLimits,
    chunk_budget: ChunkBudget,
    iter: ChunkIter<'a>,
    background: [u8; 4],
    canvas: Vec<u8>,
    frame_scratch: Vec<u8>,
    state: DecoderState,
}

impl<'a> AnimDecoder<'a> {
    /// Opens an animated WebP stream and validates its container, `ANIM` header, and `ANMF` rects.
    ///
    /// Returns [`WebpError::InvalidAnimation`] if the image is not animated.
    pub fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, WebpError> {
        let parsed = parse_container(bytes, limits, true)?;
        let ParsedPayload::Animated { body, after_vp8x_budget } = parsed.payload else {
            return Err(WebpError::InvalidAnimation);
        };
        let background = parsed.info.background_color;
        Ok(Self {
            info: parsed.info,
            limits,
            chunk_budget: after_vp8x_budget,
            iter: ChunkIter::new(body),
            background,
            canvas: Vec::new(),
            frame_scratch: Vec::new(),
            state: DecoderState::Start,
        })
    }

    /// Returns parsed container metadata and animation header fields.
    #[inline]
    pub fn info(&self) -> &WebpInfo {
        &self.info
    }

    /// Overrides the `[R, G, B, A]` background color used to clear the initial canvas and
    /// `DisposeOp::Background` rectangles.
    ///
    /// Browsers and callers such as `rune-image` commonly override this to `[0, 0, 0, 0]`.
    #[inline]
    pub fn set_background_color(&mut self, rgba: [u8; 4]) {
        self.background = rgba;
    }

    /// Decodes the next raw `ANMF` sub-frame into a newly allocated straight-alpha `RGBA8` buffer
    /// without advancing or allocating the compositor canvas.
    pub fn next_frame(&mut self) -> Option<Result<DecodedFrame, WebpError>> {
        match self.state {
            DecoderState::Done => return None,
            DecoderState::Start | DecoderState::Ready | DecoderState::PendingDispose(_) => {}
        }
        let (frame_info, payload) = match self.pull_next_anmf() {
            Ok(Some(v)) => v,
            Ok(None) => {
                self.state = DecoderState::Done;
                return None;
            }
            Err(e) => {
                self.state = DecoderState::Done;
                return Some(Err(e));
            }
        };
        if let Err(e) = self.limits.check_image_bytes(frame_info.width, frame_info.height, 4) {
            self.state = DecoderState::Done;
            return Some(Err(e));
        }
        let pixels = match decode_anmf_payload_alloc(
            payload,
            frame_info.width,
            frame_info.height,
            self.limits,
            &mut self.chunk_budget,
        ) {
            Ok(v) => v,
            Err(e) => {
                self.state = DecoderState::Done;
                return Some(Err(e));
            }
        };
        Some(Ok(DecodedFrame { info: frame_info, pixels }))
    }

    /// Decodes and composites the next frame into caller-supplied `dst` (`width * height * 4`
    /// bytes) using `alpha_mode`, returning `Ok(Some(duration_ms))` or `Ok(None)` when exhausted.
    ///
    /// An `InvalidBufferLength` mismatch leaves decoder state untouched; any decode, canvas-limit,
    /// or allocation error transitions the decoder to its terminal state so later calls return
    /// `Ok(None)` rather than skipping a frame or compositing onto stale canvas pixels.
    pub fn read_frame_into(
        &mut self,
        dst: &mut [u8],
        alpha_mode: AlphaMode,
    ) -> Result<Option<u32>, WebpError> {
        if matches!(self.state, DecoderState::Done) {
            return Ok(None);
        }
        let canvas_len = match self.limits.check_image_bytes(self.info.width, self.info.height, 4) {
            Ok(n) => n,
            Err(e) => {
                self.state = DecoderState::Done;
                return Err(e);
            }
        };
        if dst.len() != canvas_len {
            return Err(WebpError::InvalidBufferLength { expected: canvas_len, actual: dst.len() });
        }
        match self.composite_next_frame(canvas_len) {
            Ok(Some(duration_ms)) => {
                self.copy_canvas_to(dst, alpha_mode);
                Ok(Some(duration_ms))
            }
            Ok(None) => Ok(None),
            Err(e) => {
                self.state = DecoderState::Done;
                Err(e)
            }
        }
    }

    fn composite_next_frame(&mut self, canvas_len: usize) -> Result<Option<u32>, WebpError> {
        let Some((frame_info, payload)) = self.pull_next_anmf()? else {
            self.state = DecoderState::Done;
            return Ok(None);
        };

        let frame_len = self.limits.check_image_bytes(frame_info.width, frame_info.height, 4)?;
        if self.frame_scratch.len() >= frame_len {
            let sub = &mut self.frame_scratch[..frame_len];
            decode_anmf_payload(
                payload,
                frame_info.width,
                frame_info.height,
                self.limits,
                &mut self.chunk_budget,
                sub,
            )?;
        } else {
            let decoded = decode_anmf_payload_alloc(
                payload,
                frame_info.width,
                frame_info.height,
                self.limits,
                &mut self.chunk_budget,
            )?;
            self.frame_scratch = decoded;
        }

        // Allocate and initialize the canvas only after the first sub-frame decodes.
        let mut copied_full = false;
        if self.canvas.is_empty() {
            let mut canvas = try_alloc_vec(canvas_len, self.limits.max_bytes)?;
            let full_overwrite = frame_info.x == 0
                && frame_info.y == 0
                && frame_info.width == self.info.width
                && frame_info.height == self.info.height
                && frame_info.blend == BlendOp::None;
            if full_overwrite {
                canvas.extend_from_slice(&self.frame_scratch[..canvas_len]);
                copied_full = true;
            } else {
                push_filled_rgba(&mut canvas, canvas_len, self.background);
            }
            self.canvas = canvas;
        } else if let DecoderState::PendingDispose(rect) = self.state {
            fill_rect(&mut self.canvas, self.info.width, rect, self.background);
        }

        if !copied_full {
            composite_rect(
                &mut self.canvas,
                self.info.width,
                frame_info,
                &self.frame_scratch[..frame_len],
            );
        }

        self.state = match frame_info.dispose {
            DisposeOp::None => DecoderState::Ready,
            DisposeOp::Background => DecoderState::PendingDispose(FrameRect {
                x: frame_info.x,
                y: frame_info.y,
                w: frame_info.width,
                h: frame_info.height,
            }),
        };

        Ok(Some(frame_info.duration_ms))
    }

    fn copy_canvas_to(&self, dst: &mut [u8], alpha_mode: AlphaMode) {
        match alpha_mode {
            AlphaMode::Straight => dst.copy_from_slice(&self.canvas),
            AlphaMode::Premultiplied => premultiply_rgba8_into(&self.canvas, dst),
        }
    }

    /// Decodes and composites the next full-canvas frame into a newly allocated `RGBA8` buffer.
    pub fn next_composited(
        &mut self,
        alpha_mode: AlphaMode,
    ) -> Option<Result<CompositedFrame, WebpError>> {
        if matches!(self.state, DecoderState::Done) {
            return None;
        }
        let canvas_len = match self.limits.check_image_bytes(self.info.width, self.info.height, 4) {
            Ok(n) => n,
            Err(e) => {
                self.state = DecoderState::Done;
                return Some(Err(e));
            }
        };
        let duration_ms = match self.composite_next_frame(canvas_len) {
            Ok(Some(ms)) => ms,
            Ok(None) => return None,
            Err(e) => {
                self.state = DecoderState::Done;
                return Some(Err(e));
            }
        };
        let mut pixels = match try_alloc_vec(canvas_len, self.limits.max_bytes) {
            Ok(v) => v,
            Err(e) => {
                self.state = DecoderState::Done;
                return Some(Err(e));
            }
        };
        match alpha_mode {
            AlphaMode::Straight => pixels.extend_from_slice(&self.canvas),
            AlphaMode::Premultiplied => push_premultiplied_rgba8(&self.canvas, &mut pixels),
        }
        Some(Ok(CompositedFrame {
            width: self.info.width,
            height: self.info.height,
            duration_ms,
            pixels,
        }))
    }

    fn pull_next_anmf(&mut self) -> Result<Option<(FrameInfo, &'a [u8])>, WebpError> {
        pull_next_anmf_from(&mut self.iter, self.info.width, self.info.height, self.limits, &mut self.chunk_budget)
    }
}

/// Canvas geometry, background color, and alpha mode for single-frame-0 still decoding.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FirstFrameSpec {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) background: [u8; 4],
    pub(crate) alpha_mode: AlphaMode,
}

/// Decodes and composites only the first `ANMF` frame directly inside `dst` without allocating a
/// separate compositor canvas or sub-frame scratch buffer.
pub(crate) fn decode_first_frame_into(
    canvas: FirstFrameSpec,
    body: &[u8],
    limits: DecodeLimits,
    mut budget: ChunkBudget,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let mut iter = ChunkIter::new(body);
    let (info, payload) =
        pull_next_anmf_from(&mut iter, canvas.width, canvas.height, limits, &mut budget)?
            .ok_or(WebpError::MissingData)?;
    let frame_len = limits.check_image_bytes(info.width, info.height, 4)?;
    decode_anmf_payload(payload, info.width, info.height, limits, &mut budget, &mut dst[..frame_len])?;
    let full_canvas =
        info.x == 0 && info.y == 0 && info.width == canvas.width && info.height == canvas.height;
    if !full_canvas || info.blend == BlendOp::Alpha {
        scatter_first_frame_in_place(dst, canvas.width, canvas.height, info, canvas.background);
    }
    if canvas.alpha_mode == AlphaMode::Premultiplied {
        premultiply_rgba8(dst);
    }
    Ok(())
}

/// Decodes and composites only the first `ANMF` frame into a single `RGBA8` buffer, deferring the
/// full-canvas reservation until the first sub-frame payload decodes and scattering sub-canvas
/// frames in place.
pub(crate) fn decode_first_frame_alloc(
    canvas: FirstFrameSpec,
    body: &[u8],
    limits: DecodeLimits,
    mut budget: ChunkBudget,
) -> Result<Vec<u8>, WebpError> {
    let canvas_len = limits.check_image_bytes(canvas.width, canvas.height, 4)?;
    let mut iter = ChunkIter::new(body);
    let (info, payload) =
        pull_next_anmf_from(&mut iter, canvas.width, canvas.height, limits, &mut budget)?
            .ok_or(WebpError::MissingData)?;
    limits.check_image_bytes(info.width, info.height, 4)?;
    let mut dst = decode_anmf_payload_alloc(payload, info.width, info.height, limits, &mut budget)?;
    let full_canvas =
        info.x == 0 && info.y == 0 && info.width == canvas.width && info.height == canvas.height;
    if !full_canvas {
        dst.try_reserve_exact(canvas_len - dst.len()).map_err(|_| WebpError::OutOfMemory)?;
        dst.resize(canvas_len, 0);
    }
    if !full_canvas || info.blend == BlendOp::Alpha {
        scatter_first_frame_in_place(&mut dst, canvas.width, canvas.height, info, canvas.background);
    }
    if canvas.alpha_mode == AlphaMode::Premultiplied {
        premultiply_rgba8(&mut dst);
    }
    Ok(dst)
}

/// Moves a packed `info.width * info.height` `RGBA8` frame stored at the start of `dst` into its
/// `(info.x, info.y)` canvas rectangle, compositing over `background` and filling exterior pixels.
///
/// Because `info.width <= canvas_w`, `(info.y + row) * canvas_w + info.x >= row * info.width` and
/// all earlier source rows end at or before `row * info.width`, so reverse row and pixel traversal
/// never overwrites an unread source pixel.
fn scatter_first_frame_in_place(
    dst: &mut [u8],
    canvas_w: u32,
    canvas_h: u32,
    info: FrameInfo,
    background: [u8; 4],
) {
    let cw = canvas_w as usize;
    let ch = canvas_h as usize;
    let fx = info.x as usize;
    let fy = info.y as usize;
    let fw = info.width as usize;
    let fh = info.height as usize;

    for row in (0..fh).rev() {
        let src_px = row * fw;
        let dst_px = (fy + row) * cw + fx;
        match info.blend {
            BlendOp::None => {
                if dst_px != src_px {
                    dst.copy_within(src_px * 4..(src_px + fw) * 4, dst_px * 4);
                }
            }
            BlendOp::Alpha => {
                let pixels = dst.as_chunks_mut::<4>().0;
                for x in (0..fw).rev() {
                    let src = pixels[src_px + x];
                    let mut out = background;
                    blend_over(&mut out, &src);
                    pixels[dst_px + x] = out;
                }
            }
        }
    }

    if fy > 0 {
        fill_rgba(&mut dst[..fy * cw * 4], background);
    }
    if fy + fh < ch {
        fill_rgba(&mut dst[(fy + fh) * cw * 4..ch * cw * 4], background);
    }
    if fx > 0 || fx + fw < cw {
        for y in fy..fy + fh {
            let row_start = y * cw * 4;
            if fx > 0 {
                fill_rgba(&mut dst[row_start..row_start + fx * 4], background);
            }
            if fx + fw < cw {
                fill_rgba(&mut dst[row_start + (fx + fw) * 4..row_start + cw * 4], background);
            }
        }
    }
}

fn pull_next_anmf_from<'a>(
    iter: &mut ChunkIter<'a>,
    canvas_w: u32,
    canvas_h: u32,
    limits: DecodeLimits,
    budget: &mut ChunkBudget,
) -> Result<Option<(FrameInfo, &'a [u8])>, WebpError> {
    while let Some(chunk) = iter.next_chunk(budget)? {
        if &chunk.fourcc != b"ANMF" {
            continue;
        }
        let (x, y, width, height, duration_ms, flags) =
            validate_anmf_bounds(chunk.payload, canvas_w, canvas_h, limits)?;
        let blend = if (flags & 0x02) != 0 { BlendOp::None } else { BlendOp::Alpha };
        let dispose = if (flags & 0x01) != 0 { DisposeOp::Background } else { DisposeOp::None };
        let info = FrameInfo { x, y, width, height, duration_ms, blend, dispose };
        return Ok(Some((info, &chunk.payload[16..])));
    }
    Ok(None)
}

fn parse_anmf_bitstream<'a>(
    sub_bytes: &'a [u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
    budget: &mut ChunkBudget,
) -> Result<Bitstream<'a>, WebpError> {
    let mut iter = ChunkIter::new(sub_bytes);
    let mut alpha: Option<&'a [u8]> = None;
    let mut stream: Option<Bitstream<'a>> = None;

    while let Some(chunk) = iter.next_chunk(budget)? {
        match &chunk.fourcc {
            b"ALPH" => {
                if alpha.is_some() || stream.is_some() {
                    return Err(WebpError::InvalidAnimation);
                }
                alpha = Some(chunk.payload);
            }
            b"VP8 " => {
                if stream.is_some() {
                    return Err(WebpError::InvalidAnimation);
                }
                let hdr = vp8::parse_header(chunk.payload, limits)?;
                if hdr.width != width || hdr.height != height {
                    return Err(WebpError::InvalidDimensions);
                }
                stream = Some(Bitstream::Vp8 { alpha: alpha.take(), data: chunk.payload });
            }
            b"VP8L" => {
                if stream.is_some() || alpha.is_some() {
                    return Err(WebpError::InvalidAnimation);
                }
                let hdr = vp8l::parse_header(chunk.payload, limits)?;
                if hdr.width != width || hdr.height != height {
                    return Err(WebpError::InvalidDimensions);
                }
                stream = Some(Bitstream::Vp8l(chunk.payload));
            }
            _ => {}
        }
    }
    if alpha.is_some() {
        return Err(WebpError::InvalidAnimation);
    }
    stream.ok_or(WebpError::MissingData)
}

fn decode_anmf_payload(
    sub_bytes: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
    budget: &mut ChunkBudget,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let bs = parse_anmf_bitstream(sub_bytes, width, height, limits, budget)?;
    decode_bitstream_rgba8(bs, width, height, limits, dst)
}

fn decode_anmf_payload_alloc(
    sub_bytes: &[u8],
    width: u32,
    height: u32,
    limits: DecodeLimits,
    budget: &mut ChunkBudget,
) -> Result<Vec<u8>, WebpError> {
    let bs = parse_anmf_bitstream(sub_bytes, width, height, limits, budget)?;
    decode_bitstream_rgba8_alloc(bs, width, height, limits)
}

fn push_filled_rgba(dst: &mut Vec<u8>, len: usize, color: [u8; 4]) {
    if color == [0, 0, 0, 0] {
        dst.resize(dst.len() + len, 0);
        return;
    }
    let mut tile = [0u8; RGBA_TILE_BYTES];
    fill_rgba(&mut tile[..len.min(RGBA_TILE_BYTES)], color);
    let mut rem = len;
    while rem > 0 {
        let take = rem.min(RGBA_TILE_BYTES);
        dst.extend_from_slice(&tile[..take]);
        rem -= take;
    }
}

fn push_premultiplied_rgba8(src: &[u8], dst: &mut Vec<u8>) {
    let mut tile = [0u8; RGBA_TILE_BYTES];
    for chunk in src.chunks(RGBA_TILE_BYTES) {
        let len = chunk.len() & !3;
        premultiply_rgba8_into(&chunk[..len], &mut tile[..len]);
        dst.extend_from_slice(&tile[..len]);
    }
}

fn fill_rgba(buf: &mut [u8], color: [u8; 4]) {
    if color == [0, 0, 0, 0] {
        buf.fill(0);
        return;
    }
    for px in buf.chunks_exact_mut(4) {
        px.copy_from_slice(&color);
    }
}

fn fill_rect(canvas: &mut [u8], canvas_w: u32, rect: FrameRect, color: [u8; 4]) {
    let cw = canvas_w as usize;
    let rx = rect.x as usize;
    let ry = rect.y as usize;
    let rw = rect.w as usize;
    let rh = rect.h as usize;
    for row in 0..rh {
        let start = ((ry + row) * cw + rx) * 4;
        fill_rgba(&mut canvas[start..start + rw * 4], color);
    }
}

pub(crate) fn composite_rect(canvas: &mut [u8], canvas_w: u32, info: FrameInfo, src: &[u8]) {
    let cw = canvas_w as usize;
    let fx = info.x as usize;
    let fy = info.y as usize;
    let fw = info.width as usize;
    let fh = info.height as usize;
    let row_bytes = fw * 4;

    for row in 0..fh {
        let dst_start = ((fy + row) * cw + fx) * 4;
        let src_start = row * row_bytes;
        let dst_row = &mut canvas[dst_start..dst_start + row_bytes];
        let src_row = &src[src_start..src_start + row_bytes];
        match info.blend {
            BlendOp::None => dst_row.copy_from_slice(src_row),
            BlendOp::Alpha => {
                let (d_blocks, d_tail) = dst_row.as_chunks_mut::<16>();
                let (s_blocks, s_tail) = src_row.as_chunks::<16>();
                for (dc, sc) in d_blocks.iter_mut().zip(s_blocks) {
                    let (w0, w1) = load_u64_pair_le(sc);
                    if ((w0 | w1) & ALPHA_MASK_U64) == 0 {
                        continue;
                    }
                    if (w0 & w1 & ALPHA_MASK_U64) == ALPHA_MASK_U64 {
                        dc.copy_from_slice(sc);
                        continue;
                    }
                    for (dp, sp) in
                        dc.as_chunks_mut::<4>().0.iter_mut().zip(sc.as_chunks::<4>().0)
                    {
                        blend_over(dp, sp);
                    }
                }
                for (dp, sp) in
                    d_tail.as_chunks_mut::<4>().0.iter_mut().zip(s_tail.as_chunks::<4>().0)
                {
                    blend_over(dp, sp);
                }
            }
        }
    }
}

/// Non-premultiplied Porter-Duff source-over blending (RFC 9649 Section 2.7.1.2).
#[inline]
pub(crate) fn blend_over(dst: &mut [u8; 4], src: &[u8; 4]) {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return;
    }
    if sa == 255 {
        *dst = *src;
        return;
    }
    let da = u32::from(dst[3]);
    if da == 0 {
        *dst = *src;
        return;
    }
    let sa_255 = sa * 255;
    let inv_sa = 255 - sa;
    if da == 255 {
        let da_eff = 255 * inv_sa;
        dst[0] = ((u32::from(src[0]) * sa_255 + u32::from(dst[0]) * da_eff + 32_512) / 65_025) as u8;
        dst[1] = ((u32::from(src[1]) * sa_255 + u32::from(dst[1]) * da_eff + 32_512) / 65_025) as u8;
        dst[2] = ((u32::from(src[2]) * sa_255 + u32::from(dst[2]) * da_eff + 32_512) / 65_025) as u8;
        dst[3] = 255;
        return;
    }
    let da_eff = da * inv_sa;
    let out_a_255 = sa_255 + da_eff;
    let out_a = (out_a_255 + 127) / 255;
    let half = out_a_255 / 2;
    dst[0] = ((u32::from(src[0]) * sa_255 + u32::from(dst[0]) * da_eff + half) / out_a_255) as u8;
    dst[1] = ((u32::from(src[1]) * sa_255 + u32::from(dst[1]) * da_eff + half) / out_a_255) as u8;
    dst[2] = ((u32::from(src[2]) * sa_255 + u32::from(dst[2]) * da_eff + half) / out_a_255) as u8;
    dst[3] = out_a as u8;
}