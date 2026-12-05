//! `App::on_frame_encoded` and gated observation encoded delivery: what each of a window's frames
//! came to, for apps that log or display their own frame timing.

use std::rc::Rc;
use std::time::Duration;

use crate::frame::stage::ObservationSlot;
use crate::time::Instant;

/// `App::on_frame_encoded`'s hook.
pub(crate) type OnFrameEncoded = Box<dyn FnMut(&FrameEncoded)>;

/// `App::on_frame_drawn`'s hook.
pub(crate) type OnFrameDrawn<S> = Box<dyn FnMut(&crate::Runtime<S>)>;

/// Per-frame internal render cache hit/miss counts for one `Drawn` frame.
///
/// Zero hits and zero misses means that subsystem did not execute on this frame (for example, an
/// animation-only or live-only frame with no view commit); callers should treat
/// `hits + misses == 0` as not exercised rather than `0%` or `100%`.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameCacheCounts {
    /// `memo(...)` / `region(...)` subtree cache hits during this frame's commits.
    pub memo_hits: u32,
    /// `memo(...)` / `region(...)` subtree cache misses (rebuilds) during this frame's commits.
    pub memo_misses: u32,
    /// Retained tree nodes reused via paint-keep during this frame's paint.
    pub paint_hits: u32,
    /// Retained tree nodes freshly painted during this frame's paint.
    pub paint_misses: u32,
}

/// One frame a window ran, as `App::on_frame_encoded` and `FrameObservation::Encoded` report it.
#[derive(Clone, Debug)]
pub struct FrameEncoded {
    at: Instant,
    present_returned: Option<Instant>,
    outcome: FrameOutcome,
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
    /// Encoded and submitted to the GPU, then presented.
    Drawn,
    /// A timer frame whose build drew what is already on screen: took no drawable and encoded nothing.
    Unchanged,
    /// Due but not drawn: covered, minimised, occluded, or no drawable came in time.
    Skipped,
}

impl FrameEncoded {
    pub fn at(&self) -> Instant { self.at }
    pub fn outcome(&self) -> FrameOutcome { self.outcome }
    pub fn window(&self) -> Option<&str> { self.window.as_deref() }
    pub fn seq(&self) -> u64 { self.seq }
    pub fn presents_at(&self) -> Option<Instant> { self.presents_at }
    pub fn started(&self) -> Option<Instant> { self.started }
    pub fn refresh_hz(&self) -> Option<f64> { self.refresh_hz }
    pub fn update_ms(&self) -> Option<f64> { self.update_ms }
    pub fn encode_ms(&self) -> Option<f64> { self.encode_ms }

    /// Elapsed time from the latest eligible input dispatched to this window before the frame's
    /// runtime step until encoding finished (`at()`). Each input pairs once; `None` when no input
    /// preceded this frame or the host does not track input latency.
    pub fn input_to_frame(&self) -> Option<Duration> { self.input_to_frame }

    /// Per-frame memo and paint-keep cache hit/miss counts for `Drawn` frames when supplied by
    /// the host; `None` for `Unchanged`, `Skipped`, or synthetic reports without runtime stats.
    pub fn cache_counts(&self) -> Option<FrameCacheCounts> { self.cache_counts }

    pub fn present_returned(&self) -> Option<Instant> { self.present_returned }
    pub fn urgent_admitted(&self) -> bool { self.urgent_admitted }
}

/// Explicit per-attempt demand state for a gated observation consumer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AttemptDemand {
    #[default]
    Unlatched,
    Latched(bool),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InputMark {
    serial: u64,
    at: Instant,
}

/// Explicit per-window dispatch-to-encode input latency state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InputState {
    #[default]
    Idle,
    /// Eligible input arrived for this host and has not yet been latched by a runtime step.
    Pending(InputMark),
    /// The runtime step latched `latched`; `next` preserves any later arrival for a future frame.
    Latched { latched: InputMark, next: Option<InputMark> },
}

