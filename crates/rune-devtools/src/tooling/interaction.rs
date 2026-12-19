//! Interaction timing: how long each input took to reach the screen, which page and control it
//! was, and where the frame's time went, sent to a developer's local OpenTelemetry collector.
//!
//! Off unless `RUNE_PERF=1`, or (in debug builds and release builds with `tooling`) `OTEL_EXPORTER_OTLP_ENDPOINT` points at loopback (`gate`). Off,
//! a frame checks one cached flag and nothing else runs: no clocks, threads or files.
//!
//! On, a frame whose input ran a handler (a press, key, edit, paste, wheel, drag, hover) is timed
//! from the input's arrival to its present: `queue_wait` until the frame starts, `update` (the
//! handlers, view, layout, text, paint and apply phases), `encode`, and `present_wait` until the
//! display refresh it aims at. Its signature is a route (the page-sized keyed element around the
//! control, and any open modal), the control's normalized path, and the action. Every timed
//! interaction counts toward a per-signature histogram sent each minute (`ui.rollup`); one over
//! [`SLOW_MS`] (`RUNE_PERF_SLOW_MS`) is sent at once as a `ui.interaction` trace with its phase
//! split, commit reasons and the keyed subtrees its commits rebuilt. Key presses in a text field
//! say `key_edit`, never which key.
//!
//! While a frame runs long, the `watchdog` samples the UI thread's stack, so a slow interaction
//! names the functions its time went to (`rune.hot`, `rune.stack`), and a slow frame no input
//! caused (a timer, a poll, an animation) goes as `ui.frame`. Each slow one says whose time it
//! took (`cause`): a frame that waited for a core on a busy machine is `scheduler_wait`, not the
//! app's.

#[doc(hidden)] pub mod cause;
#[cfg(any(
    all(target_os = "macos", target_arch = "aarch64", feature = "devtools"),
    test, feature = "test-hooks"
))]
#[doc(hidden)] pub mod demangle;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod export;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod export {
    use super::*;
    // On wasm32 the stub builds these and sends nothing, so their fields are never read.
    #[allow(dead_code)]
    #[doc(hidden)] pub enum Message {
        Slow(Box<Slow>),
        Frame(Box<SlowFrame>),
        Rollup { rolls: Vec<rollup::Roll>, from: Instant, to: Instant },
    }
    #[doc(hidden)] pub fn send(_: Message) -> bool { false }
    #[doc(hidden)] pub fn flush(_: Duration) {}
}
#[doc(hidden)] pub mod frame;
#[doc(hidden)] pub mod gate;
#[doc(hidden)] pub mod names;
#[doc(hidden)] pub mod rollup;
#[doc(hidden)] pub mod stack;
#[doc(hidden)] pub mod watchdog;

use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::frame::profile::{PHASES, Phase};
use crate::time::Instant;
use crate::machine::Effects;
use frame::{Built, Effect, Event, Frame, step};

#[doc(hidden)] pub use cause::Cause;
#[doc(hidden)] pub use names::{Name, Names};
use rollup::Rollup;
#[doc(hidden)] pub use watchdog::{Stacks, hurry};

/// An interaction slower than this, input to present, or with this much work, is sent at once.
#[doc(hidden)] pub const SLOW_MS: f64 = 1000.0 / 60.0;
/// How often the histograms go out.
#[doc(hidden)] pub const ROLLUP_EVERY: Duration = Duration::from_secs(60);
/// Slow interactions sent per second at most; the rest still count in the rollup.
#[doc(hidden)] pub const SLOW_PER_SECOND: u32 = 10;

/// The `update` span's attribute for each [`Phase`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub const PHASE_NAMES: [&str; PHASES] = ["rune.view_ms", "rune.commit_ms", "rune.layout_ms", "rune.text_ms", "rune.paint_ms", "rune.apply_ms"];

rune_core::tls::thread_local! {
    /// A timed frame is underway on this thread: phases time themselves into `TIMES`.
    #[doc(hidden)] pub static ACTIVE: Cell<bool> = const { Cell::new(false) };
    #[doc(hidden)] pub static TIMES: Cell<[f64; PHASES]> = const { Cell::new([0.0; PHASES]) };
}

/// Whether timing is on in this process.
#[inline(always)]
#[doc(hidden)] pub fn on() -> bool { gate::on() }

