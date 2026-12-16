//! What each window and overlay surface asked for, drew and missed, as totals and per-second
//! rates. A surface that keeps failing to get drawables, or redraws unpaced, hundreds of times
//! a second for more than two seconds is a bug (it spins a core and, on wgpu 30.0.1, leaks a
//! texture id per failed acquisition), so the meter says so once, in release builds too.

use rune_core::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use rune_core::machine::Effects;
/// Surface-acquisition failure category recorded by [`SurfaceMeter::failed`].
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceFailure {
    Occluded,
    Timeout,
    Outdated,
}

/// Counts of one surface's frame work.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SurfaceCounts {
    /// Frames the host set out to draw while shown, once its display link (if running) gave it
    /// the frame.
    pub redraws: u64,
    /// Redraws that waited for nothing: no display tick, vsync, timer or event came first.
    pub unpaced: u64,
    /// Frames presented.
    pub presents: u64,
    /// Acquisitions skipped because the surface was known to be occluded, so wgpu was never asked.
    pub skipped: u64,
    /// `get_current_texture` calls that gave no drawable: occluded.
    pub occluded: u64,
    /// ...timed out, or failed some other passing way.
    pub timeouts: u64,
    /// ...outdated or lost, after reconfiguring.
    pub outdated: u64,
    /// Event-loop turns while the surface's host lived.
    pub turns: u64,
    /// Turns a deadline or poll started, rather than an event.
    pub wakes: u64,
    /// Successful `wgpu::Surface::configure` calls on this surface.
    pub configures: u64,
}

impl SurfaceCounts {
    /// Every `get_current_texture` call that gave no drawable.
    pub fn failed(&self) -> u64 {
        self.occluded
            .saturating_add(self.timeouts)
            .saturating_add(self.outdated)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn since(&self, earlier: &SurfaceCounts) -> SurfaceCounts {
        SurfaceCounts {
            redraws: self.redraws.saturating_sub(earlier.redraws),
            unpaced: self.unpaced.saturating_sub(earlier.unpaced),
            presents: self.presents.saturating_sub(earlier.presents),
            skipped: self.skipped.saturating_sub(earlier.skipped),
            occluded: self.occluded.saturating_sub(earlier.occluded),
            timeouts: self.timeouts.saturating_sub(earlier.timeouts),
            outdated: self.outdated.saturating_sub(earlier.outdated),
            turns: self.turns.saturating_sub(earlier.turns),
            wakes: self.wakes.saturating_sub(earlier.wakes),
            configures: self.configures.saturating_sub(earlier.configures),
        }
    }

    /// Per second over `secs`, rounded.
    #[cfg(not(target_arch = "wasm32"))]
    fn per(&self, secs: f64) -> SurfaceCounts {
        if !secs.is_finite() || secs <= 0.0 {
            return SurfaceCounts::default();
        }
        let r = |n: u64| {
            let ratio = n as f64 / secs;
            if !ratio.is_finite() {
                u64::MAX
            } else {
                ratio.clamp(0.0, u64::MAX as f64).round() as u64
            }
        };
        SurfaceCounts {
            redraws: r(self.redraws),
            unpaced: r(self.unpaced),
            presents: r(self.presents),
            skipped: r(self.skipped),
            occluded: r(self.occluded),
            timeouts: r(self.timeouts),
            outdated: r(self.outdated),
            turns: r(self.turns),
            wakes: r(self.wakes),
            configures: r(self.configures),
        }
    }
}

/// What paces a surface's frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Pacing {
    /// Not drawing: idle, hidden or occluded.
    #[default]
    Idle,
    /// A running display link (macOS).
    DisplayLink,
    /// Moving without vsync or a display link: a frame-interval timer paces it on macOS when no
    /// display link is running, or the surface opted out via `App::vsync(false)` on Windows/Linux.
    Unpaced,
    /// The present queue paces it (platforms without a display link).
    Vsync,
    /// The display link couldn't be made (every display asleep, say); CoreVideo's status.
    Failed(i32),
}

impl std::fmt::Display for Pacing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Pacing::Idle => f.write_str("idle"),
            Pacing::DisplayLink => f.write_str("display link"),
            Pacing::Unpaced => f.write_str("unpaced"),
            Pacing::Vsync => f.write_str("vsync"),
            Pacing::Failed(status) => write!(f, "display link failed ({status})"),
        }
    }
}

/// One surface's frame counts: `WindowHandle::surface_stats`, `OverlayHandle::surface_stats`
/// and `Runtime::surface_stats`. Totals and pacing are current; rates roll over once a second.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct SurfaceStats {
    /// The window's key, or the overlay's name.
    pub name: String,
    pub totals: SurfaceCounts,
    /// Over the last second the surface was busy; zero once it has rested two seconds.
    pub per_second: SurfaceCounts,
    pub pacing: Pacing,
    published: Option<Instant>,
}

