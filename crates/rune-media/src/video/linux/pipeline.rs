//! GStreamer `playbin3` / `playbin` + `appsink` pipeline builder and live playback worker thread.
//!
//! Contains zero `unsafe` code: all FFI calls and GObject / `GstMiniObject` reference counts are
//! managed by RAII wrappers in [`super::ffi`].

use super::super::phases::Item;
use super::super::{Kind, Meta, Shared};
use super::abi::{GstApi, GstState, GstStateChange, gst_api};
use super::caps::{NegotiatedCaps, VIDEO_APPSINK_CAPS};
use super::ffi::{BusEvent, GstBusRef, GstCapsRef, GstElementRef};
use super::state::{GST_SECOND, ResolvedSource, normalize_duration_ns, sanitize_time, secs_to_gst_ns};
use crate::lock::lock;
use crate::native_surface::ByteFrame;
use rune_core::time::Instant;
use std::ffi::CString;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::Duration;

/// Poll slice for active playback / preroll (16 ms in GStreamer nanoseconds).
pub(super) const POLL_NS: u64 = 16_000_000;

/// Owns a GStreamer `playbin3`/`playbin` pipeline and guarantees `GST_STATE_NULL` transition
/// before any element or bus reference is unreffed.
pub(super) struct GstPipeline {
    pub(super) playbin: GstElementRef,
    pub(super) appsink: Option<GstElementRef>,
    pub(super) bus: GstBusRef,
}

impl Drop for GstPipeline {
    fn drop(&mut self) {
        // Transition to NULL synchronously before dropping `appsink`, `bus`, and `playbin` so all
        // GStreamer streaming threads stop and release audio/video resources cleanly.
        self.playbin.set_null();
    }
}

