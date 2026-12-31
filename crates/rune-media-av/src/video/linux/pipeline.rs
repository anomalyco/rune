//! GStreamer `playbin3` / `playbin` + `appsink` pipeline builder and live playback worker thread.
//!
//! Contains zero `unsafe` code: all FFI calls and GObject / `GstMiniObject` reference counts are
//! managed by RAII wrappers in [`super::ffi`].

mod paired;
mod preroll;
mod worker;

use super::super::phases::Item;
use super::super::{Kind, MediaSource, Meta, Shared};
use super::abi::{GstApi, GstState, GstStateChange};
use super::audio_sink::{normalize_gst_audio_device, select_gst_audio_sink_with};
use super::caps::{VIDEO_APPSINK_CAPS, build_appsink_caps};
use super::ffi::{BusEvent, GstBusRef, GstCapsRef, GstElementRef, GstSampleRef};
use super::lifecycle::{
    BufferingInput, DmabufLifecycle, MediaStreamSlot, PlaybinChoice, PullWake, classify_buffering,
    decide_pull_wake, is_local_file_media_source, should_use_playbin,
};
use crate::frame::plane_pool::PlaneBufferPool;
use super::state::{
    DecodedFrame, FirstFrameLatch, ResolvedSource, playbin_flags, sanitize_time,
    should_drop_queued_frame_on_pause,
};
use crate::lock::lock;
use crate::native_surface::linux as ns_linux;
use rune_core::time::Instant;
use std::ffi::CString;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Poll slice for active playback / preroll (16 ms in GStreamer nanoseconds).
pub(super) const POLL_NS: u64 = 16_000_000;
/// Bounded state probe before detaching a stuck async `playbin` teardown (50 ms).
const ASYNC_TEARDOWN_CHECK_NS: u64 = 50_000_000;
/// Cap on concurrently detached `rune-gst-reap` threads finishing stuck audio-sink teardowns.
const MAX_DETACHED_REAPERS: usize = 4;

static DETACHED_REAPERS: AtomicUsize = AtomicUsize::new(0);

#[allow(deprecated)]
fn try_reserve_reaper_slot() -> bool {
    DETACHED_REAPERS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < MAX_DETACHED_REAPERS).then_some(n + 1)
        })
        .is_ok()
}

/// Ensures a moved `playbin` still transitions to `GST_STATE_NULL` (and releases any deferred
/// dmabuf quarantine strictly after `set_null()` returns) even if thread spawn fails.
struct DetachedPlaybin {
    playbin: GstElementRef,
    dmabuf_lifecycle: Option<Arc<DmabufLifecycle<GstSampleRef>>>,
}

fn finish_deferred_dmabuf(stopped: bool, lc: Option<Arc<DmabufLifecycle<GstSampleRef>>>) {
    if let Some(lc) = lc {
        if stopped {
            lc.mark_pipeline_stopped();
        } else {
            lc.retain_unstopped();
        }
    }
}

impl Drop for DetachedPlaybin {
    fn drop(&mut self) {
        finish_deferred_dmabuf(self.playbin.set_null(), self.dmabuf_lifecycle.take());
    }
}

/// Owns a GStreamer `playbin`/`playbin3` pipeline and guarantees ordered teardown before any
/// element, bus, or quarantined dmabuf sample reference is released.
pub(super) struct GstPipeline {
    pub(super) appsink: Option<GstElementRef>,
    bus: Option<GstBusRef>,
    playbin: Option<GstElementRef>,
    stream_slot: Option<MediaStreamSlot>,
    paired: Option<paired::PairedState>,
    /// Explicit `(fourcc, modifier)` pairs advertised for zero-copy dmabuf import on this
    /// pipeline (empty for headless, audio-only, software renderer, downgraded playback, or
    /// missing `libgstallocators`).
    pub(super) import_formats: Vec<(u32, u64)>,
    pub(super) dmabuf_disabled: bool,
    pub(super) used_playbin3: bool,
    pub(super) dmabuf_lifecycle: Arc<DmabufLifecycle<GstSampleRef>>,
    pub(super) plane_pool: PlaneBufferPool,
    /// Target of the last successful accurate seek in nanoseconds, or `GST_CLOCK_TIME_NONE`.
    last_exact_seek_ns: std::sync::atomic::AtomicU64,
}

