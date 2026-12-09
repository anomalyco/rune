//! Non-blocking frame pixel readback for screenshots and live color sampling:
//! [`Tx::capture_frame`], [`Tx::capture_frame_rect`], [`Tx::capture_frame_linear`], and
//! [`Tx::capture_frame_rect_linear`].
//!
//! A handler or [`AppHandle::update`](crate::AppHandle::update) queues a capture on [`Tx`]. The
//! next rendered frame copies its pixels (either from the presented GPU surface / straight-alpha
//! composition texture via a staged `COPY_SRC` readback, or from the CPU painter's buffer) and
//! delivers straight sRGB RGBA8 [`FramePixels`] or straight linear extended-sRGB
//! [`LinearFramePixels`] on a later frame without stalling the UI thread.

mod decode;

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;
use std::sync::{Arc, mpsc};

use crate::Tx;
use crate::runtime::Waker;

pub(crate) use decode::{bytes_per_pixel, crop_rect};
#[cfg(not(test))]
use decode::{decode_region_to_straight_linear_with, decode_region_to_straight_rgba_with};
#[cfg(test)]
pub(crate) use decode::{decode_region_to_straight_linear_with, decode_region_to_straight_rgba_with};
#[cfg(test)]
use decode::{decode_region_to_straight_linear, decode_region_to_straight_rgba};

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

/// Unclamped linear extended-sRGB pixels read back from a rendered frame
/// ([`Tx::capture_frame_linear`], [`Tx::capture_frame_rect_linear`]).
///
/// On wide-color `Rgba16Float` surfaces (`App::wide_color(true)`), out-of-sRGB-gamut values (such
/// as Display P3 red with `r > 1.0` and `g, b < 0.0`) and HDR values (`> 1.0`) are preserved
/// without `[0.0, 1.0]` clamping. On 8-bit sRGB, `Rgb10a2Unorm`, and CPU-painted surfaces,
/// straight sRGB channels are converted to linear `f32` in `[0.0, 1.0]` so callers always receive
/// one uniform linear extended-sRGB representation across native, headless, and web renderers.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearFramePixels {
    /// Width in physical (device) pixels.
    pub width: u32,
    /// Height in physical (device) pixels.
    pub height: u32,
    /// Device pixels per window point (`width as f32 / scale` is the logical width).
    pub scale: f32,
    /// Tightly packed straight (not premultiplied) linear extended-sRGB `[r, g, b, a]` pixels
    /// (`width * height` entries, row-major from top-left).
    pub rgba: Arc<[[f32; 4]]>,
}

impl LinearFramePixels {
    /// Returns the straight linear extended-sRGB `[r, g, b, a]` pixel at device coordinates
    /// `(x, y)`, or `None` when out of bounds or `rgba` is shorter than `width * height`.
    pub fn pixel(&self, x: u32, y: u32) -> Option<[f32; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let idx = (y as usize).checked_mul(self.width as usize)?.checked_add(x as usize)?;
        self.rgba.get(idx).copied()
    }

    /// Returns the pixel at device coordinates `(x, y)` as an unclamped [`Color`](crate::Color),
    /// preserving out-of-sRGB-gamut (e.g. Display P3) and HDR values, or `None` when out of bounds
    /// or `rgba` is shorter than `width * height`.
    ///
    /// ```
    /// use std::sync::Arc;
    /// use rune::{Color, LinearFramePixels};
    ///
    /// let p3_red = Color::p3(1.0, 0.0, 0.0);
    /// let px = LinearFramePixels {
    ///     width: 1,
    ///     height: 1,
    ///     scale: 1.0,
    ///     rgba: Arc::from([[p3_red.r, p3_red.g, p3_red.b, p3_red.a]]),
    /// };
    /// let sampled = px.pixel_color(0, 0).expect("in-bounds pixel");
    /// assert!(sampled.r > 1.2 && sampled.g < 0.0 && sampled.b < 0.0);
    /// assert_eq!(px.pixel_color(1, 0), None);
    /// ```
    pub fn pixel_color(&self, x: u32, y: u32) -> Option<crate::Color> {
        let [r, g, b, a] = self.pixel(x, y)?;
        Some(crate::Color { r, g, b, a })
    }
}

/// Why a frame capture request did not return pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CaptureError {
    /// The requested crop rectangle was empty, non-finite, or outside the rendered frame.
    EmptyRect,
    /// The window or surface closed before the captured frame finished.
    WindowClosed,
    /// The surface cannot be copied on this device (lacks `COPY_SRC`).
    UnsupportedSurface,
    /// The rendered surface pixel format cannot be decoded for frame capture.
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

/// Target pixel representation requested by a pending capture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CaptureKind {
    Srgb8,
    LinearF32,
}

/// Decoded capture payload carried over the internal channel and runtime action queue so sRGB8 and
/// linear float requests share one staging readback batch and host lifecycle.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum CapturedData {
    Srgb8(FramePixels),
    LinearF32(LinearFramePixels),
}

