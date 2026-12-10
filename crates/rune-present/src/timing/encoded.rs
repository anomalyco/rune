//! `App::on_frame_encoded` and gated observation encoded delivery: what each of a window's frames
//! came to, for apps that log or display their own frame timing.

use std::rc::Rc;
use std::time::Duration;

use crate::timing::fast_paths::FrameFastPaths;
use crate::timing::stage::ObservationSlot;
use rune_core::time::Instant;

/// `App::on_frame_encoded`'s hook.
pub type OnFrameEncoded = Box<dyn FnMut(&FrameEncoded)>;

/// Per-frame internal render cache hit/miss counts for one `Drawn` frame.
///
/// Zero hits and zero misses means that subsystem did not execute on this frame (for example, an
/// animation-only or live-only frame with no view commit); callers should treat
/// `hits + misses == 0` as not exercised rather than `0%` or `100%`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheCounts {
    /// `memo(...)`, `region(...)`, and `cached(...)` subtree cache hits during this frame's commits.
    pub memo_hits: u32,
    /// `memo(...)`, `region(...)`, and `cached(...)` subtree cache misses (rebuilds) during this frame's commits.
    pub memo_misses: u32,
    /// Retained tree nodes reused via paint-keep during this frame's paint.
    pub paint_hits: u32,
    /// Retained tree nodes freshly painted during this frame's paint.
    pub paint_misses: u32,
}

impl FrameCacheCounts {
    /// Constructs a `FrameCacheCounts` record from host runtime cache statistics.
    #[doc(hidden)]
    #[inline]
    pub const fn new(memo_hits: u32, memo_misses: u32, paint_hits: u32, paint_misses: u32) -> Self {
        Self {
            memo_hits,
            memo_misses,
            paint_hits,
            paint_misses,
        }
    }
}

/// One frame a window ran, as `App::on_frame_encoded` and `FrameObservation::Encoded` report it.
#[derive(Clone, Debug)]
pub struct FrameEncoded {
    at: Instant,
    present_returned: Option<Instant>,
    outcome: FrameOutcome,
    skipped: Option<FrameSkip>,
    window: Option<Rc<str>>,
    seq: u64,
    presents_at: Option<Instant>,
    started: Option<Instant>,
    refresh_hz: Option<f64>,
    update_ms: Option<f64>,
    encode_ms: Option<f64>,
    input_to_frame: Option<Duration>,
    cache_counts: Option<FrameCacheCounts>,
    urgent_admitted: bool,
}

/// What a frame came to.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    /// Encoded and submitted to the GPU, then presented: a visible window's frame, its first
    /// frame during creation included, or a hidden launcher's.
    Drawn,
    /// A frame only a timer asked for, whose build draws what is already on screen: it took
    /// no drawable and encoded nothing.
    Unchanged,
    /// Due but not drawn: the window is covered, minimised or occluded, or no drawable came in
    /// time. The runtime may still have stepped. Call [`FrameEncoded::skipped`] for the
    /// per-attempt [`FrameSkip`] reason.
    Skipped,
}

/// Why a [`FrameOutcome::Skipped`] frame attempt did not draw.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameSkip {
    /// No drawable was acquired in time, acquisition hit a transient validation failure, or a
    /// `frame-profile` simulated loop miss fired (`RUNE_MISS_LOOP_FRAMES`). The caller may
    /// retry on the next tick without treating the frame as withdrawn.
    Timeout,
    /// The window was covered, minimised, occluded, or zero-sized, including covered-frame
    /// wakes on GPU/CPU paths and the Unix URL-callback backoff wake.
    Covered,
    /// The surface was outdated (including when a final reconfigure succeeded at the end of
    /// the attempt) or unconfigured, or the GPU device was lost during submission or present.
    Surface,
}

/// Internal outcome payload guaranteeing `outcome == Skipped` iff `skipped.is_some()`.
#[derive(Clone, Copy)]
enum ReportOutcome {
    Drawn,
    #[cfg(not(target_arch = "wasm32"))]
    Unchanged,
    #[cfg(not(target_arch = "wasm32"))]
    Skipped(FrameSkip),
}

impl FrameEncoded {
    /// For `Drawn`, when encoding finished: right after the frame's commands were submitted,
    /// before it was presented. Otherwise, when the window decided to draw nothing.
    pub fn at(&self) -> Instant {
        self.at
    }

    pub fn outcome(&self) -> FrameOutcome {
        self.outcome
    }

