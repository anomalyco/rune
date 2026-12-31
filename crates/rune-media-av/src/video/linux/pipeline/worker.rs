//! Background GStreamer playback worker loop: bus handling, idle 3 s park-to-`Null`,
//! undrawn suppression, and `pts == 0` first-frame preservation.

use super::super::super::phases::LOAD_PATIENCE;
use super::super::super::{Kind, MediaSource, Meta, Shared};
use super::super::abi::{GstState, gst_api};
use super::super::caps::NegotiatedCaps;
use super::super::ffi::{BusEvent, SampleUnpack};
use super::super::lifecycle::{
    PREROLL_TIMEOUT_ERROR, PlaybinChoice, PrerollPullOutcome, PrerollWatch, ReplacementPullQueue,
    SeekRetry, StallWatch, can_retry_stalled_preroll, device_switch_preroll,
    is_local_file_media_source,
    is_local_seekable_source, pull_preroll_with_downgrade, replacement_pull_queue,
    should_await_replacement_on_live_downgrade,
};
use super::super::state::{
    FirstFrameHold, GST_SECOND, UNDRAWN_PAUSE, WorkerDrive, WorkerDriveInput,
    decide_worker_drive,
    normalize_duration_ns, resolve_source_for_open, sanitize_time, secs_to_gst_ns,
    should_drop_queued_frame_on_pause, should_finish_preroll_on_async_done,
    should_keep_live_video_frame, should_wake_on_video_frame,
};
use super::{GstPipeline, POLL_NS, SeekCmd, WorkerChannel};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::{Arc, Weak};
use std::time::Duration;

pub(super) fn wake_owner(weak: &Weak<Shared>, kind: Kind) {
    let Some(shared) = weak.upgrade() else { return };
    match kind {
        Kind::Video => shared.wake_windows(),
        Kind::Audio => super::super::drive(&shared),
    }
}

pub(super) fn notify_failure(weak: &Weak<Shared>, kind: Kind, err: String) {
    let Some(shared) = weak.upgrade() else { return };
    lock(&shared.ctl).fail(err);
    if kind == Kind::Audio && lock(&shared.native).worker.is_some() {
        super::super::drive(&shared);
    } else {
        shared.settle(true);
    }
}

pub(super) fn fail_worker(ch: &WorkerChannel, weak: &Weak<Shared>, kind: Kind, err: String) {
    lock(&ch.state).error = Some(err.clone());
    notify_failure(weak, kind, err);
}

pub(super) struct WorkerRun {
    pub(super) kind: Kind,
    pub(super) video_only: bool,
    pub(super) ready: bool,
    applied_gen: u64,
    pub(super) applied_playing: bool,
    pub(super) applied_rate: f32,
    pub(super) applied_muted: bool,
    pub(super) applied_volume: f32,
    pub(super) applied_output_device: Option<String>,
    pub(super) seeking: bool,
    pub(super) unanswered_seek: SeekRetry<SeekCmd>,
    pub(super) eos: bool,
    pub(super) prerolling_unpark: bool,
    pub(super) unpark_seek: Option<SeekCmd>,
    pub(super) parked_position: f64,
    pub(super) paused_since: Option<Instant>,
    pub(super) has_audio: bool,
    pub(super) stream_has_audio: Option<bool>,
    pub(super) audio_tracks: super::preroll::WorkerAudioTracks,
    video_caps: Option<NegotiatedCaps>,
    pub(super) video_orient: crate::native_surface::Orient,
    pub(super) dmabuf_disabled: bool,
    pub(super) retry_without_dmabuf: bool,
    pub(super) is_live_stream: bool,
    pub(super) awaiting_cpu_replacement: bool,
    pub(super) local_seekable: bool,
    pub(super) local_file: bool,
    pub(super) stall: StallWatch,
    pub(super) preroll: Option<PrerollWatch>,
    pub(super) audio: Option<super::paired::ResolvedAudio>,
    pub(super) fatal: bool,
}