/// Whether a timed frame is underway on this thread, so phases should time themselves.
#[inline(always)]
#[doc(hidden)] pub fn active() -> bool {
    #[cfg(target_arch = "wasm32")]
    return false;
    #[cfg(not(target_arch = "wasm32"))]
    ACTIVE.get()
}

/// Phase `phase` of the timed frame took `ms`.
#[doc(hidden)] pub fn add(phase: Phase, ms: f64) {
    let mut row = TIMES.get();
    row[phase as usize] += ms;
    TIMES.set(row);
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    /// A fixed threshold for tests that drive the real runtime: a local `RUNE_PERF_SLOW_MS`
    /// must not change what they measure. Per thread, so tests running in parallel can't see
    /// each other's.
    #[doc(hidden)] pub static SLOW_MS_OVERRIDE: Cell<Option<f64>> = const { Cell::new(None) };
}

/// Fix the slow threshold for the tests on this thread. Production reads the environment.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn force_slow_ms(ms: f64) { SLOW_MS_OVERRIDE.set(Some(ms)); }

#[doc(hidden)] pub fn slow_ms() -> f64 {
    #[cfg(any(test, feature = "test-hooks"))]
    if let Some(ms) = SLOW_MS_OVERRIDE.get() { return ms; }
    static MS: OnceLock<f64> = OnceLock::new();
    *MS.get_or_init(|| rune_core::env::var("RUNE_PERF_SLOW_MS").and_then(|v| v.trim().parse().ok()).filter(|ms: &f64| *ms > 0.0).unwrap_or(SLOW_MS))
}

/// What one input action was, before the frame it lands in is built.
#[doc(hidden)] pub struct Note {
    pub route: Name,
    pub control: Name,
    pub action: &'static str,
    /// Which of a frame's actions names it: a press or key over a scroll over a hover.
    pub rank: u8,
}

/// A slow interaction, as sent.
// Fields are serialized by tooling::interaction::export on non-wasm32 targets.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct Slow {
    pub route: Arc<str>,
    pub control: Arc<str>,
    pub action: &'static str,
    pub arrived: Instant,
    pub frame_start: Instant,
    pub built: Instant,
    pub submitted: Instant,
    pub present: Instant,
    pub handler_ms: f64,
    pub phases: [f64; PHASES],
    pub why: u16,
    pub commits: u32,
    pub shaped: u32,
    pub nodes: usize,
    pub reused: usize,
    /// The keyed subtrees the frame's last commit rebuilt most nodes of, largest first.
    pub rebuilt: Vec<(Arc<str>, usize)>,
    pub cpu_ms: Option<f64>,
    pub cause: Cause,
    pub stacks: Option<Stacks>,
}

/// A slow frame no input caused, as sent.
// Fields are serialized by tooling::interaction::export on non-wasm32 targets.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub struct SlowFrame {
    pub start: Instant,
    pub built: Instant,
    pub why: u16,
    pub nodes: usize,
    pub cause: Cause,
    pub stacks: Stacks,
}

/// One timed frame, from its first input handler until it presents.
#[doc(hidden)] pub struct Timed {
    pub arrived: Instant,
    pub frame_start: Instant,
    pub handler_ms: f64,
    pub note: Note,
    pub why: u16,
    pub commits: u32,
}

/// A window's interaction timing. Lives in the runtime's `perf_warn::Watch`.
#[derive(Default)]
#[doc(hidden)] pub struct Tracker {
    pub names: Names,
    #[doc(hidden)] pub rollup: Rollup,
    #[doc(hidden)] pub rolled_since: Option<Instant>,
    #[doc(hidden)] pub frame: Frame,
    /// Signatures that were slow by the app's doing this session: the watchdog samples them sooner.
    #[doc(hidden)] pub breached: rune_core::fx::FxHashSet<u64>,
    /// The last commit's memo-reused node ranges (start, len), while a frame is timed.
    pub reused: Vec<(usize, usize)>,
    #[doc(hidden)] pub sent: (Option<Instant>, u32),
    /// The thread's CPU clock, raw, when the timed frame began: Windows reads it before it knows
    /// the cycles' rate (the first 20 ms after the process first asks) and converts it once it does.
    #[doc(hidden)] pub cpu_mark: Option<crate::frame::profile::ThreadCpuMark>,
}