    /// Per-attempt reason this frame was skipped: `Some(reason)` whenever
    /// [`outcome`](Self::outcome) is [`FrameOutcome::Skipped`], and `None` for
    /// [`FrameOutcome::Drawn`] and [`FrameOutcome::Unchanged`].
    pub fn skipped(&self) -> Option<FrameSkip> {
        self.skipped
    }

    /// The window's key (`WindowSpec::new`; `"main"` for `App::run`).
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// This window's reports so far, from 0: one per call, whatever the outcome.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The display refresh the window's display link aimed this frame at, when one paced it:
    /// macOS windows that are visible and not being resized. `None` elsewhere, for `Skipped`
    /// frames, and for a frame drawn at once after the window rested (the first after a key
    /// press, say), which aims at the next refresh without waiting for a tick.
    pub fn presents_at(&self) -> Option<Instant> {
        self.presents_at
    }

    /// For `Drawn`, when the frame started, after its drawable came: `at` minus the update and
    /// the encode. A display-paced window starts each frame on a refresh, so the gaps between
    /// starts are the gaps between frames on screen. `None` otherwise.
    pub fn started(&self) -> Option<Instant> {
        self.started
    }

    /// The refresh rate of the display the window was on, in Hz: the display link's on macOS
    /// (120 on a ProMotion panel), else what the monitor reports. `None` when neither knows.
    pub fn refresh_hz(&self) -> Option<f64> {
        self.refresh_hz
    }

    /// For `Drawn`, the milliseconds from the frame's start (after its drawable came) until the
    /// runtime had built it: events, `poll`, the view, layout and paint. The same value a
    /// compositor gets as `Frame::update_ms`. `None` otherwise.
    pub fn update_ms(&self) -> Option<f64> {
        self.update_ms
    }

    /// For `Drawn`, the milliseconds from the end of the update until the frame's commands were
    /// submitted (`at`): uploads, the renderer's prepare and draw, or a compositor's `render`.
    /// CPU wall time; not GPU time, and not the wait to present. `None` otherwise.
    pub fn encode_ms(&self) -> Option<f64> {
        self.encode_ms
    }

    /// For `Drawn` on hosts that track per-window input dispatch, elapsed time from the latest
    /// eligible input dispatched to this window before the frame's runtime step until encoding
    /// finished (`at()`). Measures dispatch-to-encoding, not scanout or causality. Each input
    /// pairs once; `None` when no input preceded this frame or the host does not track it.
    pub fn input_to_frame(&self) -> Option<Duration> {
        self.input_to_frame
    }

    /// Per-frame memo and paint-keep cache hit/miss counts for `Drawn` frames when supplied by
    /// the host; `None` for `Unchanged`, `Skipped`, or synthetic reports without runtime stats.
    pub fn cache_counts(&self) -> Option<FrameCacheCounts> {
        self.cache_counts
    }

    /// For `Drawn` on a live window, when the CPU present call returned (right after
    /// `wgpu::Queue::present` or CPU surface present completed, before post-present bookkeeping).
    /// `>= at()`, and distinct from actual display scanout time (see
    /// [`FramePresented::presented_at`](crate::timing::presented::FramePresented::presented_at)). `None` for
    /// `Unchanged`, `Skipped`, and offscreen/headless frames without a window present.
    pub fn present_returned(&self) -> Option<Instant> {
        self.present_returned
    }

    /// Whether this `Drawn` frame passed macOS display-link pacing via a one-shot urgent
    /// admission (`AppHandle::wake_urgent`,
    /// `AppHandle::update_urgent`, or
    /// `Tx::request_urgent_frame`), bypassing `Wait` once
    /// by advancing the link's target to now. `false` for normal paced or rested frames,
    /// `Unchanged`/`Skipped` frames, and platforms without display-link pacing.
    pub fn urgent_admitted(&self) -> bool {
        self.urgent_admitted
    }
}

/// Explicit per-attempt demand state for a gated observation consumer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AttemptDemand {
    #[default]
    Unlatched,
    Latched {
        enabled: bool,
        epoch: u64,
    },
}

/// Saved outer attempt state returned by [`FrameReports::begin_attempt`] and restored by
/// [`FrameReports::end_attempt`] so nested same-window redraws never clobber an outer frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct SavedAttempt {
    obs_attempt: AttemptDemand,
    pending_cache: Option<FrameCacheCounts>,
}