impl WorkerRun {
    pub(super) fn build_meta(&self, pipe: &GstPipeline) -> Meta {
        let duration = normalize_duration_ns(pipe.query_duration_ns());
        let sound = !self.video_only && pipe.detect_has_audio(self.kind, self.stream_has_audio);
        match self.kind {
            Kind::Video => {
                let (size, frame) = self.video_caps.map_or((None, None), |c| {
                    (Some(super::super::orient::upright_size(c.width, c.height, self.video_orient)), c.frame_duration)
                });
                Meta { duration, size, frame, sound }
            }
            Kind::Audio => Meta { duration, size: None, frame: None, sound: true },
        }
    }

    pub(super) fn handle_bus_event(
        &mut self,
        ev: BusEvent,
        pipe: &mut GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        match ev {
            BusEvent::Error { message, not_negotiated } => {
                self.on_bus_error(message, not_negotiated, ch, weak);
            }
            BusEvent::Eos => {
                if let Some(seek) = self.unanswered_seek.take_on_eos()
                    && self.retry_seek(pipe, ch, seek)
                {
                    return;
                }
                {
                    let mut s = lock(&ch.state);
                    s.eos = true;
                    (s.seeking, s.reopening, s.gst_buffering, s.stalled) = (false, false, false, false);
                    if let Some(pos_ns) = pipe.playbin().query_position_ns() {
                        let pos = sanitize_time((pos_ns as f64) / (GST_SECOND as f64));
                        s.position = pos;
                        self.parked_position = pos;
                    }
                    s.position_at = None;
                }
                self.awaiting_cpu_replacement = false;
                self.seeking = false;
                self.eos = true;
                self.stall.reset();
                wake_owner(weak, self.kind);
            }
            BusEvent::Buffering { percent } => self.on_buffering_message(percent, ch, weak),
            BusEvent::ImageOrientation(o) => self.on_image_orientation(o, pipe, ch, weak),
            BusEvent::StreamCollection { has_audio, streams } => {
                self.on_stream_collection(streams, pipe, ch, weak);
                if let Some(watch) = &mut self.preroll {
                    watch.note_bus_activity(rune_core::time::now());
                }
                self.stream_has_audio = Some(has_audio);
                self.has_audio =
                    !self.video_only && pipe.detect_has_audio(self.kind, self.stream_has_audio);
                if self.ready {
                    let meta = self.build_meta(pipe);
                    lock(&ch.state).meta = Some(meta);
                }
            }
            BusEvent::DurationChanged => {
                if let Some(watch) = &mut self.preroll {
                    watch.note_bus_activity(rune_core::time::now());
                }
                if self.ready {
                    let meta = self.build_meta(pipe);
                    lock(&ch.state).meta = Some(meta);
                    wake_owner(weak, self.kind);
                }
            }
            BusEvent::AsyncDone => {
                let expect_preroll = should_finish_preroll_on_async_done(
                    self.ready, self.prerolling_unpark, self.seeking, self.awaiting_cpu_replacement,
                );
                self.has_audio =
                    !self.video_only && pipe.detect_has_audio(self.kind, self.stream_has_audio);
                if self.prerolling_unpark {
                    self.prerolling_unpark = false;
                    let want_playing = {
                        let mut s = lock(&ch.state);
                        (s.parked, s.reopening) = (false, false);
                        s.want_playing
                    };
                    if let Some(seek) = self.unpark_seek.take()
                        && (seek.at > 0.001 || (seek.rate - 1.0).abs() > 1e-4)
                    {
                        self.preroll = None;
                        if let Some(sink) = &pipe.appsink {
                            let _ = sink.appsink_try_pull_preroll(0);
                        }
                        let _ok = self.execute_seek(pipe, ch, seek, want_playing, true);
                        return;
                    }
                }
                if let Some(watch) = &mut self.preroll {
                    watch.disarm_retry();
                }
                if expect_preroll { self.try_finish_preroll(pipe, ch, weak); }
            }
            BusEvent::Other => {
                if let Some(watch) = &mut self.preroll {
                    watch.note_bus_activity(rune_core::time::now());
                }
            }
        }
    }