#[derive(Default)]
struct InputLatency {
    state: InputState,
    next_serial: u64,
}

impl InputLatency {
    fn on_input(&mut self, at: Instant) {
        self.next_serial = self.next_serial.wrapping_add(1);
        let mark = InputMark { serial: self.next_serial, at };
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Pending(mark),
            InputState::Latched { latched, .. } => InputState::Latched { latched, next: Some(mark) },
        };
    }

    fn on_runtime_latch(&mut self) {
        self.state = match self.state {
            InputState::Idle => InputState::Idle,
            InputState::Pending(mark) => InputState::Latched { latched: mark, next: None },
            InputState::Latched { latched, next } => {
                InputState::Latched { latched: next.unwrap_or(latched), next: None }
            }
        };
    }

    fn on_drawn(&mut self, encode_at: Instant) -> Option<Duration> {
        let (mark, next_state) = match self.state {
            InputState::Idle => return None,
            InputState::Pending(mark) => (mark, InputState::Idle),
            InputState::Latched { latched, next } => (
                latched,
                match next {
                    Some(later) => InputState::Pending(later),
                    None => InputState::Idle,
                },
            ),
        };
        self.state = next_state;
        Some(encode_at.saturating_duration_since(mark.at))
    }

    /// Retires the input already stepped by an `Unchanged` frame while keeping any post-latch arrival.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn on_unchanged(&mut self) {
        self.state = match self.state {
            InputState::Idle | InputState::Pending(_) => InputState::Idle,
            InputState::Latched { next: Some(later), .. } => InputState::Pending(later),
            InputState::Latched { next: None, .. } => InputState::Idle,
        };
    }

    /// Drops stale pending/latched input when a frame is skipped so old input never leaks into
    /// a much later frame.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn on_skipped(&mut self) {
        self.state = InputState::Idle;
    }

    fn clear(&mut self) {
        self.state = InputState::Idle;
    }
}

/// A window's hook(s) and the count it numbers reports with.
#[derive(Default)]
pub(crate) struct FrameReports(Option<Reporter>);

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
    fn obs_wanted(&self) -> bool {
        match self.obs_attempt {
            AttemptDemand::Latched(enabled) => enabled,
            AttemptDemand::Unlatched => self.obs.as_ref().is_some_and(|o| o.gate().enabled()),
        }
    }

    #[inline]
    fn wanted(&self) -> bool {
        self.hook.is_some() || self.obs_wanted()
    }
}

impl FrameReports {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(hook: Option<OnFrameEncoded>, window: Option<&str>) -> Self {
        Self::with_observability(hook, false, None, window)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn with_presented_seq(hook: Option<OnFrameEncoded>, track_seq: bool, window: Option<&str>) -> Self {
        Self::with_observability(hook, track_seq, None, window)
    }

    pub(crate) fn with_observability(
        hook: Option<OnFrameEncoded>,
        track_seq: bool,
        obs: Option<ObservationSlot>,
        window: Option<&str>,
    ) -> Self {
        let active = hook.is_some() || track_seq || obs.is_some();
        let last_obs_epoch = obs.as_ref().map(|o| o.gate().state().1);
        Self(active.then(|| Reporter {
            hook,
            obs,
            obs_attempt: AttemptDemand::Unlatched,
            last_obs_epoch,
            window: window.map(Rc::from),
            seq: 0,
            refresh_hz: None,
            input: InputLatency::default(),
            pending_cache: None,
        }))
    }

    pub(crate) fn begin_attempt(&mut self, obs_state: Option<(bool, u64)>) {
        let Some(r) = self.0.as_mut() else { return };
        let enabled = obs_state.is_some_and(|(on, _)| on);
        r.obs_attempt = AttemptDemand::Latched(enabled);
        r.pending_cache = None;
        if let Some((on, epoch)) = obs_state {
            let epoch_changed = r.last_obs_epoch != Some(epoch);
            r.last_obs_epoch = Some(epoch);
            if r.hook.is_none() && (!on || epoch_changed) {
                r.input.clear();
            }
        }
    }