/// Explicit per-window dispatch-to-encode input latency state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputState {
    #[default]
    Idle,
    /// Eligible input arrived for this host and has not yet been latched by a runtime step.
    Pending(Instant),
    /// The runtime step latched with no pending input; `next` preserves any post-latch arrival
    /// for a subsequent frame instead of attributing it to the already-stepped frame.
    LatchedNone { next: Option<Instant> },
    /// The runtime step latched `latched`; `next` preserves any later arrival for a future frame.
    Latched {
        latched: Instant,
        next: Option<Instant>,
    },
}

#[derive(Default)]
struct InputLatency {
    state: InputState,
}

impl InputLatency {
    fn on_input(&mut self, at: Instant) {
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Pending(at),
            InputState::LatchedNone { .. } => InputState::LatchedNone { next: Some(at) },
            InputState::Latched { latched, .. } => InputState::Latched {
                latched,
                next: Some(at),
            },
        };
    }

    fn on_runtime_latch(&mut self) {
        self.state = match self.state {
            InputState::Idle => InputState::LatchedNone { next: None },
            InputState::Pending(at) => InputState::Latched {
                latched: at,
                next: None,
            },
            InputState::LatchedNone { next: Some(later) } => InputState::Latched {
                latched: later,
                next: None,
            },
            InputState::LatchedNone { next: None } => InputState::LatchedNone { next: None },
            InputState::Latched { latched, next } => InputState::Latched {
                latched: next.unwrap_or(latched),
                next: None,
            },
        };
    }

    fn on_drawn(&mut self, encode_at: Instant) -> Option<Duration> {
        let (latched, next_state) = match self.state {
            InputState::Idle => return None,
            InputState::Pending(at) => (Some(at), InputState::Idle),
            InputState::LatchedNone { next } => {
                (None, next.map_or(InputState::Idle, InputState::Pending))
            }
            InputState::Latched { latched, next } => (
                Some(latched),
                next.map_or(InputState::Idle, InputState::Pending),
            ),
        };
        self.state = next_state;
        latched.map(|at| encode_at.saturating_duration_since(at))
    }

    /// Retires the input already stepped by an `Unchanged` frame while keeping any post-latch arrival.
    fn on_unchanged(&mut self) {
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Idle,
            InputState::LatchedNone { next } | InputState::Latched { next, .. } => {
                next.map_or(InputState::Idle, InputState::Pending)
            }
        };
    }

    /// Drops stale pending/latched input when a frame is skipped.
    #[cfg(not(target_arch = "wasm32"))]
    fn on_skipped(&mut self) {
        self.state = InputState::Idle;
    }

    fn clear(&mut self) {
        self.state = InputState::Idle;
    }
}

/// A window's hook(s) and the count it numbers reports with.
#[derive(Default)]
pub struct FrameReports(Option<Box<Reporter>>);

#[cfg(target_pointer_width = "64")]
const _: () = assert!(core::mem::size_of::<FrameReports>() == 8);

struct Reporter {
    hook: Option<OnFrameEncoded>,
    obs: Option<ObservationSlot>,
    obs_attempt: AttemptDemand,
    last_obs_epoch: Option<u64>,
    window: Option<Rc<str>>,
    seq: u64,
    refresh_hz: Option<f64>,
    input: InputLatency,
    pending_cache: Option<FrameCacheCounts>,
}

impl Reporter {
    #[inline]
    fn obs_active_epoch(&self) -> Option<u64> {
        let obs = self.obs.as_ref()?;
        match self.obs_attempt {
            AttemptDemand::Latched { enabled, epoch } => enabled.then_some(epoch),
            AttemptDemand::Unlatched => {
                let (enabled, epoch) = obs.gate().state();
                enabled.then_some(epoch)
            }
        }
    }

    #[inline]
    fn obs_wanted(&self) -> bool {
        self.obs_active_epoch().is_some()
    }

    #[inline]
    fn wanted(&self) -> bool {
        self.hook.is_some() || self.obs_wanted()
    }
}

impl FrameReports {
    #[doc(hidden)]
    pub fn new(hook: Option<OnFrameEncoded>, window: Option<&str>) -> Self {
        Self::with_observability(hook, false, None, window)
    }

    #[doc(hidden)]
    pub fn with_presented_seq(
        hook: Option<OnFrameEncoded>,
        track_seq: bool,
        window: Option<&str>,
    ) -> Self {
        Self::with_observability(hook, track_seq, None, window)
    }

    pub fn with_observability(
        hook: Option<OnFrameEncoded>,
        track_seq: bool,
        obs: Option<ObservationSlot>,
        window: Option<&str>,
    ) -> Self {
        let active = hook.is_some() || track_seq || obs.is_some();
        let last_obs_epoch = obs.as_ref().map(|o| o.gate().state().1);
        Self(active.then(|| {
            Box::new(Reporter {
                hook,
                obs,
                obs_attempt: AttemptDemand::Unlatched,
                last_obs_epoch,
                window: window.map(Rc::from),
                seq: 0,
                refresh_hz: None,
                input: InputLatency::default(),
                pending_cache: None,
            })
        }))
    }