/// What a `Tx::capture_frame*` callback runs with on the UI thread.
pub(crate) type CaptureFn =
    Box<dyn FnOnce(crate::states::States<'_>, Result<CapturedData, CaptureError>, &mut Tx)>;

/// A queued capture request on [`Tx`]. `Tx` is `Clone`; clones share the callback and the runtime
/// takes it once when latching.
#[derive(Clone)]
pub(crate) struct CaptureRequest {
    pub(crate) rect: Option<[f32; 4]>,
    pub(crate) kind: CaptureKind,
    callback: Rc<Cell<Option<CaptureFn>>>,
}

impl CaptureRequest {
    pub(crate) fn take(&self) -> Option<(Option<[f32; 4]>, CaptureKind, CaptureFn)> {
        self.callback.take().map(|f| (self.rect, self.kind, f))
    }
}

impl fmt::Debug for CaptureRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureRequest")
            .field("rect", &self.rect)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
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

    /// Captures the next rendered frame's pixels and delivers straight linear extended-sRGB
    /// [`LinearFramePixels`] to `on_result` on a later frame without clamping wide-gamut or HDR
    /// channels on `Rgba16Float` surfaces.
    ///
    /// Reuses the same non-blocking staged readback batch as [`Tx::capture_frame`] (zero extra
    /// render passes). On SDR 8-bit, `Rgb10a2Unorm`, and CPU-painted surfaces, pixels are decoded
    /// from straight sRGB into linear `f32` values in `[0.0, 1.0]`.
    ///
    /// ```
    /// # use rune::{CaptureError, LinearFramePixels, Tx};
    /// # struct App { shot: Option<Result<LinearFramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_linear(|s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_linear<S: 'static>(
        &mut self,
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture_linear(None, on_result);
    }

    /// Like [`Tx::capture_frame_linear`], cropped to `rect` (`[x, y, width, height]` in window
    /// points), rounded out to whole device pixels and clamped to the frame bounds.
    ///
    /// Delivers [`Err(CaptureError::EmptyRect)`](CaptureError::EmptyRect) when `rect` is empty,
    /// non-finite, or lies outside the rendered frame.
    ///
    /// ```
    /// # use rune::{CaptureError, LinearFramePixels, Tx};
    /// # struct App { shot: Option<Result<LinearFramePixels, CaptureError>> }
    /// # fn _capture(tx: &mut Tx) {
    /// tx.capture_frame_rect_linear([16.0, 16.0, 9.0, 9.0], |s: &mut App, result, _| {
    ///     s.shot = Some(result);
    /// });
    /// # }
    /// ```
    pub fn capture_frame_rect_linear<S: 'static>(
        &mut self,
        rect: [f32; 4],
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        self.push_frame_capture_linear(Some(rect), on_result);
    }

    fn push_frame_capture<S: 'static>(
        &mut self,
        rect: Option<[f32; 4]>,
        on_result: impl FnOnce(&mut S, Result<FramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        let f: CaptureFn = Box::new(move |states, result, tx| {
            let typed = result.and_then(|data| match data {
                CapturedData::Srgb8(px) => Ok(px),
                CapturedData::LinearF32(_) => Err(CaptureError::Failed("capture format mismatch".into())),
            });
            if let Some(s) = states.cast::<S>() {
                on_result(s, typed, tx);
            }
        });
        self.cold_mut().frame_captures.push(CaptureRequest {
            rect,
            kind: CaptureKind::Srgb8,
            callback: Rc::new(Cell::new(Some(f))),
        });
    }

    fn push_frame_capture_linear<S: 'static>(
        &mut self,
        rect: Option<[f32; 4]>,
        on_result: impl FnOnce(&mut S, Result<LinearFramePixels, CaptureError>, &mut Tx) + 'static,
    ) {
        let f: CaptureFn = Box::new(move |states, result, tx| {
            let typed = result.and_then(|data| match data {
                CapturedData::LinearF32(px) => Ok(px),
                CapturedData::Srgb8(_) => Err(CaptureError::Failed("capture format mismatch".into())),
            });
            if let Some(s) = states.cast::<S>() {
                on_result(s, typed, tx);
            }
        });
        self.cold_mut().frame_captures.push(CaptureRequest {
            rect,
            kind: CaptureKind::LinearF32,
            callback: Rc::new(Cell::new(Some(f))),
        });
    }
}

/// One pending capture waiting for the next rendered frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingCapture {
    pub(crate) id: u64,
    pub(crate) rect: Option<[f32; 4]>,
    pub(crate) kind: CaptureKind,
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
        let Some((rect, kind, f)) = request.take() else { return };
        self.enqueue_raw(rect, kind, f);
    }

    /// Enqueues a type-erased capture callback directly (used by `--inspect-socket`'s `snap`).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn enqueue_raw(&mut self, rect: Option<[f32; 4]>, kind: CaptureKind, callback: CaptureFn) {
        self.next_id += 1;
        let id = self.next_id;
        self.pending.push(PendingCapture { id, rect, kind });
        self.callbacks.push((id, callback));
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
    sender: mpsc::Sender<(u64, Result<CapturedData, CaptureError>)>,
    wake: Waker,
}

