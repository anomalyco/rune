//! Linux video and audio playback via runtime-loaded (`dlopen`) GStreamer 1.0 (`playbin3` /
//! `playbin` + `appsink`), driven through Rune's [`phases::step`](super::phases::step) state
//! machine.
//!
//! No `libgstreamer-dev` headers or link-time GStreamer libraries are required to build Rune on
//! Linux. `libglib-2.0.so.0`, `libgobject-2.0.so.0`, `libgstreamer-1.0.so.0`, `libgstapp-1.0.so.0`,
//! `libgstvideo-1.0.so.0`, and optional `libgstallocators-1.0.so.0` load lazily on first playback
//! or headless decode; missing runtime libraries or plugins fail cleanly with
//! [`PlayerState::Failed`](super::PlayerState::Failed) and an actionable install hint.
//!
//! Live video hooks per-pipeline `autoplug-sort` to prefer hardware decoders on Rune's active
//! Vulkan render GPU without mutating process-global `GstRegistry` ranks, and negotiates zero-copy
//! `memory:DMABuf` (`DMA_DRM` explicit modifiers + legacy linear) into
//! [`NativeSurface::push_dmabuf`](crate::NativeSurface::push_dmabuf), retaining each `GstSample`
//! until provable GPU read completion (quarantining timed-out reads until `GST_STATE_NULL`) and
//! downgrading `appsink` to system-memory `NV12` / `BGRA` / `RGBA` via `GST_EVENT_RECONFIGURE`
//! whenever dmabuf negotiation or import fails. Audio clips (`Player::audio`) use
//! `fakesink` for video so no video decoder or window is created, and idle players hold zero
//! worker threads or GStreamer pipelines until drawn, preloaded, or played.
//!
//! All per-player GStreamer objects (`playbin3`/`playbin`, `appsink`, `GstBus`) transition
//! synchronously to `GST_STATE_NULL` and release their GObject references (`gst_object_unref` plus
//! pointer clearing, equivalent to `gst_clear_object`) both when a paused or muted-undrawn clip
//! parks after 3 s and when the `Player` drops, tearing down all demux, multiqueue, decoder, and
//! sink streaming threads.
//!
//! By contrast, the runtime-loaded GLib/GObject/GStreamer shared libraries (`libglib-2.0`,
//! `libgobject-2.0`, `libgstreamer-1.0`, and loaded plugins) and their process-global `GType`
//! registry stay process-resident after first load: calling `dlclose` on GObject/GStreamer
//! libraries or invoking `gst_deinit()` while the process may construct another `Player` later is
//! unsound in GLib/GObject.

#[cfg(target_os = "linux")]
pub(crate) mod abi;
mod audio_sink;
mod autoplug;
#[cfg(test)]
mod autoplug_tests;
#[cfg(test)]
mod buffering_tests;
pub(crate) mod caps;
mod diagnostics;
#[cfg(test)]
mod diagnostics_tests;
#[cfg(test)]
mod dmabuf_tests;
#[cfg(target_os = "linux")]
pub(crate) mod ffi;
mod gpu;
pub(crate) mod lifecycle;
mod mapped;
mod orient;
#[cfg(test)]
mod orient_tests;
#[cfg(test)]
mod pause_tests;
#[cfg(target_os = "linux")]
mod pipeline;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod preroll_tests;
#[cfg(target_os = "linux")]
mod probe;
#[cfg(target_os = "linux")]
pub(super) use probe::probe_info;
pub(crate) mod state;
#[cfg(target_os = "linux")]
pub(in crate::video) mod still;
#[cfg(test)]
mod tests;
mod thumbnail;
#[cfg(test)]
mod thumbnail_tests;

#[cfg(target_os = "linux")]
use self::pipeline::WorkerHandle;
#[cfg(target_os = "linux")]
use self::still::StillDecoder;
#[cfg(target_os = "linux")]
use self::state::{
    DecodedFrame, LinuxMediaHost, next_due, run_linux_turn, validate_source_syntax,
};
#[cfg(target_os = "linux")]
use super::phases::Item;
#[cfg(target_os = "linux")]
use super::{Kind, MediaSource, Meta, Shared, VirtualFrameRequest, VirtualPicture, playback_enabled};
#[cfg(target_os = "linux")]
use crate::lock::lock;
#[cfg(target_os = "linux")]
use crate::native_surface::{NativeSurface, Orient};
#[cfg(target_os = "linux")]
use rune_core::time::Instant;
#[cfg(target_os = "linux")]
use std::sync::Arc;

