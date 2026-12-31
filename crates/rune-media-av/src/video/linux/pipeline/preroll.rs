//! Preroll reopen and watchdog helpers for the Linux GStreamer playback worker.

use super::super::super::phases::LOAD_PATIENCE;
use super::super::super::{Kind, Shared};
use super::super::abi::{GstApi, GstState};
use super::super::diagnostics::should_retry_without_dmabuf;
use super::super::ffi::BusEvent;
use super::super::lifecycle::{
    BUS_DRAIN_BATCH_LIMIT, MIN_STALL_WAIT, PREROLL_TIMEOUT_ERROR, PlaybinChoice, PrerollAction,
    PrerollWatch, can_retry_stalled_preroll, device_switch_preroll, drain_bus_bounded,
    is_buffering_percent, stall_threshold,
};
use super::super::state::{GST_SECOND, ResolvedSource, is_start_seek, sanitize_time, secs_to_gst_ns};
use super::worker::{WorkerRun, fail_worker, notify_failure};
use super::{GstPipeline, SeekCmd, WorkerChannel};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::Weak;

/// Propagates the worker's current buffering state into `Shared::ctl`, waking `set_waker` and
/// drawing windows when it changes. Call with no locks held.
pub(super) fn notify_buffering(weak: &Weak<Shared>, ch: &WorkerChannel) {
    let buffering = lock(&ch.state).is_buffering();
    let Some(shared) = weak.upgrade() else { return };
    let changed = lock(&shared.ctl).sync_buffering(buffering);
    if changed {
        shared.settle(true);
    }
}

/// Per-pipeline audio-track state owned by the Linux GStreamer worker thread.
#[derive(Default)]
pub(super) struct WorkerAudioTracks {
    streams: super::super::ffi::GstStreamInfo,
    has_collection: bool,
    legacy_published: bool,
    applied_gen: u64,
    active: Option<u64>,
}

impl super::WorkerHandle {
    /// Returns the latest `image-orientation` transform reported for the active video stream.
    pub(in crate::video::linux) fn orient(&self) -> crate::native_surface::Orient {
        lock(&self.channel.state).orient
    }

    /// Forwards the latest `Player::select_audio_track` request to the worker thread.
    pub(in crate::video::linux) fn sync_audio_track(&self, requested: Option<u64>, req_gen: u64) {
        let next = requested.map(|id| (id, req_gen));
        let mut s = lock(&self.channel.state);
        if s.want_audio_track == next {
            return;
        }
        s.want_audio_track = next;
        s.cmd_gen = s.cmd_gen.wrapping_add(1);
        self.channel.cv.notify_one();
    }
}

impl WorkerRun {
    /// Applies a parsed GStreamer `image-orientation` tag, updating the shared frame orientation
    /// and refreshing upright `Meta::size` once the pipeline is ready.
    pub(super) fn on_image_orientation(
        &mut self,
        orient: crate::native_surface::Orient,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if let Some(watch) = &mut self.preroll {
            watch.note_bus_activity(rune_core::time::now());
        }
        if self.kind != Kind::Video || self.video_orient == orient {
            return;
        }
        self.video_orient = orient;
        let meta = self.ready.then(|| self.build_meta(pipe));
        {
            let mut s = lock(&ch.state);
            s.orient = orient;
            if let Some(meta) = meta {
                s.meta = Some(meta);
            }
        }
        if meta.is_some() {
            super::worker::wake_owner(weak, self.kind);
        }
    }

    /// Records a `playbin3` `stream-collection` update, publishes selectable audio tracks, and
    /// re-applies any preserved track selection.
    pub(super) fn on_stream_collection(
        &mut self,
        streams: super::super::ffi::GstStreamInfo,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if !streams.video.is_empty() {
            crate::video::stream_info::publish_backend(weak, streams.video.clone());
        }
        if let Some(orient) = streams.video_orient {
            self.on_image_orientation(orient, pipe, ch, weak);
        }
        if self.video_only || pipe.paired.is_some() {
            return;
        }
        let tracks: Vec<_> = streams.audio.iter().map(|(info, _)| info.clone()).collect();
        let active = self
            .audio_tracks
            .active
            .filter(|&id| tracks.iter().any(|t| t.id == id))
            .or_else(|| tracks.iter().find(|t| t.is_default).map(|t| t.id))
            .or_else(|| tracks.first().map(|t| t.id));
        self.audio_tracks.streams = streams;
        self.audio_tracks.has_collection = true;
        self.audio_tracks.active = active;
        crate::video::audio_track::publish(weak, tracks, active);
        let want = lock(&ch.state).want_audio_track;
        if let Some((want_id, req_gen)) = want
            && Some(want_id) != active
        {
            self.audio_tracks.applied_gen = req_gen.wrapping_sub(1);
            self.sync_audio_track(pipe, ch, weak);
        }
    }

