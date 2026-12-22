//! Headless frame output: a ring of staging buffers so the GPU renders the next frame while the
//! last one is read back, and writer threads that stream frames to ffmpeg or PNG files.

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use crate::render::Offscreen;

#[doc(hidden)] pub mod pixel;
#[doc(hidden)] pub mod video;

#[doc(hidden)] pub use pixel::{
    DecodedFrame, decode_readback_to_srgb_rgba8, encode_linear_rgb_to_u16,
    expand_rgba8_to_rgba64le, is_high_depth_format, norm_to_u16, rgba16le_to_rgba8,
    write_png_rgba16le,
};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use pixel::{
    decode_readback_to_rgba64le, expand_2_to_16, expand_8_to_16, expand_10_to_16, hdr_png_cicp,
    u16_to_u8, unpack_rgb10a2_to_rgba64le,
};
#[doc(hidden)] pub use video::{Container, VideoConfig, ffmpeg_args, ffmpeg_args_with};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use video::{ProResProfile, VideoCodec};
#[cfg(not(all(target_arch = "wasm32", not(feature = "tooling"))))]
#[doc(hidden)] pub use video::{parse_bitrate, parse_crf, parse_prores_profile, parse_video_codec};

/// Readbacks and uncaptured frames in flight: rendering frame n + 1 and n + 2 overlaps frame n.
#[doc(hidden)] pub const DEPTH: usize = 3;

/// `path`: `e`, for a directory or PNG frame that failed; outlined off the frame writers.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn path_err(path: &Path, e: &dyn std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

/// An ffmpeg failure message, outlined off the video writer's frame loop.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn ffmpeg_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// A device poll failed while a readback was waited on; outlined off the per-frame readback loop.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn readback_poll_err(error: &dyn std::fmt::Display) -> String {
    format!("{error} while a frame was read back; no image was written")
}

/// Bounds GPU submissions in flight for headless frames that don't read pixels back.
///
/// Without a swap chain or a full readback ring, a tight headless loop submits faster than a
/// slower GPU retires frames, leaving command allocators and driver submission buffers unrecycled.
/// Waiting on the oldest submission once `depth` frames are in flight keeps the GPU pipelined with
/// bounded memory.
#[doc(hidden)] pub struct InFlight<T = rune_gpu::SubmissionIndex> {
    #[doc(hidden)] pub pending: VecDeque<T>,
    #[doc(hidden)] pub depth: usize,
}

impl<T> InFlight<T> {
    #[doc(hidden)] pub fn new(depth: usize) -> Self {
        Self { pending: VecDeque::with_capacity(depth.max(1)), depth: depth.max(1) }
    }

    #[doc(hidden)] pub fn push(&mut self, submission: T) {
        self.pending.push_back(submission);
    }

    /// Retires the oldest submission(s) through `wait` until fewer than `depth` remain in flight.
    #[doc(hidden)] pub fn pace_with(&mut self, mut wait: impl FnMut(T)) {
        while self.pending.len() >= self.depth {
            wait(self.pending.pop_front().unwrap());
        }
    }

    /// Drops tracked submissions after a full device drain (`wait_indefinitely`).
    #[doc(hidden)] pub fn clear(&mut self) {
        self.pending.clear();
    }
}

impl InFlight<rune_gpu::SubmissionIndex> {
    /// Waits on the oldest submission(s) until fewer than `depth` frames remain in flight.
    #[doc(hidden)] pub fn pace(&mut self, device: &rune_gpu::Device) {
        self.pace_with(|oldest| {
            rune_gpu::health::poll(
                device,
                rune_gpu::PollType::Wait { submission_index: Some(oldest), timeout: None },
            ).ok();
        });
    }
}

#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub readback: rune_staging::Readback,
    #[doc(hidden)] pub ready: Arc<AtomicBool>,
}

/// Borrowed slice of a mapped GPU readback staging slot prior to unmapping.
pub(crate) struct MappedReadback<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) row_bytes: usize,
    pub(crate) padded_row: u32,
    pub(crate) height: u32,
}