    fn downgrade_and_reseek(&mut self, pipe: &mut GstPipeline, pos_ns: i64) -> Result<(), String> {
        pipe.downgrade_dmabuf();
        self.dmabuf_disabled = true;
        if !self.applied_playing
            && !pipe.seek(f64::from(self.applied_rate), pos_ns, true)
        {
            return Err("GStreamer failed to renegotiate system-memory video frame".into());
        }
        Ok(())
    }

    fn try_finish_preroll(
        &mut self,
        pipe: &mut GstPipeline,
        ch: &WorkerChannel,
        weak: &Weak<Shared>,
    ) {
        let now = rune_core::time::now();
        let mut preroll_frame = None;
        if self.kind == Kind::Video {
            let reneg_pos_ns = pipe
                .playbin()
                .query_position_ns()
                .unwrap_or_else(|| secs_to_gst_ns(self.parked_position));
            let mut awaiting = self.awaiting_cpu_replacement;
            let outcome = {
                let mut pctx = (&mut *self, &mut *pipe, reneg_pos_ns);
                pull_preroll_with_downgrade(
                    &mut pctx,
                    &mut awaiting,
                    |c, downgraded| {
                        let t = if downgraded { POLL_NS } else { 0 };
                        c.1.appsink.as_ref().and_then(|s| match replacement_pull_queue(c.0.applied_playing) {
                            ReplacementPullQueue::Sample => s.appsink_try_pull_sample(t),
                            ReplacementPullQueue::Preroll => s.appsink_try_pull_preroll(t),
                        })
                    },
                    |c, sample| match sample.unpack_frame(&c.1.import_formats, &c.1.dmabuf_lifecycle, &c.1.plane_pool, c.1.last_exact_seek())? {
                        SampleUnpack::Frame { frame, caps, pts } => Ok(Some((frame, caps, pts))),
                        SampleUnpack::DowngradeDmabufAndSkip => Ok(None),
                    },
                    |c| c.0.downgrade_and_reseek(c.1, c.2),
                    |c, downgraded| downgraded.then(|| c.0.drain_replacement_bus(c.1, ch)).flatten(),
                )
            };
            self.awaiting_cpu_replacement = awaiting;
            match outcome {
                PrerollPullOutcome::Ready((frame, caps, pts)) => {
                    self.unanswered_seek.clear();
                    self.video_caps = Some(caps);
                    let p = pts.unwrap_or_else(|| {
                        pipe.playbin()
                            .query_position_ns()
                            .map_or(0.0, |ns| (ns as f64) / (GST_SECOND as f64))
                    });
                    preroll_frame = Some((frame, sanitize_time(p)));
                }
                PrerollPullOutcome::AwaitingRenegotiation => return,
                PrerollPullOutcome::Empty => {
                    if let Some(seek) = self.unanswered_seek.take_on_empty_preroll(self.applied_playing)
                        && self.retry_seek(pipe, ch, seek)
                    {
                        return;
                    }
                }
                PrerollPullOutcome::Error(err) => {
                    self.unanswered_seek.clear();
                    self.fatal = true;
                    fail_worker(ch, weak, self.kind, err);
                    return;
                }
            }
        }
        self.ready = true;
        self.seeking = false;
        self.preroll = None;
        self.stall.reset();
        if !self.applied_playing {
            self.paused_since = Some(now);
        }
        let meta = self.build_meta(pipe);
        let pos_ns = pipe.playbin().query_position_ns();
        {
            let mut s = lock(&ch.state);
            let was_ready = s.ready;
            (s.ready, s.parked, s.reopening, s.seeking, s.stalled) = (true, false, false, false, false);
            s.meta = Some(meta);
            if !was_ready {
                s.last_pulled_at = now;
            }
            if let Some((frame, pts)) = preroll_frame {
                s.latest_frame = Some((frame, pts));
                s.parked_undrawn = false;
                s.position = pts;
                self.parked_position = pts;
                if self.kind == Kind::Video && s.first_frame_hold.on_frame_queued(now) {
                    s.position_at = None;
                } else {
                    s.position_at = Some(now);
                }
            } else if let Some(ns) = pos_ns {
                let pos = sanitize_time((ns as f64) / (GST_SECOND as f64));
                s.position = pos;
                self.parked_position = pos;
                if !s.first_frame_hold.is_holding() {
                    s.position_at = Some(now);
                }
            }
        }
        self.publish_legacy_audio_tracks(pipe, ch, weak);
        super::preroll::notify_buffering(weak, ch);
        wake_owner(weak, self.kind);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run_worker(
    ch: Arc<WorkerChannel>,
    weak: Weak<Shared>,
    source: MediaSource, headers: Vec<(String, String)>, audio: Option<crate::video::TrackSource>, kind: Kind,
    video_only: bool,
    init_muted: bool, init_volume: f32, init_output_device: Option<String>,
) {
    let resolved = match resolve_source_for_open(&source, &headers) {
        Ok(resolved) => resolved,
        Err(err) => {
            fail_worker(&ch, &weak, kind, err);
            return;
        }
    };
    let resolved_audio = match super::paired::resolve_audio(audio.as_ref()) {
        Ok(a) => a,
        Err(err) => { fail_worker(&ch, &weak, kind, err); return; }
    };
    let local_seekable = is_local_seekable_source(&resolved) && resolved_audio.as_ref().is_none_or(|(a, _)| is_local_seekable_source(a));
    let is_live_stream = source.is_live();
    let api = match gst_api() {
        Ok(api) => api,
        Err(err) => {
            fail_worker(&ch, &weak, kind, err);
            return;
        }
    };
    let mut pipe = match super::paired::start_live_or_paired(
        api, &resolved, &headers, resolved_audio.as_ref(), kind, video_only, init_muted,
        init_volume, true, init_output_device.as_deref(), PlaybinChoice::Default,
    ) {
        Ok(pipe) => Some(pipe),
        Err(err) => {
            fail_worker(&ch, &weak, kind, err);
            return;
        }
    };

    crate::video::chapters::publish_source(&weak, &source);
    crate::video::stream_info::publish_source(&weak, &source);
    let mut run = WorkerRun {
        kind,
        video_only,
        ready: false,
        applied_gen: 0,
        applied_playing: false,
        applied_rate: 1.0,
        applied_muted: init_muted,
        applied_volume: init_volume,
        applied_output_device: init_output_device,
        seeking: false,
        unanswered_seek: SeekRetry::Idle,
        eos: false,
        prerolling_unpark: false,
        unpark_seek: None,
        parked_position: 0.0,
        paused_since: None,
        has_audio: !video_only,
        stream_has_audio: None,
        audio_tracks: Default::default(),
        video_caps: None,
        video_orient: crate::native_surface::Orient::UP,
        dmabuf_disabled: pipe.as_ref().is_some_and(|p| p.dmabuf_disabled),
        retry_without_dmabuf: false,
        is_live_stream,
        awaiting_cpu_replacement: false,
        local_seekable,
        local_file: is_local_file_media_source(&source),
        stall: StallWatch::default(),
        preroll: Some(PrerollWatch::start(
            rune_core::time::now(),
            LOAD_PATIENCE,
            can_retry_stalled_preroll(
                local_seekable,
                pipe.as_ref().is_some_and(|p| p.used_playbin3),
            ),
        )),
        audio: resolved_audio,
        fatal: false,
    };

    'worker: loop {
        if let Some(p) = pipe.as_mut() {
            if p.sync_dmabuf_downgrade() {
                run.dmabuf_disabled = true;
            }
            if run.drain_worker_bus(p, &ch, &weak) {
                break 'worker;
            }
        }

        let now = rune_core::time::now();
        let (stop, cmd_gen, want_playing, want_rate, want_muted, want_volume, pending_seek, last_pulled_at, hold_state, changed_device) = {
            let mut s = lock(&ch.state);
            let can_seek = run.ready && !run.prerolling_unpark && !run.awaiting_cpu_replacement;
            let seek = if can_seek { s.pending_seek.take() } else { None };
            let hold = if kind == Kind::Video {
                let has_latest = s.latest_frame.is_some();
                s.first_frame_hold.poll(has_latest, now)
            } else {
                FirstFrameHold::Inactive
            };
            let dev = (!video_only && s.want_output_device != run.applied_output_device)
                .then(|| s.want_output_device.clone());
            (s.stop, s.cmd_gen, s.want_playing, s.want_rate, s.want_muted, s.want_volume, seek, s.last_pulled_at, hold, dev)
        };
        if stop { break 'worker; }
        if run.preroll_expired(now) {
            fail_worker(&ch, &weak, kind, PREROLL_TIMEOUT_ERROR.into());
            break 'worker;
        }
        if let Some(next_device) = changed_device {
            if let Some(mut old) = pipe.take() {
                if run.ready && !run.prerolling_unpark && pending_seek.is_none() {
                    run.parked_position = old.playbin().query_position_ns().map_or_else(
                        || sanitize_time(lock(&ch.state).position),
                        |ns| sanitize_time((ns as f64) / (GST_SECOND as f64)),
                    );
                }
                old.teardown(true);
                run.applied_gen = cmd_gen;
                if run.ready && run.eos && !want_playing && pending_seek.is_none() {
                    run.applied_output_device = next_device;
                    run.applied_playing = false;
                    run.preroll = None;
                    let mut s = lock(&ch.state);
                    (s.parked, s.position, s.position_at) = (true, run.parked_position, None);
                    continue;
                }
                let (choice, fresh_at) =
                    device_switch_preroll(run.is_prerolling(), run.preroll.as_ref(), now);
                match run.reopen_pipeline(
                    api, &resolved, &headers, &ch, want_muted, want_volume, want_rate, next_device,
                    pending_seek, choice, fresh_at,
                ) {
                    Ok(fresh) => { pipe = Some(fresh); continue; }
                    Err(err) => { fail_worker(&ch, &weak, kind, err); break 'worker; }
                }
            }
            run.applied_output_device = next_device;
        }
        if run.retry_without_dmabuf {
            if !run.reopen_without_dmabuf(&mut pipe, api, &resolved, &headers, &ch, &weak, want_muted, want_volume, want_rate, pending_seek, now) {
                break 'worker;
            }
            continue;
        }

        if run.is_prerolling() {
            if let Some(p) = pipe.as_mut() {
                run.sync_audio_props(p, want_muted, want_volume);
                if run.awaiting_cpu_replacement {
                    run.try_finish_preroll(p, &ch, &weak);
                    if run.fatal { break 'worker; }
                }
                if run.is_prerolling()
                    && !run.preroll_expired(rune_core::time::now())
                    && let Some(ev) = p.bus().timed_pop(POLL_NS)
                {
                    run.handle_bus_event(ev, p, &ch, &weak);
                    if run.fatal { break 'worker; }
                }
            }
            if !run.poll_preroll_watchdog(
                &mut pipe, api, &resolved, &headers, &ch, &weak,
                want_muted, want_volume, want_rate,
            ) {
                break 'worker;
            }
            continue;
        }

        if let FirstFrameHold::Hold(remaining) = hold_state
            && want_playing
            && pending_seek.is_none()
        {
            if let Some(p) = &pipe {
                run.sync_audio_props(p, want_muted, want_volume);
            }
            run.applied_gen = cmd_gen;
            let guard = lock(&ch.state);
            if !guard.stop
                && guard.first_frame_hold.is_awaiting_present(guard.latest_frame.is_some())
                && guard.pending_seek.is_none()
                && guard.cmd_gen == run.applied_gen
            {
                let (_guard, _) =
                    ch.cv.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
            }
            continue;
        }

        let drive = decide_worker_drive(WorkerDriveInput {
            kind,
            want_playing,
            has_pending_seek: pending_seek.is_some(),
            seeking: run.seeking,
            eos: run.eos,
            want_muted,
            has_audio: run.has_audio,
            is_parked: pipe.is_none(),
            applied_playing: run.applied_playing,
            paused_since: (!is_live_stream).then_some(run.paused_since).flatten(),
            last_pulled_at,
            now,
        });

        match drive {
            WorkerDrive::WaitParkedForever => {
                run.applied_gen = cmd_gen;
                run.applied_muted = want_muted;
                run.applied_volume = want_volume;
                let mut guard = lock(&ch.state);
                if kind == Kind::Video && guard.want_playing && !guard.eos {
                    if now.saturating_duration_since(guard.last_pulled_at) <= UNDRAWN_PAUSE {
                        guard.undrawn_paused = false;
                        guard.undrawn_suppressed = false;
                        continue;
                    }
                    guard.undrawn_paused = true;
                    guard.undrawn_suppressed = true;
                }
                while !guard.stop
                    && guard.cmd_gen == run.applied_gen
                    && guard.pending_seek.is_none()
                {
                    guard = ch.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                }
                continue;
            }
            WorkerDrive::Unpark => {
                run.applied_gen = cmd_gen;
                let dev = run.applied_output_device.clone();
                match run.reopen_pipeline(
                    api, &resolved, &headers, &ch, want_muted, want_volume, want_rate, dev,
                    pending_seek, PlaybinChoice::Default, Some(now),
                ) {
                    Ok(fresh) => { pipe = Some(fresh); continue; }
                    Err(err) => { fail_worker(&ch, &weak, kind, err); break 'worker; }
                }
            }
            WorkerDrive::ParkToNull => {
                run.applied_gen = cmd_gen;
                let stale = {
                    let mut s = lock(&ch.state);
                    s.first_frame_hold.clear();
                    let frame = s.latest_frame.take();
                    s.parked_undrawn = frame.is_some();
                    frame
                };
                drop(stale);
                if let Some(mut p) = pipe.take() {
                    if let Some(pos_ns) = p.playbin().query_position_ns() {
                        run.parked_position = sanitize_time((pos_ns as f64) / (GST_SECOND as f64));
                    } else {
                        run.parked_position = sanitize_time(lock(&ch.state).position);
                    }
                    p.teardown(true);
                }
                run.applied_playing = false;
                run.seeking = false;
                run.unanswered_seek.clear();
                run.awaiting_cpu_replacement = false;
                run.preroll = None;
                run.stall.reset();
                {
                    let mut s = lock(&ch.state);
                    (s.parked, s.reopening, s.gst_buffering, s.stalled) = (true, false, false, false);
                    s.position = run.parked_position;
                    s.position_at = None;
                    if s.want_playing && !s.eos {
                        s.undrawn_paused = true;
                        s.undrawn_suppressed = true;
                    }
                }
                continue;
            }
            WorkerDrive::PausePipeline { undrawn } => {
                run.applied_gen = cmd_gen;
                if let Some(p) = &pipe {
                    if let Some(pos_ns) = p.playbin().query_position_ns() {
                        run.parked_position = sanitize_time((pos_ns as f64) / (GST_SECOND as f64));
                    }
                    let _ret = p.playbin().set_state(GstState::Paused);
                }
                run.applied_playing = false;
                run.paused_since = Some(now);
                run.reset_stall(&ch, false);
                let stale = {
                    let mut s = lock(&ch.state);
                    s.position = run.parked_position;
                    s.position_at = None;
                    s.undrawn_paused = undrawn;
                    s.undrawn_suppressed = undrawn;
                    if !undrawn && should_drop_queued_frame_on_pause(s.seeking, s.pending_seek.is_some(), s.first_frame_hold.is_holding(), s.eos) { s.latest_frame.take() } else { None }
                };
                drop(stale);
                continue;
            }
            WorkerDrive::WaitBeforePark { remaining, undrawn } => {
                if let Some(p) = &pipe {
                    run.sync_audio_props(p, want_muted, want_volume);
                    run.sync_audio_track(p, &ch, &weak);
                }
                run.applied_gen = cmd_gen;
                if run.paused_since.is_none() {
                    run.paused_since = Some(now);
                }
                let mut guard = lock(&ch.state);
                if undrawn && guard.want_playing && !guard.eos {
                    // Re-check under the lock so a `pull()` racing with wait entry never stalls.
                    if now.saturating_duration_since(guard.last_pulled_at) <= UNDRAWN_PAUSE {
                        guard.undrawn_paused = false;
                        guard.undrawn_suppressed = false;
                        continue;
                    }
                    guard.undrawn_paused = true;
                    guard.undrawn_suppressed = true;
                }
                if !guard.stop && guard.cmd_gen == run.applied_gen && guard.pending_seek.is_none() {
                    let (_guard, _) =
                        ch.cv.wait_timeout(guard, remaining).unwrap_or_else(|e| e.into_inner());
                }
                continue;
            }
            WorkerDrive::PlayUnpack | WorkerDrive::PlayDropVideo | WorkerDrive::PlayAudio => {}
        }

        let Some(p) = pipe.as_mut() else { continue };
        if p.sync_dmabuf_downgrade() {
            run.dmabuf_disabled = true;
        }
        if cmd_gen != run.applied_gen
            || pending_seek.is_some()
            || (want_playing && !run.applied_playing)
        {
            run.sync_audio_props(p, want_muted, want_volume);
            run.sync_audio_track(p, &ch, &weak);
            run.applied_gen = cmd_gen;
            if let Some(seek) = pending_seek {
                let _ok = run.execute_seek(p, &ch, seek, want_playing, true);
            } else {
                if want_playing != run.applied_playing {
                    let target = if want_playing { GstState::Playing } else { GstState::Paused };
                    let _ret = p.playbin().set_state(target);
                    run.applied_playing = want_playing;
                    if want_playing {
                        run.paused_since = None;
                        run.stall.reset();
                        let mut s = lock(&ch.state);
                        s.undrawn_paused = false;
                        if drive != WorkerDrive::PlayDropVideo {
                            s.undrawn_suppressed = false;
                        }
                    } else {
                        run.paused_since = Some(now);
                    }
                }
                if want_playing && (want_rate - run.applied_rate).abs() > 1e-4 {
                    let pos_ns = p.playbin().query_position_ns().unwrap_or(0);
                    if p.seek(f64::from(want_rate), pos_ns, true) {
                        run.applied_rate = want_rate;
                    }
                }
            }
        }

        if drive == WorkerDrive::PlayDropVideo {
            {
                let mut s = lock(&ch.state);
                s.undrawn_suppressed = true;
                s.undrawn_paused = false;
            }
            if let Some(sink) = &p.appsink {
                // Pull and drop raw `GstSampleRef` without calling `sample.unpack()` so audio
                // keeps playing with zero buffer map / NVDEC download / memcpy / window wakes.
                let got = sink.appsink_try_pull_sample(POLL_NS).is_some();
                let t = rune_core::time::now();
                if got { run.unanswered_seek.clear(); run.note_sample_progress(&ch, &weak, t); } else { run.poll_video_stall(&ch, &weak, run.video_caps.and_then(|c| c.frame_duration), t); }
            }
            if let Some(pos_ns) = p.playbin().query_position_ns() {
                let pos = sanitize_time((pos_ns as f64) / (GST_SECOND as f64));
                run.parked_position = pos;
                let mut s = lock(&ch.state);
                s.position = pos;
                s.position_at = Some(rune_core::time::now());
            }
            continue;
        }

        if kind == Kind::Video
            && (run.applied_playing || run.seeking)
            && p.appsink.is_some()
        {
            let sample = p.appsink.as_ref().and_then(|s| match replacement_pull_queue(run.applied_playing) {
                ReplacementPullQueue::Sample => s.appsink_try_pull_sample(POLL_NS),
                ReplacementPullQueue::Preroll => s.appsink_try_pull_preroll(POLL_NS),
            });
            if let Some(sample) = sample {
                match sample.unpack_frame(&p.import_formats, &p.dmabuf_lifecycle, &p.plane_pool, p.last_exact_seek()) {
                    Ok(SampleUnpack::Frame { frame, caps, pts }) => {
                        let prev_caps = run.video_caps;
                        let caps_changed = prev_caps != Some(caps);
                        run.video_caps = Some(caps);
                        let seek_cleared = run.seeking;
                        run.seeking = false;
                        run.unanswered_seek.clear();
                        let pos = sanitize_time(pts.unwrap_or_else(|| {
                            p.playbin()
                                .query_position_ns()
                                .map_or(0.0, |ns| (ns as f64) / (GST_SECOND as f64))
                        }));
                        let new_meta = caps_changed.then(|| run.build_meta(p));
                        let sample_now = rune_core::time::now();
                        let (kept, should_wake, to_drop) = {
                            let mut s = lock(&ch.state);
                            if should_keep_live_video_frame(s.want_playing, seek_cleared, s.seeking) {
                                let undrawn = sample_now.saturating_duration_since(s.last_pulled_at) > UNDRAWN_PAUSE;
                                let displaced = s.latest_frame.replace((frame, pos)).map(|(f, _)| f);
                                s.position = pos;
                                (s.seeking, s.parked_undrawn) = (false, false);
                                s.position_at = (!s.first_frame_hold.on_frame_queued(sample_now)).then_some(sample_now);
                                if let Some(meta) = new_meta {
                                    s.meta = Some(meta);
                                }
                                (true, should_wake_on_video_frame(displaced.is_some(), undrawn, new_meta.is_some(), seek_cleared), displaced)
                            } else {
                                (false, false, Some(frame))
                            }
                        };
                        drop(to_drop);
                        if kept { run.parked_position = pos; } else { run.video_caps = prev_caps; }
                        run.note_sample_progress(&ch, &weak, sample_now);
                        if should_wake {
                            wake_owner(&weak, kind);
                        }
                    }
                    Ok(SampleUnpack::DowngradeDmabufAndSkip) => {
                        let pos_ns = p.playbin().query_position_ns()
                            .unwrap_or_else(|| secs_to_gst_ns(run.parked_position));
                        if let Err(err) = run.downgrade_and_reseek(p, pos_ns) {
                            fail_worker(&ch, &weak, kind, err);
                            break 'worker;
                        }
                        if should_await_replacement_on_live_downgrade(run.seeking) {
                            run.awaiting_cpu_replacement = true;
                        }
                    }
                    Err(err) => {
                        fail_worker(&ch, &weak, kind, err);
                        break 'worker;
                    }
                }
            } else {
                run.poll_video_stall(&ch, &weak, run.video_caps.and_then(|c| c.frame_duration), rune_core::time::now());
            }
            continue;
        }

        if run.applied_playing
            && let Some(pos_ns) = p.playbin().query_position_ns()
        {
            let pos = sanitize_time((pos_ns as f64) / (GST_SECOND as f64));
            let pos_now = rune_core::time::now();
            run.parked_position = pos;
            { let mut s = lock(&ch.state); s.position = pos; s.position_at = Some(pos_now); }
            run.note_audio_position(&ch, &weak, pos, pos_now);
        }

        let guard = lock(&ch.state);
        if !guard.stop && guard.cmd_gen == run.applied_gen && guard.pending_seek.is_none() {
            let (_guard, _) = ch
                .cv
                .wait_timeout(guard, Duration::from_millis(20))
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    // Clear any queued decoded frame and drop all Rust-side handles BEFORE tearing down GStreamer
    // so zero `MediaStream`, `WorkerChannel`, or frame buffers stay pinned if `alsasink` blocks.
    lock(&ch.state).latest_frame = None;
    drop((ch, weak, source, resolved, headers, run));
    if let Some(mut pipe) = pipe {
        pipe.teardown(false);
    }
}