    /// Publishes legacy `playbin` `n-audio` tracks once preroll completes if no
    /// `stream-collection` message arrived.
    pub(super) fn publish_legacy_audio_tracks(
        &mut self,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if self.video_only
            || pipe.paired.is_some()
            || pipe.used_playbin3
            || self.audio_tracks.has_collection
            || self.audio_tracks.legacy_published
        {
            return;
        }
        self.audio_tracks.legacy_published = true;
        let (tracks, active) = super::super::ffi::legacy_playbin_tracks(pipe.playbin());
        if tracks.is_empty() {
            return;
        }
        self.audio_tracks.active = active;
        crate::video::audio_track::publish(weak, tracks, active);
        self.sync_audio_track(pipe, ch, weak);
    }

    /// Applies any pending `Player::select_audio_track` request on `pipe`.
    pub(super) fn sync_audio_track(
        &mut self,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if self.video_only || pipe.paired.is_some() {
            return;
        }
        let Some((id, req_gen)) = lock(&ch.state).want_audio_track else { return };
        if req_gen == self.audio_tracks.applied_gen {
            return;
        }
        self.audio_tracks.applied_gen = req_gen;
        let ok = if self.audio_tracks.has_collection {
            if let Some((_, audio_sid)) =
                self.audio_tracks.streams.audio.iter().find(|(t, _)| t.id == id)
            {
                let mut ids = Vec::with_capacity(2);
                if self.kind == Kind::Video
                    && let Some(vid) = self.audio_tracks.streams.video_id.as_deref()
                {
                    ids.push(vid);
                }
                ids.push(audio_sid.as_str());
                super::super::ffi::send_select_streams(pipe.playbin(), &ids)
            } else {
                false
            }
        } else if !pipe.used_playbin3
            && let Ok(idx) = i32::try_from(id)
            && pipe.playbin().has_property(c"current-audio")
        {
            pipe.playbin().set_int_prop(c"current-audio", idx);
            true
        } else {
            false
        };
        if ok {
            self.audio_tracks.active = Some(id);
        }
        crate::video::audio_track::publish_active(weak, self.audio_tracks.active);
    }
    /// Executes a flushing seek and returns whether GStreamer accepted it.
    pub(super) fn execute_seek(
        &mut self,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        seek: SeekCmd,
        want_playing: bool,
        allow_retry: bool,
    ) -> bool {
        self.eos = false;
        self.reset_stall(ch, false);
        let hold_zero = self.kind == Kind::Video && is_start_seek(seek.at, seek.restart);
        // Pause before a start-of-clip flushing seek while Playing so GStreamer prerolls the
        // exact post-flush `pts == 0` sample instead of advancing to frame 1/2 before redraw.
        if hold_zero && self.applied_playing {
            let _ret = pipe.playbin().set_state(GstState::Paused);
            self.applied_playing = false;
        }
        let ok = pipe.seek(f64::from(seek.rate), secs_to_gst_ns(seek.at), seek.exact);
        if ok {
            self.applied_rate = seek.rate;
            self.seeking = true;
            self.paused_since = None;
            self.unanswered_seek.arm(seek, allow_retry && self.kind == Kind::Video);
            if hold_zero {
                let mut s = lock(&ch.state);
                s.seeking = true;
                s.first_frame_hold.arm();
            } else {
                if !allow_retry {
                    lock(&ch.state).seeking = true;
                }
                let play_after = seek.restart || want_playing;
                if play_after != self.applied_playing {
                    let target = if play_after { GstState::Playing } else { GstState::Paused };
                    let _ret = pipe.playbin().set_state(target);
                    self.applied_playing = play_after;
                }
            }
        } else {
            let mut s = lock(&ch.state);
            s.seeking = false;
            s.first_frame_hold.clear();
            self.seeking = false;
            self.unanswered_seek.clear();
        }
        ok
    }