impl Drop for GstPipeline {
    fn drop(&mut self) {
        self.teardown(false);
    }
}

impl GstPipeline {
    /// Performs a flushing seek on `playbin` and records the target when `exact` succeeds so
    /// segment-clipped CFR buffers can recover their unclipped frame start timestamp.
    pub(super) fn seek(&self, rate: f64, at_ns: i64, exact: bool) -> bool {
        let ok = self.playbin().seek(rate, at_ns, exact);
        if ok {
            let stored = if exact { at_ns.max(0) as u64 } else { super::state::GST_CLOCK_TIME_NONE };
            self.last_exact_seek_ns.store(stored, std::sync::atomic::Ordering::Relaxed);
        }
        ok
    }

    /// Returns the target of the last successful accurate seek in seconds, if any.
    pub(super) fn last_exact_seek(&self) -> Option<f64> {
        super::state::gst_ns_to_secs(self.last_exact_seek_ns.load(std::sync::atomic::Ordering::Relaxed))
    }

    pub(super) fn playbin(&self) -> &GstElementRef { self.playbin.as_ref().expect("GstPipeline used after teardown") }
    pub(super) fn audio_control(&self) -> &GstElementRef { self.paired.as_ref().map_or_else(|| self.playbin(), |p| &p.volume) }
    pub(super) fn query_duration_ns(&self) -> Option<i64> { self.paired.as_ref().and_then(|p| p.volume.query_duration_ns()).filter(|&d| d > 0).or_else(|| self.playbin().query_duration_ns()) }

    pub(super) fn bus(&self) -> &GstBusRef {
        self.bus.as_ref().expect("GstPipeline used after teardown")
    }

    /// Ordered, idempotent pipeline teardown:
    /// 1. Flush the bus so no further messages queue.
    /// 2. Flush, stop to `Null`, and drop `appsink`.
    /// 3. Stop all non-`playsink` children (decoders, demuxers, `appsrc`) WITHOUT sending
    ///    `FLUSH_START` to `playbin` first (which would deadlock `GstAudioBaseSink` if ALSA /
    ///    PipeWire is blocked in `prepare()`).
    /// 4. Release quarantined dmabuf samples (now that video decoders are stopped) and drop `bus`.
    /// 5. Take `playbin`: if `detach_if_async` and state is still async after 50 ms (with fewer
    ///    than 4 detached reapers active), finish `set_null()` on a detached `rune-gst-reap`
    ///    thread; otherwise flush and `set_null()` in place.
    pub(super) fn teardown(&mut self, detach_if_async: bool) {
        if let Some(bus) = &self.bus {
            bus.set_flushing(true);
        }
        if let Some(appsink) = self.appsink.take() {
            appsink.send_flush_start();
            let _ = appsink.set_null();
            drop(appsink);
        }
        self.plane_pool.close();
        if let Some(slot) = self.stream_slot.take() { slot.clear(); }
        if let Some(mut paired) = self.paired.take() { paired.clear_stream(); }
        let all_non_playsink_stopped =
            self.playbin.as_ref().is_some_and(GstElementRef::stop_non_playsink_children);
        if all_non_playsink_stopped {
            self.dmabuf_lifecycle.mark_pipeline_stopped();
        }
        drop(self.bus.take());
        if let Some(playbin) = self.playbin.take() {
            let deferred_dmabuf =
                (!all_non_playsink_stopped).then(|| Arc::clone(&self.dmabuf_lifecycle));
            if detach_if_async
                && playbin.is_state_async(ASYNC_TEARDOWN_CHECK_NS)
                && try_reserve_reaper_slot()
            {
                let detached = DetachedPlaybin { playbin, dmabuf_lifecycle: deferred_dmabuf };
                let spawned = std::thread::Builder::new()
                    .name("rune-gst-reap".into())
                    .spawn(move || {
                        struct ReaperSlotGuard;
                        impl Drop for ReaperSlotGuard {
                            fn drop(&mut self) {
                                DETACHED_REAPERS.fetch_sub(1, Ordering::Release);
                            }
                        }
                        let _slot = ReaperSlotGuard;
                        drop(detached);
                    });
                if spawned.is_err() {
                    DETACHED_REAPERS.fetch_sub(1, Ordering::Release);
                }
            } else {
                playbin.send_flush_start();
                finish_deferred_dmabuf(playbin.set_null(), deferred_dmabuf);
                drop(playbin);
            }
        }
    }

