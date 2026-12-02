//! Non-blocking frame pixel readback for screenshots: [`Tx::capture_frame`] and
//! [`Tx::capture_frame_rect`].
//!
//! A handler or [`AppHandle::update`](crate::AppHandle::update) queues a capture on [`Tx`]. The
//! next rendered frame copies its pixels (either from the presented GPU surface / straight-alpha
//! composition texture via a staged `COPY_SRC` readback, or from the CPU painter's buffer) and
//! delivers straight sRGB RGBA8 [`FramePixels`] on a later frame without stalling the UI thread.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use crate::Tx;
use crate::runtime::Waker;

/// Pixels read back from a rendered frame ([`Tx::capture_frame`], [`Tx::capture_frame_rect`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FramePixels {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Tightly packed straight (not premultiplied) sRGB RGBA8 bytes (`width * height * 4`).
    pub rgba: Arc<[u8]>,
}

impl FramePixels {
    /// Encodes these pixels as an 8-bit RGBA sRGB PNG, or `None` when dimensions are empty or
    /// `rgba.len() != width * height * 4`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune::FramePixels;
    ///
    /// let px = FramePixels {
    ///     width: 1,
    ///     height: 1,
    ///     scale: 1.0,
    ///     rgba: Arc::from([255u8, 0, 0, 255]),
    /// };
    /// let png = px.to_png().expect("1x1 RGBA encodes to PNG");
    /// assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    /// ```
    pub fn to_png(&self) -> Option<Vec<u8>> {
        crate::drag_out::encode_png(self.width, self.height, &self.rgba)
    }
}

/// Why a [`Tx::capture_frame`] or [`Tx::capture_frame_rect`] request did not return pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureError {
    /// The requested crop rectangle was empty, non-finite, or outside the rendered frame.
    EmptyRect,
    /// The window or surface closed before the captured frame finished.
    WindowClosed,
    /// The surface cannot be copied on this device (lacks `COPY_SRC`).
    UnsupportedSurface,
    /// The rendered surface pixel format cannot be converted to RGBA8.
    UnsupportedFormat,
    /// The GPU device was lost before the readback completed.
    DeviceLost,
    /// Readback failed for another platform or driver reason.
    Failed(String),
}

impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRect => f.write_str("capture rectangle is empty or outside the frame"),
            Self::WindowClosed => f.write_str("window closed before frame capture completed"),
            Self::UnsupportedSurface => f.write_str("surface does not support pixel readback"),
            Self::UnsupportedFormat => f.write_str("surface pixel format is unsupported for capture"),
            Self::DeviceLost => f.write_str("GPU device was lost during frame capture"),
            Self::Failed(why) => write!(f, "frame capture failed: {why}"),
        }
    }
}

impl std::error::Error for CaptureError {}

/// What a `Tx::capture_frame` or `Tx::capture_frame_rect` callback runs with on the UI thread.
pub(crate) type CaptureFn = Box<dyn FnOnce(crate::states::States<'_>, Result<FramePixels, CaptureError>, &mut Tx)>;

/// A queued capture request on [`Tx`]. `Tx` is `Clone`; clones share the callback and the runtime
/// takes it once when latching.
#[derive(Clone)]
pub(crate) struct CaptureRequest {
    pub(crate) rect: Option<[f32; 4]>,
    callback: Rc<Cell<Option<CaptureFn>>>,
}

impl CaptureRequest {
    pub(crate) fn take(&self) -> Option<(Option<[f32; 4]>, CaptureFn)> {
        self.callback.take().map(|f| (self.rect, f))
    }
}

impl fmt::Debug for CaptureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureRequest").field("rect", &self.rect).finish_non_exhaustive()
    }
}