    pub fn begin_attempt(&mut self, obs_state: Option<(bool, u64)>) -> SavedAttempt {
        let Some(r) = self.0.as_mut() else {
            return SavedAttempt::default();
        };
        let saved = SavedAttempt {
            obs_attempt: r.obs_attempt,
            pending_cache: r.pending_cache.take(),
        };
        let (enabled, epoch) = obs_state.unwrap_or((false, 0));
        r.obs_attempt = AttemptDemand::Latched { enabled, epoch };
        if let Some((on, epoch)) = obs_state {
            let epoch_changed = r.last_obs_epoch != Some(epoch);
            r.last_obs_epoch = Some(epoch);
            if r.hook.is_none() && (!on || epoch_changed) {
                r.input.clear();
            }
        }
        saved
    }

    pub fn end_attempt(&mut self, saved: SavedAttempt) {
        if let Some(r) = self.0.as_mut() {
            r.obs_attempt = saved.obs_attempt;
            r.pending_cache = saved.pending_cache;
        }
    }

    /// Retires latched input on web `Unchanged` frames without emitting a legacy `Unchanged` report.
    #[doc(hidden)]
    pub fn record_unchanged_no_report(&mut self, saved: SavedAttempt) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_unchanged();
            r.obs_attempt = saved.obs_attempt;
            r.pending_cache = saved.pending_cache;
        }
    }

    /// Attaches per-frame cache hit/miss counts for the immediately following `Drawn` report.
    #[inline]
    pub fn set_cache_counts(&mut self, counts: FrameCacheCounts) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_cache = Some(counts);
        }
    }

    /// Returns `Some((gate_epoch, next_seq))` strictly when a gated `FrameObservation` consumer is
    /// registered and active for the current frame attempt. Returns `None` when disabled or when
    /// only `on_frame_encoded` is registered, avoiding per-frame counter snapshots.
    #[inline]
    pub fn obs_fast_path_target(&self) -> Option<(u64, u64)> {
        let r = self.0.as_ref()?;
        let epoch = r.obs_active_epoch()?;
        Some((epoch, r.seq))
    }

    /// Delivers `FrameObservation::FastPaths(snapshot)` to the active gated observation consumer
    /// immediately before the corresponding `FrameObservation::Encoded` report.
    #[inline]
    pub fn deliver_fast_paths(&self, snapshot: &FrameFastPaths) {
        let Some(r) = self.0.as_ref() else {
            return;
        };
        if r.obs_wanted()
            && let Some(obs) = &r.obs
        {
            obs.deliver_fast_paths(snapshot);
        }
    }

    #[inline]
    pub fn wants_input_clock(&self) -> bool {
        let Some(r) = self.0.as_ref() else {
            return false;
        };
        if r.hook.is_some() {
            return true;
        }
        r.obs.as_ref().is_some_and(|o| o.gate().enabled())
    }

    #[inline]
    pub fn note_input_dispatch(&mut self, at: Instant) {
        let Some(r) = self.0.as_mut() else { return };
        if r.hook.is_none() {
            let Some(obs) = &r.obs else { return };
            let (enabled, epoch) = obs.gate().state();
            if r.last_obs_epoch != Some(epoch) {
                r.last_obs_epoch = Some(epoch);
                r.input.clear();
            }
            if !enabled {
                r.input.clear();
                return;
            }
        }
        r.input.on_input(at);
    }

    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn note_input_now(&mut self) {
        if !self.wants_input_clock() {
            if let Some(r) = self.0.as_mut() {
                r.input.clear();
            }
            return;
        }
        self.note_input_dispatch(rune_core::time::now());
    }

    #[inline]
    pub fn latch_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_runtime_latch();
        }
    }

    #[inline]
    pub fn clear_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.clear();
        }
    }

    pub fn stamp(&self) -> Option<Instant> {
        self.0
            .as_ref()
            .filter(|r| r.wanted())
            .map(|_| rune_core::time::now())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn wanted(&self) -> bool {
        self.0.as_deref().is_some_and(Reporter::wanted)
    }

    #[doc(hidden)]
    #[inline]
    pub fn is_inactive(&self) -> bool {
        self.0.is_none()
    }

    pub fn next_seq(&self) -> Option<u64> {
        self.0.as_ref().map(|r| r.seq)
    }

    pub fn set_refresh(&mut self, hz: Option<f64>) {
        if let Some(r) = &mut self.0 {
            r.refresh_hz = hz.filter(|hz| hz.is_finite() && *hz > 0.0);
        }
    }

    pub fn drawn(
        &mut self,
        at: Option<Instant>,
        presents_at: Option<Instant>,
        started: Instant,
        update_ms: f64,
    ) -> Option<u64> {
        self.drawn_with_present(at, None, presents_at, started, update_ms, false)
    }

    pub fn drawn_with_present(
        &mut self,
        at: Option<Instant>,
        present_returned: Option<Instant>,
        presents_at: Option<Instant>,
        started: Instant,
        update_ms: f64,
        urgent_admitted: bool,
    ) -> Option<u64> {
        let r = self.0.as_mut()?;
        let seq = r.seq;
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs_wanted();
        let cache_counts = r.pending_cache.take();
        r.obs_attempt = AttemptDemand::Unlatched;
        if deliver_legacy || deliver_obs {
            let Some(at) = at else {
                r.input.clear();
                r.seq += 1;
                return Some(seq);
            };
            let encode_ms =
                (at.saturating_duration_since(started).as_secs_f64() * 1000.0 - update_ms).max(0.0);
            let input_to_frame = r.input.on_drawn(at);
            self.report(
                deliver_legacy,
                deliver_obs,
                ReportOutcome::Drawn,
                at,
                present_returned,
                presents_at,
                Some((started, update_ms, encode_ms)),
                input_to_frame,
                cache_counts,
                urgent_admitted,
            );
        } else {
            r.input.clear();
            r.seq += 1;
        }
        Some(seq)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn unchanged(&mut self, presents_at: Option<Instant>) {
        let Some(r) = self.0.as_mut() else { return };
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs_wanted();
        r.obs_attempt = AttemptDemand::Unlatched;
        r.pending_cache = None;
        r.input.on_unchanged();
        if deliver_legacy || deliver_obs {
            self.report(
                deliver_legacy,
                deliver_obs,
                ReportOutcome::Unchanged,
                rune_core::time::now(),
                None,
                presents_at,
                None,
                None,
                None,
                false,
            );
        } else {
            r.seq += 1;
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn skipped(&mut self, reason: FrameSkip) {
        let Some(r) = self.0.as_mut() else { return };
        let deliver_legacy = r.hook.is_some();
        let deliver_obs = r.obs_wanted();
        r.obs_attempt = AttemptDemand::Unlatched;
        r.pending_cache = None;
        r.input.on_skipped();
        if deliver_legacy || deliver_obs {
            self.report(
                deliver_legacy,
                deliver_obs,
                ReportOutcome::Skipped(reason),
                rune_core::time::now(),
                None,
                None,
                None,
                None,
                None,
                false,
            );
        } else {
            r.seq += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn report(
        &mut self,
        deliver_legacy: bool,
        deliver_obs: bool,
        outcome: ReportOutcome,
        at: Instant,
        present_returned: Option<Instant>,
        presents_at: Option<Instant>,
        work: Option<(Instant, f64, f64)>,
        input_to_frame: Option<Duration>,
        cache_counts: Option<FrameCacheCounts>,
        urgent_admitted: bool,
    ) {
        let Some(r) = &mut self.0 else { return };
        let (outcome, skipped) = match outcome {
            ReportOutcome::Drawn => (FrameOutcome::Drawn, None),
            #[cfg(not(target_arch = "wasm32"))]
            ReportOutcome::Unchanged => (FrameOutcome::Unchanged, None),
            #[cfg(not(target_arch = "wasm32"))]
            ReportOutcome::Skipped(reason) => (FrameOutcome::Skipped, Some(reason)),
        };
        let (started, update_ms, encode_ms) =
            (work.map(|w| w.0), work.map(|w| w.1), work.map(|w| w.2));
        let frame = FrameEncoded {
            at,
            present_returned,
            outcome,
            skipped,
            window: r.window.clone(),
            seq: r.seq,
            presents_at,
            started,
            refresh_hz: r.refresh_hz,
            update_ms,
            encode_ms,
            input_to_frame,
            cache_counts,
            urgent_admitted,
        };
        r.seq += 1;
        if deliver_legacy && let Some(hook) = r.hook.as_mut() {
            hook(&frame);
        }
        if deliver_obs && let Some(obs) = r.obs.as_ref() {
            obs.deliver_encoded(&frame);
        }
    }
}