/// Unmaps a mapped readback buffer on drop, even on early error return or unwind.
///
/// Construct only after `wait_ready_slot` confirms `map_async` returned `Ok`, and declare outside
/// the block owning `BufferView` so the view drops first and releases its active read lease
/// before `Buffer::unmap` executes.
struct UnmapGuard<'a>(&'a rune_gpu::Buffer);

impl Drop for UnmapGuard<'_> {
    fn drop(&mut self) { self.0.unmap(); }
}

/// Staging buffers for an offscreen target, used in order. `T` tags each frame.
#[doc(hidden)] pub struct Readback<T> {
    #[doc(hidden)] pub slots: Vec<Slot>,
    #[doc(hidden)] pub next: usize,
    #[doc(hidden)] pub format: rune_gpu::TextureFormat,
    #[doc(hidden)] pub premultiplied: bool,
    /// Copied frames, oldest first: slot, tag, and whether `map_async` was called.
    #[doc(hidden)] pub pending: VecDeque<(usize, T, bool)>,
}

impl<T> Readback<T> {
    #[doc(hidden)] pub fn new(device: &rune_gpu::Device, target: &Offscreen, depth: usize) -> Self {
        Self::with_format(device, target.width, target.height, target.format(), true, depth)
    }

    #[doc(hidden)] pub fn with_format(
        device: &rune_gpu::Device,
        width: u32,
        height: u32,
        format: rune_gpu::TextureFormat,
        premultiplied: bool,
        depth: usize,
    ) -> Self {
        let bpp = format.block_copy_size(None).unwrap_or(4);
        let slots = (0..depth.max(1)).map(|_| Slot {
            readback: rune_staging::Readback::new(device, "readback ring", width, height, bpp),
            ready: Arc::new(AtomicBool::new(false)),
        }).collect();
        Readback { slots, next: 0, format, premultiplied, pending: VecDeque::new() }
    }

    #[inline]
    #[doc(hidden)] pub fn format(&self) -> rune_gpu::TextureFormat {
        self.format
    }

    #[inline]
    #[doc(hidden)] pub fn premultiplied(&self) -> bool {
        self.premultiplied
    }

    /// Frames that must finish before the next `copy` has a free buffer (waits for the oldest
    /// when every buffer is in flight).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn make_room(&mut self, device: &rune_gpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_make_room(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    #[doc(hidden)] pub fn try_make_room(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        if self.pending.len() >= self.slots.len()
            && let Some(frame) = self.try_pop(device, true)?
        {
            done.push(frame);
        }
        Ok(done)
    }

    /// Same as [`try_make_room`](Self::try_make_room), returning raw tightly packed texture bytes
    /// in `self.format` without down-converting to 8-bit sRGB RGBA.
    #[doc(hidden)] pub fn try_make_room_raw(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        if self.pending.len() >= self.slots.len()
            && let Some(frame) = self.try_pop_raw(device, true)?
        {
            done.push(frame);
        }
        Ok(done)
    }

    /// Records a copy of `target` into the next free buffer. Call `submitted` after the encoder
    /// is submitted.
    #[doc(hidden)] pub fn copy(&mut self, encoder: &mut rune_gpu::CommandEncoder, target: &Offscreen, tag: T) {
        self.copy_texture(encoder, target.texture(), tag);
    }

    /// Records a copy of `texture` into the next free buffer. Call `submitted` after submitting.
    #[doc(hidden)] pub fn copy_texture(&mut self, encoder: &mut rune_gpu::CommandEncoder, texture: &rune_gpu::Texture, tag: T) {
        assert!(self.pending.len() < self.slots.len(), "Readback::make_room first");
        let slot = self.next;
        self.next = (self.next + 1) % self.slots.len();
        self.slots[slot].readback.copy_from(encoder, texture);
        self.pending.push_back((slot, tag, false));
    }

    /// Starts mapping every copied buffer whose commands were submitted.
    #[doc(hidden)] pub fn submitted(&mut self) {
        for (slot, _, mapping) in self.pending.iter_mut().filter(|p| !p.2) {
            let ready = self.slots[*slot].ready.clone();
            ready.store(false, Ordering::Release);
            // A lost device's map fails: the frame stays unready and `pop`'s wait says why.
            self.slots[*slot].readback.buffer().slice(..).map_async(rune_gpu::MapMode::Read, move |r| {
                if r.is_ok() { ready.store(true, Ordering::Release); }
            });
            *mapping = true;
        }
    }

    /// Finished frames in submission order, without waiting.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn ready(&mut self, device: &rune_gpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_ready(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    #[doc(hidden)] pub fn try_ready(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        rune_gpu::health::poll(device, rune_gpu::PollType::Poll).ok();
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop(device, false)? { done.push(frame); }
        Ok(done)
    }

    /// Finished frames in submission order as raw texture bytes, without waiting.
    #[doc(hidden)] pub fn try_ready_raw(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        rune_gpu::health::poll(device, rune_gpu::PollType::Poll).ok();
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop_raw(device, false)? { done.push(frame); }
        Ok(done)
    }

    /// Waits for every frame in flight.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn finish(&mut self, device: &rune_gpu::Device) -> Vec<(T, Vec<u8>)> {
        self.try_finish(device).unwrap_or_else(|e| crate::tooling::args::die(&e))
    }

    #[doc(hidden)] pub fn try_finish(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop(device, true)? { done.push(frame); }
        Ok(done)
    }

    /// Waits for every frame in flight and returns raw texture bytes in `self.format`.
    #[doc(hidden)] pub fn try_finish_raw(&mut self, device: &rune_gpu::Device) -> Result<Vec<(T, Vec<u8>)>, String> {
        let mut done = Vec::new();
        while let Some(frame) = self.try_pop_raw(device, true)? { done.push(frame); }
        Ok(done)
    }

    #[doc(hidden)] pub fn try_pop(&mut self, device: &rune_gpu::Device, wait: bool) -> Result<Option<(T, Vec<u8>)>, String> {
        let Some((tag, raw)) = self.try_pop_raw(device, wait)? else { return Ok(None) };
        let pixels = decode_readback_to_srgb_rgba8(raw, self.format, self.premultiplied);
        Ok(Some((tag, pixels)))
    }

    fn wait_ready_slot(&self, device: &rune_gpu::Device, wait: bool) -> Result<bool, String> {
        let Some(&(slot, _, mapping)) = self.pending.front() else { return Ok(false) };
        assert!(mapping, "Readback::submitted after submitting the copy");
        let ready = &self.slots[slot].ready;
        if !ready.load(Ordering::Acquire) {
            if !wait { return Ok(false); }
            while !ready.load(Ordering::Acquire) {
                match rune_gpu::health::poll(device, rune_gpu::PollType::wait_indefinitely()) {
                    Err(error) => return Err(readback_poll_err(&error)),
                    // Nothing left to wait for, and the map failed.
                    Ok(rune_gpu::PollStatus::QueueEmpty) if !ready.load(Ordering::Acquire) => {
                        return Err("a frame's readback failed; no image was written".into());
                    }
                    Ok(_) => {}
                }
            }
        }
        Ok(true)
    }

    #[doc(hidden)] pub fn try_pop_raw(&mut self, device: &rune_gpu::Device, wait: bool) -> Result<Option<(T, Vec<u8>)>, String> {
        if !self.wait_ready_slot(device, wait)? { return Ok(None); }
        let (slot, tag, _) = self.pending.pop_front().unwrap();
        let raw = self.slots[slot].readback.take_mapped();
        Ok(Some((tag, raw)))
    }

    /// Waits for the oldest in-flight frame (when `wait` is `true`), passes its mapped readback
    /// slice to `f`, and unmaps the staging buffer before returning or unwinding.
    ///
    /// Returns `Ok(None)` without unmapping when no frame is pending or (with `wait == false`) the
    /// oldest frame is not yet mapped.
    pub(crate) fn try_pop_mapped_with<R>(
        &mut self,
        device: &rune_gpu::Device,
        wait: bool,
        f: impl FnOnce(T, MappedReadback<'_>) -> Result<R, String>,
    ) -> Result<Option<R>, String> {
        if !self.wait_ready_slot(device, wait)? { return Ok(None); }
        let (slot_idx, tag, _) = self.pending.pop_front().unwrap();
        let slot = &self.slots[slot_idx];
        slot.ready.store(false, Ordering::Release);
        let buffer = slot.readback.buffer();
        let guard = UnmapGuard(buffer);
        let out = {
            let view = buffer
                .slice(..)
                .get_mapped_range()
                .map_err(|_| "a frame's readback failed; no image was written".to_owned())?;
            let mapped = MappedReadback {
                data: &view,
                row_bytes: slot.readback.row_bytes(),
                padded_row: slot.readback.padded_row(),
                height: slot.readback.height(),
            };
            f(tag, mapped)
        };
        drop(guard);
        out.map(Some)
    }

    /// Passes every finished in-flight frame in submission order to `f` without waiting, unmapping
    /// each staging buffer before moving on (or on error / unwind).
    pub(crate) fn try_ready_mapped_with(
        &mut self,
        device: &rune_gpu::Device,
        mut f: impl FnMut(T, MappedReadback<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        rune_gpu::health::poll(device, rune_gpu::PollType::Poll).ok();
        while self.try_pop_mapped_with(device, false, &mut f)?.is_some() {}
        Ok(())
    }

    /// Waits for every frame in flight in submission order, passing each mapped readback slice to
    /// `f` and unmapping its staging buffer before moving on (or on error / unwind).
    pub(crate) fn try_finish_mapped_with(
        &mut self,
        device: &rune_gpu::Device,
        mut f: impl FnMut(T, MappedReadback<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        while self.try_pop_mapped_with(device, true, &mut f)?.is_some() {}
        Ok(())
    }
}

/// Rows of `width` RGBA pixels from a buffer whose rows are `padded_row` bytes apart.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn unpad(data: &[u8], width: u32, height: u32, padded_row: u32) -> Vec<u8> {
    rune_staging::unpad_rows(data, (width * 4) as usize, height, padded_row)
}

// -------------------------------------------------------------------------------------------
// Writer

/// Messages sent to an attached [`crate::tooling::FrameSink`] worker thread.
///
/// Sending [`SinkMsg::Finish`] explicitly distinguishes a completed capture (`Writer::finish`)
/// from an early abort (`Writer::drop` or sibling writer failure), so `FrameSink::finish` is
/// only invoked after every captured frame succeeded.
#[doc(hidden)] pub enum SinkMsg {
    Frame(crate::tooling::CapturedFrame),
    Finish,
}