impl Tx {
    /// Captures the next rendered frame's pixels and delivers straight sRGB RGBA8
    /// [`FramePixels`] to `on_result` on a later frame.
    ///
    /// Any state changes made in the same transaction (for example hiding a feedback overlay) take
    /// effect before the captured frame is rendered. Readback runs off the UI thread so it does
    /// not stall animation or input. Works with and without a custom
    /// [`Compositor`](crate::Compositor), across wgpu, native Metal, CPU-first, headless, and
    /// web renderers.
    ///
    /// Each request is answered once. If the window closes, the device is lost, or the surface
    /// cannot be copied, `on_result` receives `Err(CaptureError)`.
    ///
    /// ```
    /// # use rune::{CaptureError, FramePixels, Tx};
    /// # struct App { shot: Option<Result<FramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame(|s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame<S: 'static>(
        &mut self,
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture(None, on_result);
    }

    /// Like [`Tx::capture_frame`], cropped to `rect` (`[x, y, width, height]` in window points),
    /// rounded out to whole device pixels and clamped to the frame bounds.
    ///
    /// Delivers [`Err(CaptureError::EmptyRect)`](CaptureError::EmptyRect) when `rect` is empty,
    /// non-finite, or lies outside the rendered frame.
    ///
    /// ```
    /// # use rune::{CaptureError, FramePixels, Tx};
    /// # struct App { shot: Option<Result<FramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_rect([16.0, 16.0, 200.0, 120.0], |s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_rect<S: 'static>(
        &mut self,
        rect: [f32; 4],
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture(Some(rect), on_result);
    }

    fn push_frame_capture<S: 'static>(
        &mut self,
        rect: Option<[f32; 4]>,
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        let f: CaptureFn = Box::new(move |states, result, tx| {
            if let Some(s) = states.cast::<S>() {
                on_result(s, result, tx);
            }
        });
        self.cold_mut().frame_captures.push(CaptureRequest {
            rect,
            callback: Rc::new(Cell::new(Some(f))),
        });
    }
}

/// One pending capture waiting for the next rendered frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingCapture {
    pub(crate) id: u64,
    pub(crate) rect: Option<[f32; 4]>,
}

/// Per-runtime capture request queue and callback registry owned by `HostState`.
#[derive(Default)]
pub(crate) struct CaptureQueue {
    next_id: u64,
    pending: Vec<PendingCapture>,
    callbacks: Vec<(u64, CaptureFn)>,
}

impl CaptureQueue {
    pub(crate) fn enqueue(&mut self, request: CaptureRequest) {
        let Some((rect, f)) = request.take() else { return };
        self.next_id += 1;
        let id = self.next_id;
        self.pending.push(PendingCapture { id, rect });
        self.callbacks.push((id, f));
    }

    #[inline]
    pub(crate) fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub(crate) fn take_pending(&mut self) -> Vec<PendingCapture> {
        std::mem::take(&mut self.pending)
    }

    pub(crate) fn take_callback(&mut self, id: u64) -> Option<CaptureFn> {
        let i = self.callbacks.iter().position(|(cb_id, _)| *cb_id == id)?;
        Some(self.callbacks.remove(i).1)
    }

    /// Drains all unrendered pending entries and returns the ids of every still-unanswered
    /// callback (including in-flight readbacks) so a closing window answers every one once.
    pub(crate) fn take_all_unanswered_ids(&mut self) -> Vec<u64> {
        self.pending.clear();
        self.callbacks.iter().map(|(id, _)| *id).collect()
    }

    pub(crate) fn len_callbacks(&self) -> usize {
        self.callbacks.len()
    }

    pub(crate) fn clear(&mut self) {
        self.pending.clear();
        self.callbacks.clear();
    }
}

/// Thread-safe reply handle handed to async readback workers so finished captures wake the host.
#[derive(Clone)]
pub(crate) struct ReplySink {
    sender: mpsc::Sender<(u64, Result<FramePixels, CaptureError>)>,
    wake: Waker,
}

impl ReplySink {
    pub(crate) fn send(&self, id: u64, result: Result<FramePixels, CaptureError>) {
        if self.sender.send((id, result)).is_ok() {
            (self.wake)();
        }
    }
}