impl SurfaceStats {
    /// Rates older than two seconds describe a surface that has since gone quiet.
    #[doc(hidden)]
    pub fn aged(mut self, now: Instant) -> Self {
        if self
            .published
            .is_none_or(|at| now.saturating_duration_since(at) > STALE)
        {
            self.per_second = SurfaceCounts::default();
        }
        self
    }

    /// One line: `main: 120 presents/s, 0 failed/s (...), pacing: display link`.
    pub fn summary(&self) -> String {
        SummaryDisplay(self).to_string()
    }
}

/// Zero-allocation [`std::fmt::Display`] adapter for [`SurfaceStats::summary`].
struct SummaryDisplay<'a>(&'a SurfaceStats);

impl std::fmt::Display for SummaryDisplay<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let stats = self.0;
        let (t, r) = (&stats.totals, &stats.per_second);
        write!(
            f,
            "{}: {} redraws/s ({} unpaced), {} presents/s, {} failed acquires/s (occluded {}, timeout {}, outdated {}), {} skipped/s, {} loop turns/s ({} wakes); totals {} presents, {} failed, {} skipped, {} configures; pacing: {}",
            stats.name,
            r.redraws,
            r.unpaced,
            r.presents,
            r.failed(),
            r.occluded,
            r.timeouts,
            r.outdated,
            r.skipped,
            r.turns,
            r.wakes,
            t.presents,
            t.failed(),
            t.skipped,
            t.configures,
            stats.pacing,
        )
    }
}

/// A surface with more failed acquisitions or unpaced redraws a second than this is spinning:
/// above any display's refresh rate.
#[cfg(not(target_arch = "wasm32"))]
const SPIN_RATE: u64 = 400;
/// Seconds in a row over `SPIN_RATE` before the meter says so.
#[cfg(not(target_arch = "wasm32"))]
const SPIN_SECONDS: u32 = 2;
#[cfg(not(target_arch = "wasm32"))]
const WINDOW: Duration = Duration::from_secs(1);
const STALE: Duration = Duration::from_secs(2);

/// Counts one surface's frames, rolls them into per-second rates and publishes them.
#[cfg(not(target_arch = "wasm32"))]
pub struct SurfaceMeter {
    name: String,
    totals: SurfaceCounts,
    /// `totals` when the current one-second window began.
    base: SurfaceCounts,
    started: Instant,
    pacing: Pacing,
    /// A timer or event came since the last redraw.
    waited: bool,
    spin: Spin,
    shared: Arc<Mutex<SurfaceStats>>,
}

/// Whether the surface is spinning, by whole one-second windows.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spin {
    /// The last window was under `SPIN_RATE`, or none has rolled.
    Calm,
    /// `seconds` windows in a row over `SPIN_RATE`, fewer than `SPIN_SECONDS`.
    Hot { seconds: u32 },
    /// The meter said so; it never says so again.
    Warned,
}

/// A one-second window rolled over, `spinning` when its rates were over `SPIN_RATE`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
struct Rolled {
    spinning: bool,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SpinEffect {
    /// Say the surface has spun for `seconds`.
    Warn { seconds: u32 },
}

#[cfg(not(target_arch = "wasm32"))]
fn step(spin: &mut Spin, event: Rolled) -> Effects<SpinEffect> {
    let seconds = match *spin {
        Spin::Warned => return Effects::none(),
        Spin::Calm => 0,
        Spin::Hot { seconds } => seconds,
    };
    // A long quiet window averages low, which also ends a hot streak.
    let seconds = if event.spinning { seconds + 1 } else { 0 };
    if seconds >= SPIN_SECONDS {
        *spin = Spin::Warned;
        return Effects::one(SpinEffect::Warn { seconds });
    }
    *spin = if seconds == 0 {
        Spin::Calm
    } else {
        Spin::Hot { seconds }
    };
    Effects::none()
}

#[cfg(not(target_arch = "wasm32"))]
impl SurfaceMeter {
    pub fn new(name: &str, shared: Arc<Mutex<SurfaceStats>>) -> Self {
        // Reuses the shared stats' existing `name` buffer (a renamed or re-created meter).
        name.clone_into(&mut rune_core::sync::lock_unpoisoned(&shared).name);
        Self {
            name: name.to_owned(),
            totals: SurfaceCounts::default(),
            base: SurfaceCounts::default(),
            started: rune_core::time::now(),
            pacing: Pacing::Idle,
            waited: false,
            spin: Spin::Calm,
            shared,
        }
    }