/// What finishing a timed frame decided.
#[doc(hidden)] pub struct Finished {
    pub timed: Timed,
    pub cpu_ms: Option<f64>,
    pub stacks: Option<Stacks>,
    pub built: Instant,
    pub phases: [f64; PHASES],
    pub shaped: u32,
    pub submitted: Instant,
    pub present: Instant,
    /// Whose time it took, when it was slow.
    pub cause: Option<Cause>,
    /// Send it as a slow interaction.
    pub slow: bool,
}

impl Tracker {
    /// A frame starts; `queued` when input waits for it. A built frame no host presented
    /// (a bare `Runtime`, a window that skipped drawing) ends at its build.
    #[doc(hidden)] pub fn frame_begins(&mut self, queued: bool) -> Option<Finished> {
        // The frame's CPU counts from 0 at a raw mark, converted when it is built: a reading in
        // milliseconds would be `None` until Windows knows the cycles' rate, and so would the frame's.
        // A second begin while a frame is open keeps that frame's mark, as it keeps its start.
        let keep = matches!(self.frame, Frame::Open { .. });
        let mark = std::cell::Cell::new(None);
        let finished = self.begin_with(queued, slow_ms(), crate::time::now, || {
            mark.set(crate::frame::profile::thread_cpu_mark());
            mark.get().map(|_| 0.0)
        });
        if !keep { self.cpu_mark = mark.get(); }
        finished
    }

    #[doc(hidden)] pub fn begin_with(&mut self, queued: bool, slow_ms: f64, now: impl FnOnce() -> Instant, cpu: impl FnOnce() -> Option<f64>) -> Option<Finished> {
        let finished = match &self.frame {
            Frame::Built(b) => self.finish_with(b.at, None, slow_ms),
            _ => None,
        };
        let now = now();
        let cpu = if queued { cpu() } else { None };
        step(&mut self.frame, Event::Begin { at: now, queued, cpu });
        watchdog::arm();
        finished
    }

    /// Whether `note`'s signature was slow before, so its frame should be sampled sooner.
    #[doc(hidden)] pub fn breached(&self, note: &Note) -> bool {
        !self.breached.is_empty() && self.breached.contains(&rollup::signature(&note.route, &note.control, note.action))
    }

    /// An input action ran its handlers: `at` is when its input arrived, `handler` how long
    /// they took from `started`.
    #[doc(hidden)] pub fn noted(&mut self, note: Note, at: Option<Instant>, started: Instant, handler: Duration) {
        if let Effects::One(Effect::StartPhases) = step(&mut self.frame, Event::Note { note, at, started, handler }) {
            TIMES.set([0.0; PHASES]);
            ACTIVE.set(true);
        }
    }

    /// A commit ran, for `why` (`CommitWhy` bits).
    #[doc(hidden)] pub fn committed(&mut self, why: u16) {
        step(&mut self.frame, Event::Commit(why));
    }

    /// The frame, of `nodes` nodes, is built; `shaped` text runs it shaped. A slow frame no
    /// input caused comes back to send.
    #[doc(hidden)] pub fn built(&mut self, shaped: u32, nodes: usize) -> Option<SlowFrame> {
        let mark = self.cpu_mark;
        self.build_with(shaped, nodes, watchdog::disarm(), slow_ms(), crate::time::now, || {
            mark.and_then(crate::frame::profile::thread_cpu_since).map(|ns| ns / 1e6)
        })
    }

    #[doc(hidden)] pub fn build_with(&mut self, shaped: u32, nodes: usize, stacks: Option<Stacks>, slow_ms: f64, now: impl FnOnce() -> Instant, cpu: impl FnOnce() -> Option<f64>) -> Option<SlowFrame> {
        if !matches!(self.frame, Frame::Open { .. }) {
            let Effects::One(Effect::CheckFrame { start, why }) = step(&mut self.frame, Event::BuildUntimed) else { return None };
            let stacks = stacks?;
            let built = now();
            let work = built.saturating_duration_since(start).as_secs_f64() * 1000.0;
            let cause = cause::cause(work, slow_ms, None, Some(&stacks), overloaded());
            return (work > slow_ms).then_some(SlowFrame { start, built, why, nodes, cause, stacks });
        }
        let event = Event::BuildTimed { at: now(), phases: TIMES.replace([0.0; PHASES]), shaped, cpu: cpu(), stacks };
        if let Effects::One(Effect::StopPhases) = step(&mut self.frame, event) { ACTIVE.set(false); }
        None
    }

    /// The built frame was submitted at `submitted`, to show at `presents_at` when a display
    /// link paced it. Counts it, and says whether to send it as slow.
    #[doc(hidden)] pub fn finish(&mut self, submitted: Instant, presents_at: Option<Instant>) -> Option<Finished> {
        self.finish_with(submitted, presents_at, slow_ms())
    }

    #[doc(hidden)] pub fn finish_with(&mut self, submitted: Instant, presents_at: Option<Instant>, slow_ms: f64) -> Option<Finished> {
        let Effects::One(Effect::Count(counted)) = step(&mut self.frame, Event::Finish) else { return None };
        let Built { timed, at: built, phases, shaped, cpu_ms, stacks } = *counted;
        let submitted = submitted.max(built);
        let present = presents_at.map_or(submitted, |p| p.max(submitted));
        let total = present.saturating_duration_since(timed.arrived).as_secs_f64() * 1000.0;
        let work = submitted.saturating_duration_since(timed.frame_start).as_secs_f64() * 1000.0;
        let over = total > slow_ms || work > slow_ms;
        let cause = over.then(|| cause::cause(work, slow_ms, cpu_ms, stacks.as_ref(), overloaded()));
        let contended = cause == Some(Cause::SchedulerWait);
        let note = &timed.note;
        self.rollup.add(&note.route, &note.control, note.action, total, over && !contended, contended);
        if over && !contended { self.breached.insert(rollup::signature(&note.route, &note.control, note.action)); }
        let slow = over && self.allow(present);
        self.rolled_since.get_or_insert(timed.arrived);
        Some(Finished { timed, built, phases, shaped, submitted, present, cause, slow, cpu_ms, stacks })
    }

    #[doc(hidden)] pub fn allow(&mut self, now: Instant) -> bool {
        match self.sent {
            (Some(at), n) if now.saturating_duration_since(at) < Duration::from_secs(1) => {
                self.sent.1 = n + 1;
                n < SLOW_PER_SECOND
            }
            _ => {
                self.sent = (Some(now), 1);
                true
            }
        }
    }

    /// Sends the histograms when a minute has passed since the last, or `now` regardless.
    #[doc(hidden)] pub fn roll(&mut self, force: bool) {
        let Some(from) = self.rolled_since else { return };
        let to = crate::time::now();
        if self.rollup.is_empty() || (!force && to.saturating_duration_since(from) < ROLLUP_EVERY) { return; }
        export::send(export::Message::Rollup { rolls: self.rollup.take(), from, to });
        self.rolled_since = None;
    }
}