impl ReplySink {
    pub(crate) fn send(&self, id: u64, result: Result<CapturedData, CaptureError>) {
        if self.sender.send((id, result)).is_ok() {
            (self.wake)();
        }
    }
}

/// Host-owned channel receiving asynchronous frame capture results, analogous to `clipboard::Client`.
pub(crate) struct CaptureClient {
    sender: mpsc::Sender<(u64, Result<CapturedData, CaptureError>)>,
    replies: mpsc::Receiver<(u64, Result<CapturedData, CaptureError>)>,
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

    pub(crate) fn send(&self, id: u64, result: Result<CapturedData, CaptureError>) {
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

fn decode_region_for_kind(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: wgpu::TextureFormat,
    srgb_blend: bool,
    scale: f32,
    kind: CaptureKind,
) -> Result<CapturedData, CaptureError> {
    match kind {
        CaptureKind::Srgb8 => decode_region_to_straight_rgba_with(src, row_bytes, region, format, srgb_blend).map(|rgba| {
            CapturedData::Srgb8(FramePixels {
                width: region[2],
                height: region[3],
                scale,
                rgba: rgba.into(),
            })
        }),
        CaptureKind::LinearF32 => {
            decode_region_to_straight_linear_with(src, row_bytes, region, format, srgb_blend).map(|rgba| {
                CapturedData::LinearF32(LinearFramePixels {
                    width: region[2],
                    height: region[3],
                    scale,
                    rgba: rgba.into(),
                })
            })
        }
    }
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
    emit: &mut impl FnMut(u64, Result<CapturedData, CaptureError>),
) {
    for req in requests {
        let res = crop_rect(req.rect, scale, size).and_then(|region| {
            decode_region_for_kind(bgra, stride, region, wgpu::TextureFormat::Bgra8Unorm, true, scale, req.kind)
        });
        emit(req.id, res);
    }
}

/// One valid capture slice inside a batched GPU readback.
pub(crate) struct CaptureItem {
    pub(crate) id: u64,
    /// Relative to the batched readback's origin: `[rel_x, rel_y, width, height]`.
    pub(crate) rel_rect: [u32; 4],
    pub(crate) kind: CaptureKind,
}

/// A single staged GPU texture-to-buffer copy answering one or more capture requests for one frame.
pub(crate) struct GpuCaptureBatch {
    pub(crate) readback: rune_staging::Readback,
    pub(crate) format: wgpu::TextureFormat,
    pub(crate) srgb_blend: bool,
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
    srgb_blend: bool,
    size: (u32, u32),
    scale: f32,
    requests: Vec<PendingCapture>,
    emit: &mut impl FnMut(u64, Result<CapturedData, CaptureError>),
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

    let mut valid: Vec<(u64, CaptureKind, [u32; 4])> = Vec::with_capacity(requests.len());
    for req in requests {
        match crop_rect(req.rect, scale, size) {
            Ok(px) => valid.push((req.id, req.kind, px)),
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
    for &(_, _, [x, y, w, h]) in &valid {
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
        .map(|(id, kind, [x, y, w, h])| CaptureItem { id, rel_rect: [x - bx0, y - by0, w, h], kind })
        .collect();
    Some(GpuCaptureBatch { readback, format, srgb_blend, scale, items })
}

impl GpuCaptureBatch {
    /// Fails every request in this batch with `error`.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn fail(
        self,
        error: CaptureError,
        emit: &mut impl FnMut(u64, Result<CapturedData, CaptureError>),
    ) {
        for item in self.items {
            emit(item.id, Err(error.clone()));
        }
    }

    /// Decodes every request in this batch from `mapped` (the mapped readback buffer slice).
    pub(crate) fn decode_mapped(&self, mapped: &[u8]) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
        let padded_row = self.readback.padded_row() as usize;
        self.items
            .iter()
            .map(|item| {
                let res = decode_region_for_kind(
                    mapped,
                    padded_row,
                    item.rel_rect,
                    self.format,
                    self.srgb_blend,
                    self.scale,
                    item.kind,
                );
                (item.id, res)
            })
            .collect()
    }

    /// Maps the readback buffer on a background worker thread without blocking the UI thread,
    /// converts pixels to the requested format (straight sRGB RGBA8 or straight linear
    /// extended-sRGB `f32`), and delivers each result through `sink`.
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
            let results = match slice.get_mapped_range() {
                Ok(view) => self.decode_mapped(&view),
                Err(e) => {
                    let err = CaptureError::Failed(e.to_string());
                    self.items.iter().map(|item| (item.id, Err(err.clone()))).collect()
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
    pub(crate) fn finish_blocking(
        self,
        device: &wgpu::Device,
    ) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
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
    pub(crate) fn finish_blocking(
        self,
        _device: &wgpu::Device,
    ) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
        self.items
            .into_iter()
            .map(|item| (item.id, Err(CaptureError::UnsupportedSurface)))
            .collect()
    }
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