/// Host-owned channel receiving asynchronous frame capture results, analogous to `clipboard::Client`.
pub(crate) struct CaptureClient {
    sender: mpsc::Sender<(u64, Result<FramePixels, CaptureError>)>,
    replies: mpsc::Receiver<(u64, Result<FramePixels, CaptureError>)>,
    wake: Waker,
}

impl Default for CaptureClient {
    fn default() -> Self {
        let (sender, replies) = mpsc::channel();
        Self { sender, replies, wake: Arc::new(|| {}) }
    }
}

impl CaptureClient {
    pub(crate) fn connect(&mut self, wake: Waker) {
        self.wake = wake;
    }

    pub(crate) fn sink(&self) -> ReplySink {
        ReplySink { sender: self.sender.clone(), wake: self.wake.clone() }
    }

    pub(crate) fn send(&self, id: u64, result: Result<FramePixels, CaptureError>) {
        if self.sender.send((id, result)).is_ok() {
            (self.wake)();
        }
    }

    pub(crate) fn receive_core(&self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let mut received = false;
        for (id, result) in self.replies.try_iter() {
            rt.answer_frame_capture(id, result);
            received = true;
        }
        received
    }
}

/// Resolves an optional points `rect` (`[x, y, width, height]`) to whole device pixels
/// `[x, y, width, height]` clamped to `size`.
pub(crate) fn crop_rect(
    rect: Option<[f32; 4]>,
    scale: f32,
    size: (u32, u32),
) -> Result<[u32; 4], CaptureError> {
    if size.0 == 0 || size.1 == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let Some([x, y, w, h]) = rect else {
        return Ok([0, 0, size.0, size.1]);
    };
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite()
        || !scale.is_finite() || scale <= 0.0 || w <= 0.0 || h <= 0.0
    {
        return Err(CaptureError::EmptyRect);
    }
    let max_w = size.0 as f32;
    let max_h = size.1 as f32;
    let x0 = (x * scale).floor().clamp(0.0, max_w) as u32;
    let y0 = (y * scale).floor().clamp(0.0, max_h) as u32;
    let x1 = ((x + w) * scale).ceil().clamp(0.0, max_w) as u32;
    let y1 = ((y + h) * scale).ceil().clamp(0.0, max_h) as u32;
    if x1 <= x0 || y1 <= y0 {
        return Err(CaptureError::EmptyRect);
    }
    Ok([x0, y0, x1 - x0, y1 - y0])
}

/// Bytes per pixel for formats Rune can decode to straight sRGB RGBA8.
pub(crate) fn bytes_per_pixel(format: wgpu::TextureFormat) -> Option<u32> {
    match format {
        wgpu::TextureFormat::Rgba8Unorm
        | wgpu::TextureFormat::Rgba8UnormSrgb
        | wgpu::TextureFormat::Bgra8Unorm
        | wgpu::TextureFormat::Bgra8UnormSrgb
        | wgpu::TextureFormat::Rgb10a2Unorm => Some(4),
        wgpu::TextureFormat::Rgba16Float => Some(8),
        _ => None,
    }
}