#[doc(hidden)] pub enum PngDepth {
    Eight,
    Sixteen { color: crate::image::ColorInfo },
}

#[doc(hidden)] pub struct PngJob {
    #[doc(hidden)] pub path: PathBuf,
    #[doc(hidden)] pub size: (u32, u32),
    #[doc(hidden)] pub pixels: Vec<u8>,
    #[doc(hidden)] pub depth: PngDepth,
}

/// Where finished frames go, off the render thread: ffmpeg's stdin, PNG files, an in-process
/// [`crate::tooling::FrameSink`], or any combination of them.
#[doc(hidden)] pub struct Writer {
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub video: Option<(mpsc::SyncSender<Vec<u8>>, std::thread::JoinHandle<Result<(), String>>, PathBuf)>,
    #[doc(hidden)] pub video_high_depth: bool,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub pngs: Option<(mpsc::SyncSender<PngJob>, Vec<std::thread::JoinHandle<Result<(), String>>>)>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub sink: Option<(mpsc::SyncSender<SinkMsg>, std::thread::JoinHandle<Result<(), String>>)>,
    #[doc(hidden)] pub size: (u32, u32),
}

/// Reap the encoder even if spawning its writer thread fails or the thread panics.
#[doc(hidden)] pub struct Encoder(#[doc(hidden)] pub std::process::Child);