    /// Window key or overlay name associated with this surface meter, if non-empty.
    #[doc(hidden)]
    pub fn name(&self) -> Option<&str> {
        (!self.name.is_empty()).then_some(self.name.as_str())
    }

    pub fn shared(&self) -> Arc<Mutex<SurfaceStats>> {
        self.shared.clone()
    }
    #[doc(hidden)]
    pub fn started(&self) -> Instant {
        self.started
    }
    #[doc(hidden)]
    pub fn tick_at(&mut self, now: Instant) -> Option<String> {
        self.tick(now)
    }
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn totals(&self) -> SurfaceCounts {
        self.totals
    }

    /// A redraw. `paced` when a display tick or vsync paces it; otherwise it's unpaced unless
    /// a timer or event (`waited`) came since the last one.
    pub fn redraw(&mut self, paced: bool) {
        self.totals.redraws += 1;
        if !paced && !self.waited {
            self.totals.unpaced += 1;
        }
        self.waited = false;
        self.tick(rune_core::time::now());
    }

    /// An event the surface's host handled, which may ask for the next redraw.
    pub fn waited(&mut self) {
        self.waited = true;
    }

    pub fn presented(&mut self) {
        self.totals.presents += 1;
        self.tick(rune_core::time::now());
    }

    /// Records a successful `wgpu::Surface::configure` call on this surface.
    pub fn configured(&mut self) {
        self.totals.configures += 1;
        self.tick(rune_core::time::now());
    }

    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub fn skipped(&mut self) {
        self.totals.skipped += 1;
        self.tick(rune_core::time::now());
    }

    pub fn failed(&mut self, failure: SurfaceFailure) {
        match failure {
            SurfaceFailure::Occluded => self.totals.occluded += 1,
            SurfaceFailure::Timeout => self.totals.timeouts += 1,
            SurfaceFailure::Outdated => self.totals.outdated += 1,
        }
        self.tick(rune_core::time::now());
    }

    /// An event-loop turn, `woke` by a deadline or poll rather than an event. A deadline that
    /// was still ahead when the loop slept (`waited`) paces the redraw it asks for.
    pub fn turn(&mut self, woke: bool, waited: bool) {
        self.totals.turns += 1;
        if woke {
            self.totals.wakes += 1;
        }
        self.waited |= waited;
        self.tick(rune_core::time::now());
    }

    pub fn set_pacing(&mut self, pacing: Pacing) {
        self.pacing = pacing;
        rune_core::sync::lock_unpoisoned(&self.shared).pacing = pacing;
    }

    /// Publishes the totals, and rolls the rates over once a second has passed; the spin
    /// warning, if this roll is it.
    fn tick(&mut self, now: Instant) -> Option<String> {
        let elapsed = now.saturating_duration_since(self.started);
        let (warn_snapshot, effects) = {
            let mut stats = rune_core::sync::lock_unpoisoned(&self.shared);
            stats.totals = self.totals;
            if elapsed < WINDOW {
                return None;
            }
            stats.per_second = self.totals.since(&self.base).per(elapsed.as_secs_f64());
            stats.published = Some(now);
            let rates = stats.per_second;
            let effects = step(
                &mut self.spin,
                Rolled {
                    spinning: rates.failed() > SPIN_RATE || rates.unpaced > SPIN_RATE,
                },
            );
            let warn_snapshot = (!effects.is_empty()).then(|| stats.clone());
            (warn_snapshot, effects)
        };
        self.base = self.totals;
        self.started = now;
        let mut warned = None;
        if let Some(snapshot) = warn_snapshot {
            for effect in effects {
                let SpinEffect::Warn { seconds } = effect;
                warned = Some(emit_spin_warning(seconds, &snapshot));
            }
        }
        warned
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cold]
#[inline(never)]
fn emit_spin_warning(seconds: u32, stats: &SurfaceStats) -> String {
    let warning = format!(
        "rune: surface has spun for {seconds} s, a bug in Rune: {}",
        SummaryDisplay(stats)
    );
    eprintln!("{warning}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Surface,
        rune_core::diagnostic::DiagnosticSeverity::Error,
        rune_core::diagnostic::DiagnosticCode::SurfaceSpinDetected,
        (!stats.name.is_empty()).then_some(stats.name.as_str()),
        &warning,
    );
    warning
}

/// The published stats, with rates zeroed once they are stale.
pub fn read(shared: &Mutex<SurfaceStats>) -> SurfaceStats {
    let snapshot = rune_core::sync::lock_unpoisoned(shared).clone();
    snapshot.aged(rune_core::time::now())
}

#[cfg(test)]
#[path = "surface_stats_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "surface_stats_walk_tests.rs"]
mod walk_tests;