    /// Retries an unanswered video seek once unless a newer seek is already pending.
    pub(super) fn retry_seek(
        &mut self,
        pipe: &GstPipeline,
        ch: &WorkerChannel,
        seek: SeekCmd,
    ) -> bool {
        let (want_playing, superseded) = {
            let s = lock(&ch.state);
            (s.want_playing, s.pending_seek.is_some())
        };
        !superseded && self.execute_seek(pipe, ch, seek, want_playing, false)
    }
    pub(super) fn sync_audio_props(
        &mut self,
        pipe: &GstPipeline,
        want_muted: bool,
        want_volume: f32,
    ) {
        if self.video_only {
            return;
        }
        if want_muted != self.applied_muted {
            pipe.audio_control().set_bool_prop(c"mute", want_muted);
            self.applied_muted = want_muted;
        }
        if (want_volume - self.applied_volume).abs() > 1e-4 {
            pipe.audio_control().set_double_prop(c"volume", f64::from(want_volume.clamp(0.0, 1.0)));
            self.applied_volume = want_volume;
        }
    }

    pub(super) fn on_buffering_message(
        &mut self,
        percent: i32,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if let Some(watch) = &mut self.preroll {
            watch.note_bus_activity(rune_core::time::now());
        }
        let next = is_buffering_percent(percent);
        let changed = {
            let mut s = lock(&ch.state);
            if s.gst_buffering != next {
                s.gst_buffering = next;
                true
            } else {
                false
            }
        };
        if changed {
            notify_buffering(weak, ch);
        }
    }

    pub(super) fn reset_stall(&mut self, ch: &WorkerChannel, clear_gst: bool) {
        self.stall.reset();
        let mut s = lock(&ch.state);
        s.stalled = false;
        if clear_gst {
            s.gst_buffering = false;
        }
    }

    pub(super) fn note_sample_progress(
        &mut self,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
        now: Instant,
    ) {
        if self.stall.note_sample(now) {
            lock(&ch.state).stalled = false;
            notify_buffering(weak, ch);
        }
    }

    pub(super) fn poll_video_stall(
        &mut self,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
        frame_duration: Option<f64>,
        now: Instant,
    ) {
        if self.local_file || !self.applied_playing || self.seeking || self.eos {
            return;
        }
        if lock(&ch.state).latest_frame.is_some() {
            return;
        }
        let threshold = stall_threshold(frame_duration, self.applied_rate);
        if self.stall.poll_idle(now, threshold) {
            lock(&ch.state).stalled = true;
            notify_buffering(weak, ch);
        }
    }

    pub(super) fn note_audio_position(
        &mut self,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
        pos: f64,
        now: Instant,
    ) {
        if self.local_file || !self.applied_playing || self.seeking || self.eos {
            return;
        }
        if self.stall.note_position(pos, now, MIN_STALL_WAIT) {
            lock(&ch.state).stalled = self.stall.is_stalled();
            notify_buffering(weak, ch);
        }
    }

    pub(super) fn is_prerolling(&self) -> bool {
        !self.ready || self.prerolling_unpark || self.awaiting_cpu_replacement
    }

    pub(super) fn preroll_expired(&self, now: Instant) -> bool {
        self.is_prerolling() && self.preroll.as_ref().is_some_and(|w| w.is_past_deadline(now))
    }

    fn should_yield_bus_drain(&self, ch: &WorkerChannel, now: Instant) -> bool {
        lock(&ch.state).stop || self.preroll_expired(now)
    }

    /// Handles a GStreamer bus error, scheduling a single system-memory rebuild when a dmabuf
    /// video pipeline fails with `not-negotiated` instead of failing playback immediately.
    pub(super) fn on_bus_error(
        &mut self,
        msg: String,
        not_negotiated: bool,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        if should_retry_without_dmabuf(
            self.kind,
            self.dmabuf_disabled,
            self.is_live_stream,
            not_negotiated,
            &msg,
        ) {
            self.dmabuf_disabled = true;
            self.retry_without_dmabuf = true;
            self.awaiting_cpu_replacement = false;
            self.unanswered_seek.clear();
            return;
        }
        {
            let mut s = lock(&ch.state);
            s.error = Some(msg.clone());
            (s.seeking, s.reopening, s.gst_buffering, s.stalled) = (false, false, false, false);
        }
        self.awaiting_cpu_replacement = false;
        self.unanswered_seek.clear();
        self.fatal = true;
        notify_failure(weak, self.kind, msg);
    }

