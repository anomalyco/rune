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
use decode::{
    decode_region_bgr10_xr_to_straight_linear, decode_region_bgr10_xr_to_straight_rgba,
    decode_region_to_straight_linear_with, decode_region_to_straight_rgba_with,
};
#[cfg(test)]
pub(crate) use decode::{
    decode_region_bgr10_xr_to_straight_linear, decode_region_bgr10_xr_to_straight_rgba,
    decode_region_to_straight_linear_with, decode_region_to_straight_rgba_with,
};
#[cfg(test)]
use decode::{decode_region_to_straight_linear, decode_region_to_straight_rgba};

pub use rune_el::frame::capture::{CaptureError, FramePixels, LinearFramePixels};
pub(crate) use rune_el::frame::capture::{CaptureFn, CaptureKind, CaptureRequest, CapturedData};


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
    sink: ReplySink,
    replies: mpsc::Receiver<(u64, Result<CapturedData, CaptureError>)>,
}

impl Default for CaptureClient {
    fn default() -> Self {
        let (sender, replies) = mpsc::channel();
        Self { sink: ReplySink { sender, wake: Arc::new(|| {}) }, replies }
    }
}

impl CaptureClient {
    pub(crate) fn connect(&mut self, wake: Waker) {
        self.sink.wake = wake;
    }

    pub(crate) fn sink(&self) -> ReplySink {
        self.sink.clone()
    }

    pub(crate) fn send(&self, id: u64, result: Result<CapturedData, CaptureError>) {
        self.sink.send(id, result);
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

#[allow(clippy::too_many_arguments)]
fn decode_region_for_kind(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
    compact_xr: bool,
    srgb_blend: bool,
    scale: f32,
    kind: CaptureKind,
) -> Result<CapturedData, CaptureError> {
    match kind {
        CaptureKind::Srgb8 => {
            let rgba = if compact_xr {
                decode_region_bgr10_xr_to_straight_rgba(src, row_bytes, region)?
            } else {
                decode_region_to_straight_rgba_with(src, row_bytes, region, format, srgb_blend)?
            };
            Ok(CapturedData::Srgb8(FramePixels {
                width: region[2],
                height: region[3],
                scale,
                rgba: rgba.into(),
            }))
        }
        CaptureKind::LinearF32 => {
            let rgba = if compact_xr {
                decode_region_bgr10_xr_to_straight_linear(src, row_bytes, region)?
            } else {
                decode_region_to_straight_linear_with(src, row_bytes, region, format, srgb_blend)?
            };
            Ok(CapturedData::LinearF32(LinearFramePixels {
                width: region[2],
                height: region[3],
                scale,
                rgba: rgba.into(),
            }))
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
            decode_region_for_kind(bgra, stride, region, rune_gpu::TextureFormat::Bgra8Unorm, false, true, scale, req.kind)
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
    pub(crate) format: rune_gpu::TextureFormat,
    pub(crate) compact_xr: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) scale: f32,
    pub(crate) items: Vec<CaptureItem>,
}

/// Encodes one staged `copy_texture_to_buffer` into `encoder` covering the bounding box of all
/// valid `requests`. Requests with invalid rects, unsupported surface usage, or unsupported formats
/// are answered immediately via `emit`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_gpu_captures(
    device: &rune_gpu::Device,
    encoder: &mut rune_gpu::CommandEncoder,
    texture: &rune_gpu::Texture,
    can_copy: bool,
    format: rune_gpu::TextureFormat,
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
    let compact_xr = crate::gpu::texture_compact_wide_color(texture).is_some();
    let Some(bpp) = (if compact_xr { Some(4) } else { bytes_per_pixel(format) }) else {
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
    readback.copy_from_origin(encoder, texture, rune_gpu::Origin3d { x: bx0, y: by0, z: 0 });
    let items = valid
        .into_iter()
        .map(|(id, kind, [x, y, w, h])| CaptureItem { id, rel_rect: [x - bx0, y - by0, w, h], kind })
        .collect();
    Some(GpuCaptureBatch { readback, format, compact_xr, srgb_blend, scale, items })
}

impl GpuCaptureBatch {
    /// Fails every request in this batch with `error`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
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
                    self.compact_xr,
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
            for (id, res) in self.map_and_decode(&gpu.device, || gpu.is_lost()) {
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
        device: &rune_gpu::Device,
    ) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
        self.map_and_decode(device, || false)
    }

    /// Maps the readback buffer, waiting on `device`, and decodes every request; fails them all
    /// when `is_lost` reports the device lost, the poll fails or the buffer doesn't map.
    #[cfg(not(target_arch = "wasm32"))]
    fn map_and_decode(
        &self,
        device: &rune_gpu::Device,
        is_lost: impl Fn() -> bool,
    ) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
        let map_status = Arc::new(std::sync::Mutex::new(None));
        let map_slot = Arc::clone(&map_status);
        let slice = self.readback.buffer().slice(..);
        slice.map_async(rune_gpu::MapMode::Read, move |res| {
            *crate::sync::lock_unpoisoned(&map_slot) = Some(res);
        });
        let poll = rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely());
        let mapped = crate::sync::lock_unpoisoned(&map_status).take();
        let err = if is_lost() {
            CaptureError::DeviceLost
        } else if let Err(err) = poll {
            CaptureError::Failed(format!("GPU poll failed: {err}"))
        } else if !matches!(mapped, Some(Ok(()))) {
            CaptureError::Failed("buffer map failed".into())
        } else {
            let results = match slice.get_mapped_range() {
                Ok(view) => self.decode_mapped(&view),
                Err(e) => self.fail_all(CaptureError::Failed(e.to_string())),
            };
            self.readback.buffer().unmap();
            return results;
        };
        self.fail_all(err)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn fail_all(&self, err: CaptureError) -> Vec<(u64, Result<CapturedData, CaptureError>)> {
        self.items.iter().map(|item| (item.id, Err(err.clone()))).collect()
    }

    /// Blocking GPU readback is unsupported on `wasm32` (live web hosts use async `map_async`).
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn finish_blocking(
        self,
        _device: &rune_gpu::Device,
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