    pub(crate) fn end_attempt(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.obs_attempt = AttemptDemand::Unlatched;
            r.pending_cache = None;
        }
    }

    /// Retires latched input on web `Unchanged` frames without emitting a legacy `Unchanged` report.
    #[cfg(any(target_arch = "wasm32", test))]
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn record_unchanged_no_report(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_unchanged();
            r.obs_attempt = AttemptDemand::Unlatched;
            r.pending_cache = None;
        }
    }

    /// Attaches per-frame cache hit/miss counts for the immediately following `Drawn` report.
    #[inline]
    pub(crate) fn set_cache_counts(&mut self, counts: FrameCacheCounts) {
        if let Some(r) = self.0.as_mut()
            && r.wanted()
        {
            r.pending_cache = Some(counts);
        }
    }

    #[inline]
    pub(crate) fn wants_input_clock(&self) -> bool {
        let Some(r) = self.0.as_ref() else { return false };
        if r.hook.is_some() {
            return true;
        }
        r.obs.as_ref().is_some_and(|o| o.gate().enabled())
    }

    #[inline]
    pub(crate) fn note_input_dispatch(&mut self, at: Instant) {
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

    #[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
    #[inline]
    pub(crate) fn note_input_now(&mut self) {
        if !self.wants_input_clock() {
            if let Some(r) = self.0.as_mut() {
                r.input.clear();
            }
            return;
        }
        self.note_input_dispatch(crate::time::now());
    }

    #[inline]
    pub(crate) fn latch_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.on_runtime_latch();
        }
    }

    #[inline]
    pub(crate) fn clear_input(&mut self) {
        if let Some(r) = self.0.as_mut() {
            r.input.clear();
        }
    }

    pub(crate) fn stamp(&self) -> Option<Instant> {
        self.0.as_ref().filter(|r| r.wanted()).map(|_| crate::time::now())
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn wanted(&self) -> bool { self.0.as_ref().is_some_and(Reporter::wanted) }

    pub(crate) fn next_seq(&self) -> Option<u64> { self.0.as_ref().map(|r| r.seq) }

    pub(crate) fn set_refresh(&mut self, hz: Option<f64>) {
        if let Some(r) = &mut self.0 { r.refresh_hz = hz.filter(|hz| hz.is_finite() && *hz > 0.0); }
    }

    pub(crate) fn drawn(&mut self, at: Option<Instant>, presents_at: Option<Instant>, started: Instant, update_ms: f64) -> Option<u64> {
        self.drawn_with_present(at, None, presents_at, started, update_ms, false)
    }

    pub(crate) fn drawn_with_present(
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
            let encode_ms = (at.saturating_duration_since(started).as_secs_f64() * 1000.0 - update_ms).max(0.0);
            let input_to_frame = r.input.on_drawn(at);
            self.report(
                deliver_legacy,
                deliver_obs,
                FrameOutcome::Drawn,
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
    pub(crate) fn unchanged(&mut self, presents_at: Option<Instant>) {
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
                FrameOutcome::Unchanged,
                crate::time::now(),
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
    pub(crate) fn skipped(&mut self) {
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
                FrameOutcome::Skipped,
                crate::time::now(),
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
        outcome: FrameOutcome,
        at: Instant,
        present_returned: Option<Instant>,
        presents_at: Option<Instant>,
        work: Option<(Instant, f64, f64)>,
        input_to_frame: Option<Duration>,
        cache_counts: Option<FrameCacheCounts>,
        urgent_admitted: bool,
    ) {
        let Some(r) = &mut self.0 else { return };
        let (started, update_ms, encode_ms) = (work.map(|w| w.0), work.map(|w| w.1), work.map(|w| w.2));
        let frame = FrameEncoded {
            at,
            present_returned,
            outcome,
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

#[cfg(test)]
#[path = "encoded_tests.rs"]
mod tests;