    /// Drains up to [`BUS_DRAIN_BATCH_LIMIT`] bus events on the live worker, stopping early on
    /// shutdown, an elapsed preroll deadline, a scheduled dmabuf-fallback reopen, or a fatal
    /// error. Returns `true` if fatal.
    pub(super) fn drain_worker_bus(
        &mut self,
        pipe: &mut GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) -> bool {
        let mut ctx = (self, pipe);
        drain_bus_bounded(
            &mut ctx,
            BUS_DRAIN_BATCH_LIMIT,
            |c| c.1.bus().pop(),
            |c| c.0.should_yield_bus_drain(ch, rune_core::time::now()),
            |c, ev| {
                c.0.handle_bus_event(ev, c.1, ch, weak);
                (c.0.fatal || c.0.retry_without_dmabuf).then_some(c.0.fatal)
            },
        )
        .unwrap_or(false)
    }

    /// Bounded bus drain during post-downgrade CPU frame replacement so a busy bus cannot starve
    /// `stop` or the preroll deadline.
    pub(super) fn drain_replacement_bus(
        &mut self,
        pipe: &mut GstPipeline,
        ch: &WorkerChannel,
    ) -> Option<Result<(), String>> {
        let mut ctx = (self, pipe);
        drain_bus_bounded(
            &mut ctx,
            BUS_DRAIN_BATCH_LIMIT,
            |c| c.1.bus().pop(),
            |c| c.0.should_yield_bus_drain(ch, rune_core::time::now()),
            |c, ev| match ev {
                BusEvent::Error { message, .. } => Some(Err(message)),
                BusEvent::Eos => {
                    c.0.eos = true;
                    Some(Ok(()))
                }
                BusEvent::ImageOrientation(orient) => {
                    if c.0.kind == Kind::Video {
                        c.0.video_orient = orient;
                        lock(&ch.state).orient = orient;
                    }
                    None
                }
                _ => None,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn reopen_pipeline(
        &mut self,
        api: GstApi,
        resolved: &ResolvedSource,
        headers: &[(String, String)],
        ch: &WorkerChannel,
        want_muted: bool,
        want_volume: f32,
        want_rate: f32,
        output_device: Option<String>,
        pending_seek: Option<SeekCmd>,
        playbin_choice: PlaybinChoice,
        fresh_preroll_at: Option<Instant>,
    ) -> Result<GstPipeline, String> {
        let fresh = super::paired::start_live_or_paired(
            api, resolved, headers, self.audio.as_ref(), self.kind, self.video_only, want_muted,
            want_volume, !self.dmabuf_disabled, output_device.as_deref(), playbin_choice,
        )?;
        self.applied_muted = want_muted;
        self.applied_volume = want_volume;
        self.applied_output_device = output_device;
        self.applied_playing = false;
        self.applied_rate = 1.0;
        self.seeking = false;
        self.unanswered_seek.clear();
        self.retry_without_dmabuf = false;
        self.awaiting_cpu_replacement = false;
        self.eos = false;
        self.paused_since = None;
        self.stream_has_audio = None;
        self.audio_tracks = WorkerAudioTracks::default();
        self.has_audio = !self.video_only;
        self.prerolling_unpark = self.ready;
        self.stall.reset();
        if let Some(started) = fresh_preroll_at {
            let retry = can_retry_stalled_preroll(self.local_seekable, fresh.used_playbin3);
            self.preroll = Some(PrerollWatch::start(started, LOAD_PATIENCE, retry));
        } else if !fresh.used_playbin3
            && let Some(watch) = &mut self.preroll
        {
            watch.disarm_retry();
        }
        self.unpark_seek = self.ready.then(|| {
            pending_seek.or_else(|| self.unpark_seek.take()).or_else(|| {
                (self.parked_position > 0.001 || (want_rate - 1.0).abs() > 1e-4).then(|| SeekCmd {
                    at: self.parked_position, exact: true, rate: want_rate.max(0.01), restart: false,
                })
            })
        }).flatten();
        let mut s = lock(&ch.state);
        s.reopening = self.ready;
        s.gst_buffering = false;
        s.stalled = false;
        s.undrawn_paused = false;
        s.undrawn_suppressed = false;
        if self.ready && self.kind == Kind::Video
            && self.unpark_seek.as_ref().is_none_or(|sk| is_start_seek(sk.at, sk.restart))
        {
            s.first_frame_hold.arm();
        }
        Ok(fresh)
    }

    /// Tears down a pipeline that failed with `not-negotiated` while dmabuf caps were enabled and
    /// rebuilds it once with system-memory `appsink` caps (`self.dmabuf_disabled` is already
    /// `true`). Returns `true` to keep the worker loop running, or `false` to exit.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn reopen_without_dmabuf(
        &mut self,
        pipe: &mut Option<GstPipeline>,
        api: GstApi,
        resolved: &ResolvedSource,
        headers: &[(String, String)],
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
        want_muted: bool,
        want_volume: f32,
        want_rate: f32,
        pending_seek: Option<SeekCmd>,
        now: Instant,
    ) -> bool {
        self.retry_without_dmabuf = false;
        if lock(&ch.state).stop {
            return false;
        }
        let Some(mut old) = pipe.take() else {
            return true;
        };
        if self.ready && !self.prerolling_unpark && pending_seek.is_none() {
            self.parked_position = old.playbin().query_position_ns().map_or_else(
                || sanitize_time(lock(&ch.state).position),
                |ns| sanitize_time((ns as f64) / (GST_SECOND as f64)),
            );
        }
        old.teardown(true);
        let (choice, fresh_at) =
            device_switch_preroll(self.is_prerolling(), self.preroll.as_ref(), now);
        let dev = self.applied_output_device.clone();
        match self.reopen_pipeline(
            api, resolved, headers, ch, want_muted, want_volume, want_rate, dev,
            pending_seek, choice, fresh_at,
        ) {
            Ok(fresh) => {
                *pipe = Some(fresh);
                true
            }
            Err(err) => {
                fail_worker(ch, weak, self.kind, err);
                false
            }
        }
    }

    /// Evaluates the active preroll watchdog and performs either a single `playbin` rebuild (for
    /// stalled local, seekable `playbin3` pipelines) or a timeout failure.
    ///
    /// Returns `true` to keep the worker loop running, or `false` to exit the worker loop.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn poll_preroll_watchdog(
        &mut self,
        pipe: &mut Option<GstPipeline>,
        api: GstApi,
        resolved: &ResolvedSource,
        headers: &[(String, String)],
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
        want_muted: bool,
        want_volume: f32,
        want_rate: f32,
    ) -> bool {
        if self.retry_without_dmabuf {
            return self.reopen_without_dmabuf(
                pipe, api, resolved, headers, ch, weak, want_muted, want_volume, want_rate, None,
                rune_core::time::now(),
            );
        }
        if !self.is_prerolling() {
            return true;
        }
        if let Some(err) = pipe.as_ref().and_then(|p| p.paired.as_ref()).and_then(|p| p.missing_track_error()) {
            fail_worker(ch, weak, self.kind, err.to_owned());
            return false;
        }
        let Some(action) = self.preroll.as_mut().map(|w| w.poll(rune_core::time::now())) else {
            return true;
        };
        match action {
            PrerollAction::Wait => true,
            PrerollAction::RetryWithPlaybin => {
                if lock(&ch.state).stop {
                    return false;
                }
                if let Some(mut old) = pipe.take() {
                    old.teardown(true);
                }
                let dev = self.applied_output_device.clone();
                match self.reopen_pipeline(
                    api, resolved, headers, ch, want_muted, want_volume, want_rate, dev, None,
                    PlaybinChoice::PreferPlaybin, None,
                ) {
                    Ok(fresh) => {
                        *pipe = Some(fresh);
                        true
                    }
                    Err(err) => {
                        fail_worker(ch, weak, self.kind, err);
                        false
                    }
                }
            }
            PrerollAction::TimedOut => {
                fail_worker(ch, weak, self.kind, PREROLL_TIMEOUT_ERROR.into());
                false
            }
        }
    }
}