/// Extracts `region` (`[x, y, w, h]` in pixels, relative to `src`) from a premultiplied frame
/// buffer with stride `row_bytes` and pixel `format`, converting to tightly packed straight sRGB
/// RGBA8.
pub(crate) fn decode_region_to_straight_rgba(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: wgpu::TextureFormat,
) -> Result<Vec<u8>, CaptureError> {
    let bpp = bytes_per_pixel(format).ok_or(CaptureError::UnsupportedFormat)? as usize;
    let [rx, ry, rw, rh] = region;
    if rw == 0 || rh == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let out_len = (rw as usize)
        .checked_mul(rh as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| CaptureError::Failed("capture buffer size overflow".into()))?;
    let src_row_span = (rw as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture row size overflow".into()))?;
    let x_off = (rx as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture offset overflow".into()))?;

    let mut out = Vec::with_capacity(out_len);
    match format {
        wgpu::TextureFormat::Rgba8Unorm
        | wgpu::TextureFormat::Rgba8UnormSrgb
        | wgpu::TextureFormat::Bgra8Unorm
        | wgpu::TextureFormat::Bgra8UnormSrgb => {
            let bgra = matches!(format, wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb);
            let srgb_target = format.is_srgb();
            for row in 0..rh as usize {
                let start = (ry as usize + row)
                    .checked_mul(row_bytes)
                    .and_then(|o| o.checked_add(x_off))
                    .ok_or_else(|| CaptureError::Failed("capture row offset overflow".into()))?;
                let slice = start
                    .checked_add(src_row_span)
                    .and_then(|end| src.get(start..end))
                    .ok_or_else(|| CaptureError::Failed("mapped readback buffer shorter than expected".into()))?;
                out.extend_from_slice(slice);
            }
            if bgra {
                for p in out.as_chunks_mut::<4>().0 {
                    p.swap(0, 2);
                }
            }
            if srgb_target {
                crate::render::surface_alpha::straight_alpha(&mut out);
            } else {
                for p in out.as_chunks_mut::<4>().0 {
                    let a = p[3];
                    if a == 0 {
                        p[..3].fill(0);
                    } else if a != 255 {
                        for c in &mut p[..3] {
                            *c = ((*c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                        }
                    }
                }
            }
        }
        wgpu::TextureFormat::Rgba16Float => {
            for row in 0..rh as usize {
                let start = (ry as usize + row)
                    .checked_mul(row_bytes)
                    .and_then(|o| o.checked_add(x_off))
                    .ok_or_else(|| CaptureError::Failed("capture row offset overflow".into()))?;
                let slice = start
                    .checked_add(src_row_span)
                    .and_then(|end| src.get(start..end))
                    .ok_or_else(|| CaptureError::Failed("mapped readback buffer shorter than expected".into()))?;
                for px in slice.as_chunks::<8>().0 {
                    let r = half::f16::from_le_bytes([px[0], px[1]]).to_f32();
                    let g = half::f16::from_le_bytes([px[2], px[3]]).to_f32();
                    let b = half::f16::from_le_bytes([px[4], px[5]]).to_f32();
                    let a = half::f16::from_le_bytes([px[6], px[7]]).to_f32().clamp(0.0, 1.0);
                    if a <= 0.0 || !a.is_finite() {
                        out.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let to_u8 = |v: f32| {
                            let linear = (v / a).clamp(0.0, 1.0);
                            (crate::color::srgb_encode(linear) * 255.0).round().clamp(0.0, 255.0) as u8
                        };
                        out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                    }
                }
            }
        }
        wgpu::TextureFormat::Rgb10a2Unorm => {
            for row in 0..rh as usize {
                let start = (ry as usize + row)
                    .checked_mul(row_bytes)
                    .and_then(|o| o.checked_add(x_off))
                    .ok_or_else(|| CaptureError::Failed("capture row offset overflow".into()))?;
                let slice = start
                    .checked_add(src_row_span)
                    .and_then(|end| src.get(start..end))
                    .ok_or_else(|| CaptureError::Failed("mapped readback buffer shorter than expected".into()))?;
                for px in slice.as_chunks::<4>().0 {
                    let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                    let r = (v & 0x3ff) as f32 / 1023.0;
                    let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                    let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                    let a = ((v >> 30) & 0x3) as f32 / 3.0;
                    if a <= 0.0 {
                        out.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let to_u8 = |c: f32| ((c / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                        out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                    }
                }
            }
        }
        _ => return Err(CaptureError::UnsupportedFormat),
    }
    Ok(out)
}

/// Answers `requests` from a CPU-painted premultiplied BGRA8 buffer (`CpuPainter`).
#[cfg_attr(
    all(not(test), any(target_os = "macos", target_os = "ios", target_os = "android")),
    allow(dead_code)
)]
pub(crate) fn capture_cpu_buffer(
    bgra: &[u8],
    size: (u32, u32),
    stride: usize,
    scale: f32,
    requests: Vec<PendingCapture>,
    emit: &mut impl FnMut(u64, Result<FramePixels, CaptureError>),
) {
    for req in requests {
        let res = crop_rect(req.rect, scale, size).and_then(|region| {
            let rgba = decode_region_to_straight_rgba(bgra, stride, region, wgpu::TextureFormat::Bgra8Unorm)?;
            Ok(FramePixels { width: region[2], height: region[3], scale, rgba: rgba.into() })
        });
        emit(req.id, res);
    }
}

/// One valid capture slice inside a batched GPU readback.
pub(crate) struct CaptureItem {
    pub(crate) id: u64,
    /// Relative to the batched readback's origin: `[rel_x, rel_y, width, height]`.
    pub(crate) rel_rect: [u32; 4],
}

/// A single staged GPU texture-to-buffer copy answering one or more capture requests for one frame.
pub(crate) struct GpuCaptureBatch {
    pub(crate) readback: rune_staging::Readback,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) scale: f32,
    pub(crate) items: Vec<CaptureItem>,
}

/// Encodes one staged `copy_texture_to_buffer` into `encoder` covering the bounding box of all
/// valid `requests`. Requests with invalid rects, unsupported surface usage, or unsupported formats
/// are answered immediately via `emit`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_gpu_captures(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    can_copy: bool,
    format: wgpu::TextureFormat,
    size: (u32, u32),
    scale: f32,
    requests: Vec<PendingCapture>,
    emit: &mut impl FnMut(u64, Result<FramePixels, CaptureError>),
) -> Option<GpuCaptureBatch> {
    if requests.is_empty() {
        return None;
    }
    if !can_copy {
        for req in requests {
            emit(req.id, Err(CaptureError::UnsupportedSurface));
        }
        return None;
    }
    let Some(bpp) = bytes_per_pixel(format) else {
        for req in requests {
            emit(req.id, Err(CaptureError::UnsupportedFormat));
        }
        return None;
    };

    let mut valid: Vec<(u64, [u32; 4])> = Vec::with_capacity(requests.len());
    for req in requests {
        match crop_rect(req.rect, scale, size) {
            Ok(px) => valid.push((req.id, px)),
            Err(err) => emit(req.id, Err(err)),
        }
    }
    if valid.is_empty() {
        return None;
    }

    let mut bx0 = u32::MAX;
    let mut by0 = u32::MAX;
    let mut bx1 = 0u32;
    let mut by1 = 0u32;
    for &(_, [x, y, w, h]) in &valid {
        bx0 = bx0.min(x);
        by0 = by0.min(y);
        bx1 = bx1.max(x + w);
        by1 = by1.max(y + h);
    }
    let bw = bx1 - bx0;
    let bh = by1 - by0;
    let readback = rune_staging::Readback::new(device, "frame capture readback", bw, bh, bpp);
    readback.copy_from_origin(encoder, texture, wgpu::Origin3d { x: bx0, y: by0, z: 0 });
    let items = valid
        .into_iter()
        .map(|(id, [x, y, w, h])| CaptureItem { id, rel_rect: [x - bx0, y - by0, w, h] })
        .collect();
    Some(GpuCaptureBatch { readback, format, scale, items })
}

impl GpuCaptureBatch {
    /// Fails every request in this batch with `error`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fail(
        self,
        error: CaptureError,
        emit: &mut impl FnMut(u64, Result<FramePixels, CaptureError>),
    ) {
        for item in self.items {
            emit(item.id, Err(error.clone()));
        }
    }

    /// Decodes every request in this batch from `mapped` (the mapped readback buffer slice).
    pub(crate) fn decode_mapped(&self, mapped: &[u8]) -> Vec<(u64, Result<FramePixels, CaptureError>)> {
        let padded_row = self.readback.padded_row() as usize;
        self.items
            .iter()
            .map(|item| {
                let res = decode_region_to_straight_rgba(mapped, padded_row, item.rel_rect, self.format)
                    .map(|rgba| FramePixels {
                        width: item.rel_rect[2],
                        height: item.rel_rect[3],
                        scale: self.scale,
                        rgba: rgba.into(),
                    });
                (item.id, res)
            })
            .collect()
    }

    /// Maps the readback buffer on a background worker thread without blocking the UI thread,
    /// converts pixels to straight sRGB RGBA8, and delivers each result through `sink`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn spawn_native(self, gpu: Arc<crate::render::Gpu>, sink: ReplySink) {
        let fallback_ids: Vec<u64> = self.items.iter().map(|item| item.id).collect();
        let fallback_sink = sink.clone();
        let spawned = std::thread::Builder::new().name("rune-capture".into()).spawn(move || {
            let map_status: Arc<std::sync::Mutex<Option<Result<(), wgpu::BufferAsyncError>>>> =
                Arc::new(std::sync::Mutex::new(None));
            let map_slot = Arc::clone(&map_status);
            let slice = self.readback.buffer().slice(..);
            slice.map_async(wgpu::MapMode::Read, move |res| {
                *crate::sync::lock_unpoisoned(&map_slot) = Some(res);
            });
            let poll = rune_gpu::health::poll(&gpu.device, wgpu::PollType::wait_indefinitely());
            let mapped_res = crate::sync::lock_unpoisoned(&map_status).take();
            if gpu.is_lost() || poll.is_err() {
                let err = if gpu.is_lost() {
                    CaptureError::DeviceLost
                } else {
                    CaptureError::Failed(format!("GPU poll failed: {}", poll.unwrap_err()))
                };
                self.fail(err, &mut |id, r| sink.send(id, r));
                return;
            }
            if !matches!(mapped_res, Some(Ok(()))) {
                let err = CaptureError::Failed("buffer map failed".into());
                self.fail(err, &mut |id, r| sink.send(id, r));
                return;
            }
            let results = {
                match slice.get_mapped_range() {
                    Ok(view) => self.decode_mapped(&view),
                    Err(e) => {
                        let err = CaptureError::Failed(e.to_string());
                        self.items.iter().map(|item| (item.id, Err(err.clone()))).collect()
                    }
                }
            };
            self.readback.buffer().unmap();
            for (id, res) in results {
                sink.send(id, res);
            }
        });
        if let Err(err) = spawned {
            let err = CaptureError::Failed(format!("could not spawn capture worker: {err}"));
            for id in fallback_ids {
                fallback_sink.send(id, Err(err.clone()));
            }
        }
    }

    /// Synchronously maps and decodes the readback buffer for headless runs and offscreen helpers.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn finish_blocking(self, device: &wgpu::Device) -> Vec<(u64, Result<FramePixels, CaptureError>)> {
        let map_status: Arc<std::sync::Mutex<Option<Result<(), wgpu::BufferAsyncError>>>> =
            Arc::new(std::sync::Mutex::new(None));
        let map_slot = Arc::clone(&map_status);
        let slice = self.readback.buffer().slice(..);
        slice.map_async(wgpu::MapMode::Read, move |res| {
            *crate::sync::lock_unpoisoned(&map_slot) = Some(res);
        });
        if let Err(err) = rune_gpu::health::poll(device, wgpu::PollType::wait_indefinitely()) {
            let e = CaptureError::Failed(format!("GPU poll failed: {err}"));
            return self.items.into_iter().map(|item| (item.id, Err(e.clone()))).collect();
        }
        if !matches!(crate::sync::lock_unpoisoned(&map_status).take(), Some(Ok(()))) {
            let e = CaptureError::Failed("buffer map failed".into());
            return self.items.into_iter().map(|item| (item.id, Err(e.clone()))).collect();
        }
        let results = match slice.get_mapped_range() {
            Ok(view) => self.decode_mapped(&view),
            Err(e) => {
                let err = CaptureError::Failed(e.to_string());
                self.items.iter().map(|item| (item.id, Err(err.clone()))).collect()
            }
        };
        self.readback.buffer().unmap();
        results
    }

    /// Blocking GPU readback is unsupported on `wasm32` (live web hosts use async `map_async`).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn finish_blocking(self, _device: &wgpu::Device) -> Vec<(u64, Result<FramePixels, CaptureError>)> {
        self.items.into_iter().map(|item| (item.id, Err(CaptureError::UnsupportedSurface))).collect()
    }
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