    pub(super) fn build(
        api: GstApi,
        source: &ResolvedSource,
        headers: &[(String, String)],
        kind: Kind,
        headless: bool,
        playbin_choice: PlaybinChoice,
    ) -> Result<Self, String> {
        Self::build_with_dmabuf(
            api, source, headers, kind, headless, false, !headless, None, playbin_choice,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn start_live(
        api: GstApi,
        source: &ResolvedSource,
        headers: &[(String, String)],
        kind: Kind,
        video_only: bool,
        muted: bool,
        volume: f32,
        allow_dmabuf: bool,
        output_device: Option<&str>,
        playbin_choice: PlaybinChoice,
    ) -> Result<Self, String> {
        let mut pipe = Self::build_with_dmabuf(
            api,
            source,
            headers,
            kind,
            false,
            video_only,
            allow_dmabuf,
            output_device,
            playbin_choice,
        )?;
        pipe.playbin().set_bool_prop(c"mute", muted || video_only);
        pipe.playbin().set_double_prop(c"volume", f64::from(volume.clamp(0.0, 1.0)));
        if pipe.playbin().set_state(GstState::Paused) == GstStateChange::Failure {
            let mut msg = "failed to start GStreamer pipeline".to_owned();
            while let Some(ev) = pipe.bus().pop() {
                if let BusEvent::Error { message, .. } = ev {
                    msg = message;
                    break;
                }
            }
            pipe.teardown(false);
            return Err(msg);
        }
        Ok(pipe)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn build_with_dmabuf(
        api: GstApi,
        source: &ResolvedSource,
        headers: &[(String, String)],
        kind: Kind,
        headless: bool,
        video_only: bool,
        allow_dmabuf_hint: bool,
        output_device: Option<&str>,
        playbin_choice: PlaybinChoice,
    ) -> Result<Self, String> {
        let gpu = (!headless && kind == Kind::Video).then(ns_linux::render_gpu_info).flatten();
        let skip_audio = kind == Kind::Video && video_only;
        let is_appsrc = matches!(source, ResolvedSource::AppSrc(_));
        // Force `playbin` (never falling back to `playbin3`) for `appsrc://` byte streams so
        // `uridecodebin` / `decodebin` expose per-pipeline `autoplug-select` and cannot bypass
        // the local-only factory filter. Also prefer `playbin` on recognized NVIDIA/Intel/AMD
        // GPUs, for `video_only` playback, and when retrying a stalled local preroll
        // (`PlaybinChoice::PreferPlaybin`) so hooks stay scoped strictly to this pipeline.
        let (playbin, used_playbin3) = if is_appsrc {
            (GstElementRef::make(api, c"playbin")?, false)
        } else if should_use_playbin(playbin_choice, gpu.as_ref(), skip_audio) {
            match GstElementRef::make(api, c"playbin") {
                Ok(el) => (el, false),
                Err(_) => (GstElementRef::make(api, c"playbin3")?, true),
            }
        } else {
            match GstElementRef::make(api, c"playbin3") {
                Ok(el) => (el, true),
                Err(_) => (GstElementRef::make(api, c"playbin")?, false),
            }
        };
        if let Some(gpu) = gpu {
            playbin.connect_gpu_decoder_sort(gpu);
        }
        if skip_audio {
            playbin.connect_skip_audio_autoplug();
        }

        let stream_slot = match source {
            ResolvedSource::Uri(uri) => {
                let c_uri = CString::new(uri.as_str())
                    .map_err(|_| "media URI contains a NUL byte".to_owned())?;
                playbin.set_string_prop(c"uri", &c_uri);
                if !headers.is_empty() {
                    playbin.connect_source_setup_headers(headers.to_vec());
                }
                None
            }
            ResolvedSource::AppSrc(stream) => {
                let slot = MediaStreamSlot::new(stream.clone());
                if !playbin.connect_restrict_appsrc_autoplug(slot.clone()) {
                    return Err(
                        "could not restrict GStreamer autoplugging for in-memory media stream"
                            .to_owned(),
                    );
                }
                playbin.set_string_prop(c"uri", c"appsrc://");
                playbin.connect_source_setup_stream(slot.clone());
                Some(slot)
            }
        };

        let mut import_formats = Vec::new();
        let mut dmabuf_disabled = !allow_dmabuf_hint;
        let appsink = match kind {
            Kind::Video => {
                let sink = GstElementRef::make(api, c"appsink")?;
                let allow_dmabuf = !headless
                    && allow_dmabuf_hint
                    && api.supports_dmabuf()
                    && ns_linux::import_target().is_some();
                if allow_dmabuf {
                    import_formats = ns_linux::import_formats();
                }
                let caps_str = build_appsink_caps(&import_formats, allow_dmabuf);
                dmabuf_disabled |= caps_str == VIDEO_APPSINK_CAPS;
                let c_caps = CString::new(caps_str)
                    .map_err(|_| "invalid appsink caps literal".to_owned())?;
                let caps = GstCapsRef::from_str(api, &c_caps)?;
                let max_buffers = if headless { 1 } else { 2 };
                sink.appsink_configure(&caps, !headless, !headless, max_buffers);
                if !dmabuf_disabled {
                    let _proposed = sink.appsink_propose_dmabuf_video_meta();
                }
                if headless && sink.has_property(c"wait-on-eos") {
                    sink.set_bool_prop(c"wait-on-eos", false);
                }
                playbin.set_element_prop(c"video-sink", &sink);
                Some(sink)
            }
            Kind::Audio => {
                let fake_video = GstElementRef::make(api, c"fakesink")?;
                fake_video.set_bool_prop(c"sync", false);
                playbin.set_element_prop(c"video-sink", &fake_video);
                None
            }
        };

        if headless || (kind == Kind::Video && video_only) {
            let fake_audio = GstElementRef::make(api, c"fakesink")?;
            fake_audio.set_bool_prop(c"sync", false);
            playbin.set_element_prop(c"audio-sink", &fake_audio);
        } else if let Some(device) = normalize_gst_audio_device(output_device) {
            let audio_sink = make_audio_sink(api, &device)?;
            playbin.set_element_prop(c"audio-sink", &audio_sink);
        }

        playbin.set_arg(c"flags", playbin_flags(kind, headless, video_only));

        let bus = playbin
            .bus()
            .ok_or_else(|| "GStreamer pipeline did not provide a message bus".to_owned())?;

        Ok(Self {
            appsink,
            bus: Some(bus),
            playbin: Some(playbin),
            stream_slot,
            paired: None,
            import_formats,
            dmabuf_disabled,
            used_playbin3,
            dmabuf_lifecycle: Arc::new(DmabufLifecycle::new()),
            plane_pool: PlaneBufferPool::new(),
            last_exact_seek_ns: std::sync::atomic::AtomicU64::new(super::state::GST_CLOCK_TIME_NONE),
        })
    }

    /// Disables dmabuf negotiation on this pipeline instance, switches `appsink` to system-memory
    /// `VIDEO_APPSINK_CAPS`, and pushes upstream `GST_EVENT_RECONFIGURE`. Idempotent.
    pub(super) fn downgrade_dmabuf(&mut self) {
        if self.dmabuf_disabled {
            return;
        }
        self.dmabuf_disabled = true;
        self.import_formats.clear();
        self.dmabuf_lifecycle.request_downgrade();
        if let Some(sink) = &self.appsink {
            sink.appsink_downgrade_to_system_memory();
        }
    }

    /// Applies any deferred downgrade requested by Vulkan dmabuf import failure or quarantine
    /// pressure; returns `true` when dmabuf is disabled on this pipeline.
    pub(super) fn sync_dmabuf_downgrade(&mut self) -> bool {
        if !self.dmabuf_disabled && self.dmabuf_lifecycle.is_downgrade_requested() {
            self.downgrade_dmabuf();
        }
        self.dmabuf_disabled
    }

    pub(super) fn detect_has_audio(&self, kind: Kind, stream_has_audio: Option<bool>) -> bool {
        if kind == Kind::Audio || self.paired.is_some() {
            return true;
        }
        if let Some(has) = stream_has_audio {
            return has;
        }
        if let Some(n_audio) = self.playbin().get_int_prop(c"n-audio") {
            return n_audio > 0;
        }
        true
    }
}

fn make_audio_sink(api: GstApi, device: &str) -> Result<GstElementRef, String> {
    let c_device = CString::new(device)
        .map_err(|_| "audio output device ID contains a NUL byte".to_owned())?;
    select_gst_audio_sink_with(device, |kind| {
        let sink = GstElementRef::make(api, kind.factory_name())?;
        let Some(&prop) = kind.device_properties().iter().find(|&&p| sink.has_property(p)) else {
            return Err("element exposes no device selector property".to_owned());
        };
        sink.set_string_prop(prop, &c_device);
        Ok(sink)
    })
}

#[derive(Clone, Copy, Debug)]
struct SeekCmd {
    at: f64,
    exact: bool,
    rate: f32,
    restart: bool,
}

struct WorkerState {
    // UI -> worker commands
    stop: bool,
    cmd_gen: u64,
    want_playing: bool,
    want_rate: f32,
    want_muted: bool,
    want_volume: f32,
    want_output_device: Option<String>,
    want_audio_track: Option<(u64, u64)>,
    pending_seek: Option<SeekCmd>,
    last_pulled_at: Instant,

    // Worker -> UI telemetry
    ready: bool,
    meta: Option<Meta>,
    orient: crate::native_surface::Orient,
    error: Option<String>,
    eos: bool,
    local_file: bool,
    seeking: bool,
    reopening: bool,
    gst_buffering: bool,
    stalled: bool,
    parked: bool,
    parked_undrawn: bool,
    undrawn_paused: bool,
    undrawn_suppressed: bool,
    first_frame_hold: FirstFrameLatch,
    position: f64,
    position_at: Option<Instant>,
    latest_frame: Option<(DecodedFrame, f64)>,
}

impl WorkerState {
    pub(super) fn is_buffering(&self) -> bool {
        classify_buffering(BufferingInput {
            has_error: self.error.is_some(),
            eos: self.eos,
            ready: self.ready,
            reopening: self.reopening,
            undrawn_paused: self.undrawn_paused,
            local_file: self.local_file,
            seeking: self.seeking,
            gst_buffering: self.gst_buffering,
            stalled: self.stalled,
        })
    }
}

struct WorkerChannel {
    state: Mutex<WorkerState>,
    cv: Condvar,
}

impl WorkerChannel {
    fn new(
        kind: Kind,
        local_file: bool,
        muted: bool,
        volume: f32,
        output_device: Option<String>,
    ) -> Self {
        Self {
            state: Mutex::new(WorkerState {
                stop: false,
                cmd_gen: 0,
                want_playing: false,
                want_rate: 1.0,
                want_muted: muted,
                want_volume: volume,
                want_output_device: output_device,
                want_audio_track: None,
                pending_seek: None,
                last_pulled_at: rune_core::time::now(),
                ready: false,
                meta: None,
                orient: crate::native_surface::Orient::UP,
                error: None,
                eos: false,
                local_file,
                seeking: false,
                reopening: false,
                gst_buffering: false,
                stalled: false,
                parked: false,
                parked_undrawn: false,
                undrawn_paused: false,
                undrawn_suppressed: false,
                first_frame_hold: FirstFrameLatch::new(kind),
                position: 0.0,
                position_at: None,
                latest_frame: None,
            }),
            cv: Condvar::new(),
        }
    }

    fn edit(&self, f: impl FnOnce(&mut WorkerState)) {
        let mut s = lock(&self.state);
        f(&mut s);
        s.cmd_gen = s.cmd_gen.wrapping_add(1);
        drop(s);
        self.cv.notify_all();
    }
}

/// Handle to one live GStreamer playback worker thread. Dropping it signals the worker to stop,
/// transition its pipeline to `GST_STATE_NULL`, and release all GStreamer objects.
pub(super) struct WorkerHandle {
    channel: Arc<WorkerChannel>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        self.channel.edit(|s| s.stop = true);
    }
}

impl WorkerHandle {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn(
        shared: &Arc<Shared>,
        source: MediaSource,
        headers: Vec<(String, String)>,
        kind: Kind,
        video_only: bool,
        muted: bool,
        volume: f32,
        output_device: Option<&str>,
    ) -> Result<Self, String> {
        let init_muted = muted || video_only;
        let init_device = normalize_gst_audio_device(output_device);
        let audio = shared.audio.clone();
        let local_file = is_local_file_media_source(&source) && audio.as_ref().is_none_or(|a| is_local_file_media_source(&a.source));
        let channel = Arc::new(WorkerChannel::new(
            kind,
            local_file,
            init_muted,
            volume,
            init_device.clone(),
        ));
        let worker_ch = Arc::clone(&channel);
        let weak_shared = Arc::downgrade(shared);
        std::thread::Builder::new()
            .name("rune-gst-player".into())
            .spawn(move || {
                worker::run_worker(
                    worker_ch,
                    weak_shared,
                    source, headers, audio, kind,
                    video_only,
                    init_muted,
                    volume,
                    init_device,
                );
            })
            .map_err(|e| format!("could not spawn GStreamer playback thread: {e}"))?;
        Ok(Self { channel })
    }

    pub(super) fn item(&self) -> Item {
        let s = lock(&self.channel.state);
        if let Some(err) = &s.error {
            Item::Failed(err.clone())
        } else if s.ready {
            Item::Ready
        } else {
            Item::Loading
        }
    }

    pub(super) fn meta(&self) -> Option<Meta> {
        lock(&self.channel.state).meta
    }

    pub(super) fn set_muted(&self, muted: bool) {
        self.channel.edit(|s| s.want_muted = muted);
    }

    pub(super) fn set_volume(&self, volume: f32) {
        self.channel.edit(|s| s.want_volume = volume);
    }

    pub(super) fn set_output_device(&self, device_id: Option<&str>) {
        let next = normalize_gst_audio_device(device_id);
        let mut s = lock(&self.channel.state);
        if s.want_output_device == next {
            return;
        }
        s.want_output_device = next;
        s.cmd_gen = s.cmd_gen.wrapping_add(1);
        drop(s);
        self.channel.cv.notify_all();
    }

    pub(super) fn set_rate(&self, rate: f32) {
        let now = rune_core::time::now();
        let mut stale = None;
        self.channel.edit(|s| {
            if rate > 0.0 {
                if !s.want_playing {
                    // Grant a fresh draw grace window so a visible clip paused for >250 ms is
                    // not misclassified as undrawn before its first post-resume frame pulls.
                    s.last_pulled_at = now;
                }
                s.want_playing = true;
                s.want_rate = rate;
                s.parked_undrawn = false;
            } else {
                let was_playing = s.want_playing;
                s.want_playing = false;
                s.position_at = None;
                if was_playing
                    && should_drop_queued_frame_on_pause(
                        s.seeking,
                        s.pending_seek.is_some(),
                        s.first_frame_hold.is_holding(),
                        s.eos,
                    )
                {
                    stale = s.latest_frame.take();
                }
            }
        });
        drop(stale);
    }

    pub(super) fn seek_to(&self, at: f64, exact: bool, rate: f32) {
        let now = rune_core::time::now();
        let clean_at = sanitize_time(at);
        self.channel.edit(|s| {
            s.pending_seek =
                Some(SeekCmd { at: clean_at, exact, rate: rate.max(0.01), restart: false });
            s.seeking = true;
            s.parked_undrawn = false;
            s.eos = false;
            s.position = clean_at;
            s.position_at = None;
            s.latest_frame = None;
            s.last_pulled_at = now;
            s.first_frame_hold.on_seek(clean_at, false);
        });
    }

    pub(super) fn restart(&self, rate: f32) {
        let rate = rate.max(0.01);
        let now = rune_core::time::now();
        self.channel.edit(|s| {
            s.want_playing = true;
            s.want_rate = rate;
            s.pending_seek = Some(SeekCmd { at: 0.0, exact: true, rate, restart: true });
            s.seeking = true;
            s.parked_undrawn = false;
            s.eos = false;
            s.position = 0.0;
            s.position_at = None;
            s.latest_frame = None;
            s.last_pulled_at = now;
            s.first_frame_hold.on_seek(0.0, true);
        });
    }

    pub(super) fn current_time(&self) -> f64 {
        let s = lock(&self.channel.state);
        if s.want_playing
            && !s.seeking
            && !s.gst_buffering
            && !s.stalled
            && !s.eos
            && !s.undrawn_paused
            && !s.parked
            && !s.first_frame_hold.is_holding()
            && let Some(at) = s.position_at
        {
            let delta = rune_core::time::now()
                .saturating_duration_since(at)
                .as_secs_f64()
                .min(0.25);
            return sanitize_time(s.position + delta * f64::from(s.want_rate));
        }
        sanitize_time(s.position)
    }

    pub(super) fn seeking(&self) -> bool {
        lock(&self.channel.state).seeking
    }

    pub(super) fn ended(&self) -> bool {
        lock(&self.channel.state).eos
    }

    pub(super) fn buffering(&self) -> bool {
        lock(&self.channel.state).is_buffering()
    }

    pub(super) fn note_pulled(&self, now: Instant) {
        let wake = {
            let mut guard = lock(&self.channel.state);
            let s = &mut *guard;
            s.last_pulled_at = now;
            let action = decide_pull_wake(
                &mut s.parked_undrawn, &mut s.undrawn_suppressed, s.undrawn_paused,
                s.parked, s.want_playing, s.pending_seek.is_some(), s.error.is_some(),
            );
            if action == PullWake::RestoreParkedFrame {
                s.pending_seek = Some(SeekCmd {
                    at: sanitize_time(s.position), exact: true,
                    rate: s.want_rate.max(0.01), restart: false,
                });
                s.seeking = true;
            }
            if action != PullWake::None {
                s.cmd_gen = s.cmd_gen.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if wake {
            self.channel.cv.notify_all();
        }
    }

    /// Releases `hold_first_frame` once `SurfaceRenderer::submit` has actually submitted the
    /// held `pts == 0` frame to the GPU.
    pub(super) fn note_frame_submitted(&self, frame_id: u64) {
        let wake = {
            let mut s = lock(&self.channel.state);
            if s.first_frame_hold.on_frame_submitted(frame_id) {
                s.cmd_gen = s.cmd_gen.wrapping_add(1);
                true
            } else {
                false
            }
        };
        if wake {
            self.channel.cv.notify_all();
        }
    }

    /// Pops the latest decoded frame and, when holding the `pts == 0` first frame, atomically
    /// records its assigned `frame_id` in `held_frame_id` under the same mutex lock so the
    /// worker thread can never observe a gap between `latest_frame` and `held_frame_id`.
    pub(super) fn take_frame(
        &self,
        alloc_id: &mut dyn FnMut() -> u64,
    ) -> Option<(DecodedFrame, f64, u64)> {
        let now = rune_core::time::now();
        let (frame, wake) = {
            let mut s = lock(&self.channel.state);
            s.last_pulled_at = now;
            let frame = s.latest_frame.take().map(|(decoded, pts)| {
                let id = alloc_id();
                s.first_frame_hold.on_frame_taken(id, now);
                (decoded, pts, id)
            });
            let mut wake = false;
            if s.undrawn_suppressed || s.undrawn_paused {
                s.undrawn_suppressed = false;
                s.cmd_gen = s.cmd_gen.wrapping_add(1);
                wake = true;
            }
            (frame, wake)
        };
        if wake {
            self.channel.cv.notify_all();
        }
        frame
    }
}