impl Drop for Encoder {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            self.0.kill().ok();
            self.0.wait().ok();
        }
    }
}

impl Writer {
    #[doc(hidden)] pub fn new(size: (u32, u32)) -> Writer {
        Writer { video: None, video_high_depth: false, pngs: None, sink: None, size }
    }

    #[doc(hidden)] pub fn set_size(&mut self, size: (u32, u32)) {
        self.size = size;
    }

    /// Starts ffmpeg using `config`; fails when ffmpeg isn't installed, the extension is unknown,
    /// or `config` is incompatible with the container.
    #[doc(hidden)] pub fn video(&mut self, path: &Path, fps: f64, config: &VideoConfig) -> Result<(), String> {
        let args = ffmpeg_args_with(path, self.size, fps, config)?;
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).map_err(|e| path_err(dir, &e))?;
        }
        let child = std::process::Command::new("ffmpeg").args(&args)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
            .spawn().map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => "--video needs ffmpeg on PATH (macOS: brew install ffmpeg; Debian/Ubuntu: apt install ffmpeg)".to_owned(),
                _ => ffmpeg_err(format_args!("ffmpeg: {e}")),
            })?;
        self.video_high_depth = config.pipes_high_depth();
        self.encode(child, path)
    }

    #[doc(hidden)] pub fn encode(&mut self, mut child: std::process::Child, path: &Path) -> Result<(), String> {
        let mut stdin = child.stdin.take().unwrap();
        let mut child = Encoder(child);
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(DEPTH);
        let out = path.to_owned();
        let thread = std::thread::Builder::new().name("rune-video".into()).spawn(move || {
            let mut failed = None;
            for frame in rx {
                if let Err(e) = stdin.write_all(&frame) {
                    failed = Some(e);
                    break;
                }
            }
            drop(stdin);
            let status = child.0.wait().map_err(|e| ffmpeg_err(format_args!("ffmpeg: {e}")))?;
            match (status.success(), failed) {
                (true, None) => Ok(()),
                (_, Some(e)) => Err(ffmpeg_err(format_args!("ffmpeg stopped reading frames ({e}; {status}); see its message above"))),
                (false, None) => Err(ffmpeg_err(format_args!("ffmpeg failed writing {} ({status})", out.display()))),
            }
        }).map_err(|e| e.to_string())?;
        self.video = Some((tx, thread, path.to_owned()));
        Ok(())
    }

    #[doc(hidden)] pub fn has_video(&self) -> bool { self.video.is_some() }

    #[doc(hidden)] pub fn video_is_high_depth(&self) -> bool { self.video_high_depth }

    #[doc(hidden)] pub fn has_sink(&self) -> bool { self.sink.is_some() }

    /// Starts a dedicated writer thread that delivers frames to `sink` in order and calls
    /// [`crate::tooling::FrameSink::finish`] once on clean completion.
    #[doc(hidden)] pub fn attach_sink(&mut self, mut sink: Box<dyn crate::tooling::FrameSink>) -> Result<(), String> {
        let (tx, rx) = mpsc::sync_channel::<SinkMsg>(DEPTH);
        let thread = std::thread::Builder::new()
            .name("rune-frame-sink".into())
            .spawn(move || {
                while let Ok(msg) = rx.recv() {
                    match msg {
                        SinkMsg::Frame(frame) => sink.frame(frame)?,
                        SinkMsg::Finish => return sink.finish(),
                    }
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        self.sink = Some((tx, thread));
        Ok(())
    }

    #[doc(hidden)] pub fn sink_frame(&mut self, frame: crate::tooling::CapturedFrame) -> Result<(), String> {
        if let Some((tx, _)) = &self.sink && tx.send(SinkMsg::Frame(frame)).is_err() {
            self.finish_inner(false)?;
            return Err("frame sink disconnected".into());
        }
        Ok(())
    }

    #[doc(hidden)] pub fn frame(&mut self, pixels: Vec<u8>) -> Result<(), String> {
        if let Some((tx, ..)) = &self.video && tx.send(pixels).is_err() {
            self.finish_inner(false)?;
            return Err("video writer disconnected".into());
        }
        Ok(())
    }

    /// Encodes `pixels` (RGBA8) as an 8-bit PNG at `path` on a worker thread.
    #[doc(hidden)] pub fn png(&mut self, path: PathBuf, pixels: Vec<u8>) -> Result<(), String> {
        self.enqueue_png(path, pixels, PngDepth::Eight)
    }

    /// Encodes `pixels` (`rgba64le`) as a 16-bit RGBA PNG at `path` on a worker thread.
    #[doc(hidden)] pub fn png16(
        &mut self,
        path: PathBuf,
        pixels: Vec<u8>,
        color: crate::image::ColorInfo,
    ) -> Result<(), String> {
        self.enqueue_png(path, pixels, PngDepth::Sixteen { color })
    }

    #[doc(hidden)] pub fn enqueue_png(&mut self, path: PathBuf, pixels: Vec<u8>, depth: PngDepth) -> Result<(), String> {
        let size = self.size;
        let (tx, _) = self.pngs.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel::<PngJob>(DEPTH * 2);
            let rx = Arc::new(Mutex::new(rx));
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4));
            let threads = (0..workers).map(|_| {
                let rx = rx.clone();
                std::thread::spawn(move || {
                    loop {
                        let job = rx.lock().unwrap().recv();
                        let Ok(PngJob { path, size, pixels, depth }) = job else { return Ok(()) };
                        let res = match depth {
                            PngDepth::Eight => crate::render::write_png(&path, size.0, size.1, &pixels),
                            PngDepth::Sixteen { color } => write_png_rgba16le(&path, size.0, size.1, &pixels, color),
                        };
                        res.map_err(|e| path_err(&path, &e))?;
                    }
                })
            }).collect();
            (tx, threads)
        });
        if tx.send(PngJob { path, size, pixels, depth }).is_err() {
            self.finish_inner(false)?;
            return Err("PNG writers disconnected".into());
        }
        Ok(())
    }

    /// Waits for every frame to be written; the video path when one was made.
    #[doc(hidden)] pub fn finish(mut self) -> Result<Option<PathBuf>, String> { self.finish_inner(true) }

    #[doc(hidden)] pub fn finish_inner(&mut self, finalize_sink: bool) -> Result<Option<PathBuf>, String> {
        // Close all queues before joining, and always join every writer even if one failed.
        let pngs = self.pngs.take().map(|(tx, threads)| { drop(tx); threads });
        let video = self.video.take().map(|(tx, thread, path)| { drop(tx); (thread, path) });
        let sink = self.sink.take().map(|(tx, thread)| {
            if finalize_sink { tx.send(SinkMsg::Finish).ok(); }
            drop(tx);
            thread
        });
        let mut result = Ok(None);
        if let Some(threads) = pngs {
            for t in threads {
                if let Err(e) = t.join().unwrap_or_else(|_| Err("PNG writer panicked".into())) { result = Err(e); }
            }
        }
        if let Some((thread, path)) = video {
            let encoded = thread.join().unwrap_or_else(|_| Err("video writer panicked".into()));
            result = result.and(encoded.map(|()| Some(path)));
        }
        if let Some(thread) = sink {
            let finished = thread.join().unwrap_or_else(|_| Err("frame sink panicked".into()));
            if let Err(e) = finished && result.is_ok() { result = Err(e); }
        }
        result
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Err(e) = self.finish_inner(false) { eprintln!("rune: {e}"); }
    }
}