impl Drop for Tracker {
    /// A window closing, or the app quitting, sends what it counted since the last rollup. It
    /// doesn't wait for it to go: a closing window would freeze the app's other windows, and
    /// macOS runs a main thread that just slept on a slower core for its next frames. The app's
    /// event loop [`flush`]es once, as it exits.
    fn drop(&mut self) {
        if self.rolled_since.is_none() { return; }
        self.roll(true);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    #[doc(hidden)] pub static SENT: std::cell::RefCell<Vec<Slow>> = const { std::cell::RefCell::new(Vec::new()) };
    #[doc(hidden)] pub static FRAMES: std::cell::RefCell<Vec<SlowFrame>> = const { std::cell::RefCell::new(Vec::new()) };
    #[doc(hidden)] pub static OVERLOADED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the machine has no core to spare.
#[doc(hidden)] pub fn overloaded() -> bool {
    #[cfg(any(test, feature = "test-hooks"))]
    return OVERLOADED.get();
    #[cfg(not(any(test, feature = "test-hooks")))]
    crate::tooling::perf_warn::runq::overloaded()
}

/// Sends a slow frame no input caused.
#[doc(hidden)] pub fn send_frame(frame: SlowFrame) {
    #[cfg(any(test, feature = "test-hooks"))]
    return FRAMES.with_borrow_mut(|sent| sent.push(frame));
    #[cfg(not(any(test, feature = "test-hooks")))]
    export::send(export::Message::Frame(Box::new(frame)));
}

/// Sends a slow interaction.
#[doc(hidden)] pub fn send(slow: Slow) {
    #[cfg(any(test, feature = "test-hooks"))]
    return SENT.with_borrow_mut(|sent| sent.push(slow));
    #[cfg(not(any(test, feature = "test-hooks")))]
    export::send(export::Message::Slow(Box::new(slow)));
}

/// Waits up to a second for everything queued to reach the collector, before the process exits.
/// Returns at once when nothing was ever sent.
#[doc(hidden)] pub fn flush() {
    if on() { export::flush(Duration::from_secs(1)); }
}