impl GstPipeline {
    pub(super) fn build(
        api: GstApi,
        source: &ResolvedSource,
        headers: &[(String, String)],
        kind: Kind,
        headless: bool,
    ) -> Result<Self, String> {
        let playbin = GstElementRef::make(api, c"playbin3")
            .or_else(|_| GstElementRef::make(api, c"playbin"))?;

        match source {
            ResolvedSource::Uri(uri) => {
                let c_uri = CString::new(uri.as_str())
                    .map_err(|_| "media URI contains a NUL byte".to_owned())?;
                playbin.set_string_prop(c"uri", &c_uri);
                if !headers.is_empty() {
                    playbin.connect_source_setup_headers(headers.to_vec());
                }
            }
            ResolvedSource::AppSrc(stream) => {
                playbin.set_string_prop(c"uri", c"appsrc://");
                playbin.connect_source_setup_stream(stream.clone());
            }
        }

        let appsink = match kind {
            Kind::Video => {
                let sink = GstElementRef::make(api, c"appsink")?;
                let c_caps = CString::new(VIDEO_APPSINK_CAPS)
                    .map_err(|_| "invalid appsink caps literal".to_owned())?;
                let caps = GstCapsRef::from_str(api, &c_caps)?;
                let max_buffers = if headless { 1 } else { 2 };
                sink.appsink_configure(&caps, !headless, !headless, max_buffers);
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

        if headless {
            let fake_audio = GstElementRef::make(api, c"fakesink")?;
            fake_audio.set_bool_prop(c"sync", false);
            playbin.set_element_prop(c"audio-sink", &fake_audio);
        }

        let flags = match (kind, headless) {
            (Kind::Video, false) => c"video+audio+soft-volume",
            (Kind::Video, true) => c"video",
            (Kind::Audio, false) => c"audio+soft-volume",
            (Kind::Audio, true) => c"audio",
        };
        playbin.set_arg(c"flags", flags);

        let bus = playbin
            .bus()
            .ok_or_else(|| "GStreamer pipeline did not provide a message bus".to_owned())?;

        Ok(Self { playbin, appsink, bus })
    }

    pub(super) fn detect_has_audio(&self, kind: Kind, stream_has_audio: Option<bool>) -> bool {
        if kind == Kind::Audio {
            return true;
        }
        if let Some(has) = stream_has_audio {
            return has;
        }
        if let Some(n_audio) = self.playbin.get_int_prop(c"n-audio") {
            return n_audio > 0;
        }
        true
    }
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
    pending_seek: Option<SeekCmd>,

    // Worker -> UI telemetry
    ready: bool,
    meta: Option<Meta>,
    error: Option<String>,
    eos: bool,
    seeking: bool,
    position: f64,
    position_at: Option<Instant>,
    latest_frame: Option<(ByteFrame, f64)>,
}

struct WorkerChannel {
    state: Mutex<WorkerState>,
    cv: Condvar,
}

impl WorkerChannel {
    fn new(muted: bool, volume: f32) -> Self {
        Self {
            state: Mutex::new(WorkerState {
                stop: false,
                cmd_gen: 0,
                want_playing: false,
                want_rate: 1.0,
                want_muted: muted,
                want_volume: volume,
                pending_seek: None,
                ready: false,
                meta: None,
                error: None,
                eos: false,
                seeking: false,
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
    pub(super) fn spawn(
        shared: &Arc<Shared>,
        source: ResolvedSource,
        headers: Vec<(String, String)>,
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<Self, String> {
        let api = gst_api()?;
        let channel = Arc::new(WorkerChannel::new(muted, volume));
        let worker_ch = Arc::clone(&channel);
        let weak_shared = Arc::downgrade(shared);
        std::thread::Builder::new()
            .name("rune-gst-player".into())
            .spawn(move || {
                run_worker(api, worker_ch, weak_shared, source, headers, kind, muted, volume);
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

    pub(super) fn set_rate(&self, rate: f32) {
        self.channel.edit(|s| {
            if rate > 0.0 {
                s.want_playing = true;
                s.want_rate = rate;
            } else {
                s.want_playing = false;
            }
        });
    }

    pub(super) fn seek_to(&self, at: f64, exact: bool, rate: f32) {
        self.channel.edit(|s| {
            s.pending_seek = Some(SeekCmd { at, exact, rate: rate.max(0.01), restart: false });
            s.seeking = true;
            s.eos = false;
            s.position = sanitize_time(at);
            s.position_at = None;
            s.latest_frame = None;
        });
    }

    pub(super) fn restart(&self, rate: f32) {
        let rate = rate.max(0.01);
        self.channel.edit(|s| {
            s.want_playing = true;
            s.want_rate = rate;
            s.pending_seek = Some(SeekCmd { at: 0.0, exact: true, rate, restart: true });
            s.seeking = true;
            s.eos = false;
            s.position = 0.0;
            s.position_at = None;
            s.latest_frame = None;
        });
    }

    pub(super) fn current_time(&self) -> f64 {
        let s = lock(&self.channel.state);
        if s.want_playing
            && !s.seeking
            && !s.eos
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

    pub(super) fn take_frame(&self) -> Option<(ByteFrame, f64)> {
        lock(&self.channel.state).latest_frame.take()
    }
}

fn wake_owner(weak: &Weak<Shared>, kind: Kind) {
    let Some(shared) = weak.upgrade() else { return };
    match kind {
        Kind::Video => shared.wake_windows(),
        Kind::Audio => super::drive(&shared),
    }
}

struct WorkerRun {
    kind: Kind,
    ready: bool,
    applied_gen: u64,
    applied_playing: bool,
    applied_rate: f32,
    applied_muted: bool,
    applied_volume: f32,
    seeking: bool,
    stream_has_audio: Option<bool>,
    video_caps: Option<NegotiatedCaps>,
    fatal: bool,
}

impl WorkerRun {
    fn build_meta(&self, pipe: &GstPipeline) -> Meta {
        let duration = normalize_duration_ns(pipe.playbin.query_duration_ns());
        let sound = pipe.detect_has_audio(self.kind, self.stream_has_audio);
        match self.kind {
            Kind::Video => {
                let (size, frame) = self
                    .video_caps
                    .map_or((None, None), |c| (Some((c.width, c.height)), c.frame_duration));
                Meta { duration, size, frame, sound }
            }
            Kind::Audio => Meta { duration, size: None, frame: None, sound: true },
        }
    }

    fn handle_bus_event(
        &mut self,
        ev: BusEvent,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        match ev {
            BusEvent::Error(msg) => {
                {
                    let mut s = lock(&ch.state);
                    s.error = Some(msg);
                    s.seeking = false;
                }
                self.fatal = true;
                wake_owner(weak, self.kind);
            }
            BusEvent::Eos => {
                {
                    let mut s = lock(&ch.state);
                    s.eos = true;
                    s.seeking = false;
                    if let Some(pos_ns) = pipe.playbin.query_position_ns() {
                        s.position = (pos_ns as f64) / (GST_SECOND as f64);
                    }
                    s.position_at = None;
                }
                self.seeking = false;
                wake_owner(weak, self.kind);
            }
            BusEvent::StreamCollection { has_audio } => {
                self.stream_has_audio = Some(has_audio);
                if self.ready {
                    let meta = self.build_meta(pipe);
                    lock(&ch.state).meta = Some(meta);
                }
            }
            BusEvent::DurationChanged => {
                if self.ready {
                    let meta = self.build_meta(pipe);
                    lock(&ch.state).meta = Some(meta);
                    wake_owner(weak, self.kind);
                }
            }
            BusEvent::AsyncDone => {
                let mut preroll_frame = None;
                if self.kind == Kind::Video
                    && let Some(sink) = &pipe.appsink
                    && let Some(sample) = sink.appsink_try_pull_preroll(0)
                {
                    match sample.unpack() {
                        Ok((frame, caps, pts)) => {
                            self.video_caps = Some(caps);
                            let p = pts.unwrap_or_else(|| {
                                pipe.playbin
                                    .query_position_ns()
                                    .map_or(0.0, |ns| (ns as f64) / (GST_SECOND as f64))
                            });
                            preroll_frame = Some((frame, sanitize_time(p)));
                        }
                        Err(err) => {
                            lock(&ch.state).error = Some(err);
                            self.fatal = true;
                            wake_owner(weak, self.kind);
                            return;
                        }
                    }
                }
                self.ready = true;
                self.seeking = false;
                let meta = self.build_meta(pipe);
                let pos_ns = pipe.playbin.query_position_ns();
                {
                    let mut s = lock(&ch.state);
                    s.ready = true;
                    s.meta = Some(meta);
                    s.seeking = false;
                    if let Some((frame, pts)) = preroll_frame {
                        s.latest_frame = Some((frame, pts));
                        s.position = pts;
                    } else if let Some(ns) = pos_ns {
                        s.position = (ns as f64) / (GST_SECOND as f64);
                    }
                    s.position_at = Some(rune_core::time::now());
                }
                wake_owner(weak, self.kind);
            }
            BusEvent::Other => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_worker(
    api: GstApi,
    ch: Arc<WorkerChannel>,
    weak: Weak<Shared>,
    source: ResolvedSource,
    headers: Vec<(String, String)>,
    kind: Kind,
    init_muted: bool,
    init_volume: f32,
) {
    let pipe = match GstPipeline::build(api, &source, &headers, kind, false) {
        Ok(pipe) => pipe,
        Err(err) => {
            lock(&ch.state).error = Some(err);
            wake_owner(&weak, kind);
            return;
        }
    };

    pipe.playbin.set_bool_prop(c"mute", init_muted);
    pipe.playbin.set_double_prop(c"volume", f64::from(init_volume.clamp(0.0, 1.0)));

    if pipe.playbin.set_state(GstState::Paused) == GstStateChange::Failure {
        let mut msg = "failed to start GStreamer pipeline".to_owned();
        while let Some(ev) = pipe.bus.pop() {
            if let BusEvent::Error(err) = ev {
                msg = err;
                break;
            }
        }
        lock(&ch.state).error = Some(msg);
        wake_owner(&weak, kind);
        return;
    }

    let mut run = WorkerRun {
        kind,
        ready: false,
        applied_gen: 0,
        applied_playing: false,
        applied_rate: 1.0,
        applied_muted: init_muted,
        applied_volume: init_volume,
        seeking: false,
        stream_has_audio: None,
        video_caps: None,
        fatal: false,
    };

    loop {
        while let Some(ev) = pipe.bus.pop() {
            run.handle_bus_event(ev, &pipe, &ch, &weak);
            if run.fatal {
                return;
            }
        }

        let (stop, cmd_gen, want_playing, want_rate, want_muted, want_volume, pending_seek) = {
            let mut s = lock(&ch.state);
            let seek = if run.ready { s.pending_seek.take() } else { None };
            (s.stop, s.cmd_gen, s.want_playing, s.want_rate, s.want_muted, s.want_volume, seek)
        };
        if stop {
            return;
        }

        if cmd_gen != run.applied_gen || pending_seek.is_some() {
            if want_muted != run.applied_muted {
                pipe.playbin.set_bool_prop(c"mute", want_muted);
                run.applied_muted = want_muted;
            }
            if (want_volume - run.applied_volume).abs() > 1e-4 {
                pipe.playbin.set_double_prop(c"volume", f64::from(want_volume.clamp(0.0, 1.0)));
                run.applied_volume = want_volume;
            }
            if run.ready {
                run.applied_gen = cmd_gen;
                if let Some(seek) = pending_seek {
                    let ok = pipe.playbin.seek(f64::from(seek.rate), secs_to_gst_ns(seek.at), seek.exact);
                    if ok {
                        run.applied_rate = seek.rate;
                        run.seeking = true;
                        let play_after = seek.restart || want_playing;
                        if play_after != run.applied_playing {
                            let target = if play_after { GstState::Playing } else { GstState::Paused };
                            let _ret = pipe.playbin.set_state(target);
                            run.applied_playing = play_after;
                        }
                    } else {
                        lock(&ch.state).seeking = false;
                        run.seeking = false;
                    }
                } else {
                    if want_playing != run.applied_playing {
                        let target = if want_playing { GstState::Playing } else { GstState::Paused };
                        let _ret = pipe.playbin.set_state(target);
                        run.applied_playing = want_playing;
                    }
                    if want_playing && (want_rate - run.applied_rate).abs() > 1e-4 {
                        let pos_ns = pipe.playbin.query_position_ns().unwrap_or(0);
                        if pipe.playbin.seek(f64::from(want_rate), pos_ns, true) {
                            run.applied_rate = want_rate;
                        }
                    }
                }
            }
        }

        if !run.ready {
            if let Some(ev) = pipe.bus.timed_pop(POLL_NS) {
                run.handle_bus_event(ev, &pipe, &ch, &weak);
                if run.fatal {
                    return;
                }
            }
            continue;
        }

        if kind == Kind::Video
            && (run.applied_playing || run.seeking)
            && let Some(sink) = &pipe.appsink
        {
            let sample = if run.applied_playing {
                sink.appsink_try_pull_sample(POLL_NS)
            } else {
                sink.appsink_try_pull_preroll(POLL_NS)
            };
            if let Some(sample) = sample {
                match sample.unpack() {
                    Ok((frame, caps, pts)) => {
                        let caps_changed = run.video_caps != Some(caps);
                        run.video_caps = Some(caps);
                        run.seeking = false;
                        let pos = pts.unwrap_or_else(|| {
                            pipe.playbin
                                .query_position_ns()
                                .map_or(0.0, |ns| (ns as f64) / (GST_SECOND as f64))
                        });
                        let new_meta = caps_changed.then(|| run.build_meta(&pipe));
                        {
                            let mut s = lock(&ch.state);
                            s.latest_frame = Some((frame, sanitize_time(pos)));
                            s.position = sanitize_time(pos);
                            s.position_at = Some(rune_core::time::now());
                            s.seeking = false;
                            if let Some(meta) = new_meta {
                                s.meta = Some(meta);
                            }
                        }
                        wake_owner(&weak, kind);
                    }
                    Err(err) => {
                        lock(&ch.state).error = Some(err);
                        wake_owner(&weak, kind);
                        return;
                    }
                }
            }
            continue;
        }

        if run.applied_playing
            && let Some(pos_ns) = pipe.playbin.query_position_ns()
        {
            let mut s = lock(&ch.state);
            s.position = (pos_ns as f64) / (GST_SECOND as f64);
            s.position_at = Some(rune_core::time::now());
        }

        let wait_dur = if run.applied_playing || run.seeking {
            Duration::from_millis(20)
        } else {
            Duration::from_millis(50)
        };
        let guard = lock(&ch.state);
        if !guard.stop && guard.cmd_gen == run.applied_gen {
            let (_guard, _timeout) =
                ch.cv.wait_timeout(guard, wait_dur).unwrap_or_else(|e| e.into_inner());
        }
    }
}