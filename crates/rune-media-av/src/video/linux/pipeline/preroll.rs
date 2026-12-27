//! Preroll reopen and watchdog helpers for the Linux GStreamer playback worker.

use super::super::super::phases::LOAD_PATIENCE;
use super::super::super::{Kind, Shared};
use super::super::abi::GstApi;
use super::super::ffi::BusEvent;
use super::super::lifecycle::{
    BUS_DRAIN_BATCH_LIMIT, PREROLL_TIMEOUT_ERROR, PlaybinChoice, PrerollAction, PrerollWatch,
    can_retry_stalled_preroll, drain_bus_bounded,
};
use super::super::state::{ResolvedSource, is_start_seek};
use super::worker::{WorkerRun, fail_worker};
use super::{GstPipeline, SeekCmd, WorkerChannel};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::Weak;

impl WorkerRun {
    pub(super) fn is_prerolling(&self) -> bool {
        !self.ready || self.prerolling_unpark || self.awaiting_cpu_replacement
    }

    pub(super) fn preroll_expired(&self, now: Instant) -> bool {
        self.is_prerolling() && self.preroll.as_ref().is_some_and(|w| w.is_past_deadline(now))
    }

    fn should_yield_bus_drain(&self, ch: &WorkerChannel, now: Instant) -> bool {
        lock(&ch.state).stop || self.preroll_expired(now)
    }

    /// Drains up to [`BUS_DRAIN_BATCH_LIMIT`] bus events on the live worker, stopping early on
    /// shutdown, an elapsed preroll deadline, or a fatal error. Returns `true` if fatal.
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
                c.0.fatal.then_some(())
            },
        )
        .is_some()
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
        let fresh = GstPipeline::start_live(
            api, resolved, headers, self.kind, self.video_only, want_muted, want_volume,
            !self.dmabuf_disabled, output_device.as_deref(), playbin_choice,
        )?;
        self.applied_muted = want_muted;
        self.applied_volume = want_volume;
        self.applied_output_device = output_device;
        self.applied_playing = false;
        self.applied_rate = 1.0;
        self.seeking = false;
        self.awaiting_cpu_replacement = false;
        self.eos = false;
        self.paused_since = None;
        self.stream_has_audio = None;
        self.has_audio = !self.video_only;
        self.prerolling_unpark = self.ready;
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
        s.undrawn_paused = false;
        s.undrawn_suppressed = false;
        if self.ready && self.kind == Kind::Video
            && self.unpark_seek.as_ref().is_none_or(|sk| is_start_seek(sk.at, sk.restart))
        {
            s.first_frame_hold.arm();
        }
        Ok(fresh)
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
        if !self.is_prerolling() {
            return true;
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