#[cfg(target_os = "linux")]
#[derive(Default)]
pub(crate) struct Native {
    worker: Option<WorkerHandle>,
    still: Option<StillDecoder>,
}

#[cfg(target_os = "linux")]
struct GstHost<'a> {
    shared: &'a Arc<Shared>,
    native: &'a mut Native,
    /// Video frame deferred until after `shared.native` and `shared.ctl` locks drop, so any
    /// `NativeSurface` waker callback runs with no player locks held.
    pending_push: Option<(DecodedFrame, u64, Orient)>,
}

#[cfg(target_os = "linux")]
impl LinuxMediaHost for GstHost<'_> {
    fn has_worker(&self) -> bool {
        self.native.worker.is_some()
    }

    fn start_worker(
        &mut self,
        source: &MediaSource,
        headers: &[(String, String)],
        kind: Kind,
        video_only: bool,
        muted: bool,
        volume: f32,
        output_device: Option<&str>,
    ) -> Result<(), String> {
        let handle = WorkerHandle::spawn(
            self.shared,
            source.clone(),
            headers.to_vec(),
            kind,
            video_only,
            muted,
            volume,
            output_device,
        )?;
        self.native.worker = Some(handle);
        Ok(())
    }

    fn stop_worker(&mut self) {
        self.native.worker = None;
    }

    fn item(&self) -> Item {
        self.native.worker.as_ref().map_or(Item::Loading, WorkerHandle::item)
    }

    fn meta(&self) -> Option<Meta> {
        self.native.worker.as_ref().and_then(WorkerHandle::meta)
    }

    fn set_muted(&mut self, muted: bool) {
        if let Some(worker) = &self.native.worker {
            worker.set_muted(muted);
        }
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(worker) = &self.native.worker {
            worker.set_volume(volume);
        }
    }

    fn set_output_device(&mut self, device_id: Option<&str>) {
        if let Some(worker) = &self.native.worker {
            worker.set_output_device(device_id);
        }
    }

    fn seek_to(&mut self, at: f64, exact: bool, rate: f32) {
        if let Some(worker) = &self.native.worker {
            worker.seek_to(at, exact, rate);
        }
    }

    fn set_rate(&mut self, rate: f32) {
        if let Some(worker) = &self.native.worker {
            worker.set_rate(rate);
        }
    }

    fn restart(&mut self, rate: f32) {
        if let Some(worker) = &self.native.worker {
            worker.restart(rate);
        }
    }

    fn current_time(&self) -> f64 {
        self.native.worker.as_ref().map_or(0.0, WorkerHandle::current_time)
    }

    fn seeking(&self) -> bool {
        self.native.worker.as_ref().is_some_and(WorkerHandle::seeking)
    }

    fn ended(&self) -> bool {
        self.native.worker.as_ref().is_some_and(WorkerHandle::ended)
    }

    fn buffering(&self) -> bool {
        self.native.worker.as_ref().is_some_and(WorkerHandle::buffering)
    }

    fn note_pulled(&mut self, now: Instant) {
        if let Some(worker) = &self.native.worker {
            worker.note_pulled(now);
        }
    }

    fn take_frame(&mut self, alloc_id: &mut dyn FnMut() -> u64) -> Option<(DecodedFrame, f64, u64)> {
        self.native.worker.as_ref().and_then(|w| w.take_frame(alloc_id))
    }

    fn push_frame(&mut self, frame: DecodedFrame, frame_id: u64) -> Result<(), String> {
        let orient = self.native.worker.as_ref().map_or(Orient::UP, WorkerHandle::orient);
        self.pending_push = Some((frame, frame_id, orient));
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(super) fn created(shared: &Arc<Shared>) {
    if let Err(err) = validate_source_syntax(&shared.source, &shared.headers) {
        lock(&shared.ctl).fail(err);
        return;
    }
    if let Some(audio) = &shared.audio
        && let Err(err) = validate_source_syntax(&audio.source, &audio.headers)
    {
        lock(&shared.ctl).fail(err);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn enable() {}

#[cfg(target_os = "linux")]
pub(super) fn probe(
    native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    kind: Kind,
) -> Result<Meta, String> {
    let (still, meta) = StillDecoder::open(source, headers, kind)?;
    native.still = still;
    Ok(meta)
}

#[cfg(target_os = "linux")]
pub(super) fn decode(
    native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    req: VirtualFrameRequest,
) -> Result<(VirtualPicture, f64), String> {
    if native.still.is_none() {
        let _meta = probe(native, source, headers, Kind::Video)?;
    }
    let still = native
        .still
        .as_mut()
        .ok_or_else(|| "no playable video track".to_owned())?;
    let (frame, pts) = still.decode_at(req.at)?;
    Ok((VirtualPicture::Bytes { frame, orient: still.orient() }, pts))
}

#[cfg(target_os = "linux")]
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() {
        return;
    }
    let has_worker = lock(&shared.native).worker.is_some();
    let should_drive = has_worker || {
        let ctl = lock(&shared.ctl);
        ctl.playing() || (shared.kind == Kind::Audio && ctl.pending.is_some())
    };
    if should_drive {
        drive(shared);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn drive(shared: &Arc<Shared>) {
    {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = GstHost { shared, native: &mut native, pending_push: None };
        let _active = run_linux_turn(
            &mut ctl,
            &shared.source,
            &shared.headers,
            &mut host,
            rune_core::time::now(),
            false,
        );
        if let Some(w) = &native.worker {
            w.sync_audio_track(ctl.audio_tracks.requested, ctl.audio_tracks.request_gen);
        }
    }
    shared.settle(true);
}

#[cfg(target_os = "linux")]
pub(super) fn preload(shared: &Arc<Shared>) {
    if shared.kind == Kind::Video {
        drive(shared);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn is_seeking(shared: &Shared) -> bool {
    let worker_seeking = lock(&shared.native)
        .worker
        .as_ref()
        .is_some_and(WorkerHandle::seeking);
    let ctl = lock(&shared.ctl);
    if ctl.failed() {
        return false;
    }
    if !playback_enabled() && !worker_seeking {
        return false;
    }
    ctl.is_seeking() || worker_seeking
}

#[cfg(target_os = "linux")]
pub(super) fn is_buffering(shared: &Shared) -> bool {
    if !playback_enabled() {
        return false;
    }
    let ctl = lock(&shared.ctl);
    ctl.playing() && !ctl.failed() && !ctl.ended() && ctl.buffering
}

#[cfg(target_os = "linux")]
pub(super) fn presented_time(shared: &Shared) -> Option<f64> {
    lock(&shared.ctl).presented
}

#[cfg(target_os = "linux")]
pub(super) fn live_time(shared: &Shared, live: bool) -> Option<f64> {
    if !live {
        return None;
    }
    let current = lock(&shared.native).worker.as_ref()?.current_time();
    Some(lock(&shared.ctl).clamp_time(current))
}

#[cfg(target_os = "linux")]
pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, _target: Instant) -> bool {
    let (active, pending_push) = {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = GstHost { shared, native: &mut native, pending_push: None };
        let active = run_linux_turn(
            &mut ctl,
            &shared.source,
            &shared.headers,
            &mut host,
            rune_core::time::now(),
            true,
        );
        let pending = host.pending_push;
        if let Some(w) = &native.worker {
            w.sync_audio_track(ctl.audio_tracks.requested, ctl.audio_tracks.request_gen);
        }
        (active, pending)
    };
    if let Some((frame, frame_id, orient)) = pending_push {
        let res = match frame {
            DecodedFrame::Bytes(bytes) => surface.push_bytes_oriented(bytes, frame_id, orient),
            DecodedFrame::PooledBytes(pooled) => pooled.push_oriented_to(surface, frame_id, orient),
            DecodedFrame::MappedBytes(mapped) => {
                surface.push_mapped_bytes_oriented(mapped, frame_id, orient)
            }
            DecodedFrame::Dmabuf(dmabuf) => surface.push_dmabuf_oriented(dmabuf, frame_id, orient),
        };
        if let Err(err) = res {
            let mut native = lock(&shared.native);
            let mut ctl = lock(&shared.ctl);
            ctl.fail(err);
            native.worker = None;
            return false;
        }
    }
    active
}

#[cfg(target_os = "linux")]
pub(super) fn note_surface_submitted(shared: &Shared, frame_id: u64) {
    if let Some(worker) = &lock(&shared.native).worker {
        worker.note_frame_submitted(frame_id);
    }
}

#[cfg(target_os = "linux")]
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    next_due(&lock(&shared.ctl), rune_core::time::now())
}