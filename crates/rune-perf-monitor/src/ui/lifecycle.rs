//! Pure explicit lifecycle state machine for [`super::PerfPanelState`].
//!
//! All lease acquisition/release, frame-gate mutation, timer wakes, and snapshot projections are
//! returned as [`PanelEffect`] values inside [`rune::machine::Effects`] for the caller to run.

use std::rc::Rc;
use std::time::Duration;

use rune::machine::Effects;
use rune::time::Instant;

use crate::ui::snapshot::{PanelSnapshot, ProcessMetrics, ProcessStatus};
use crate::{Activity, Capture, ProcessHistory};

/// Faster initial publication ceiling (`4 Hz`) while awaiting the first frame or memory sample.
pub const WARMUP_INTERVAL: Duration = Duration::from_millis(250);

/// Steady-state scalar publication ceiling (`1 Hz`). Live GPU bar charts still repaint inside
/// `El::shape_with_rev` on every real `Drawn` frame via the passive `drawn_gen` cell.
pub const PUBLISH_INTERVAL: Duration = Duration::from_millis(1_000);

const WARMUP_TRAILING_SECS: f64 = 0.25;
const TRAILING_FLUSH_SECS: f64 = 1.0;
const IDLE_SETTLE_SECS: f64 = 2.15;

/// Docked presentation layout of [`super::PerfPanel`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PerfLayout {
    /// Chromeless `46 pt` horizontal seismograph strip (default on open).
    #[default]
    BottomTape,
    /// Expanded `224 pt` 3-column bottom instrument deck.
    BottomFull,
    /// Chromeless `52 pt` vertical seismograph wall strip.
    RightTape,
    /// Expanded `300..340 pt` stacked vertical right panel.
    RightFull,
}

impl PerfLayout {
    /// Cycles through all four layouts: `BottomTape -> BottomFull -> RightTape -> RightFull`.
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::BottomTape => Self::BottomFull,
            Self::BottomFull => Self::RightTape,
            Self::RightTape => Self::RightFull,
            Self::RightFull => Self::BottomTape,
        }
    }

    /// Toggles between compact tape and expanded full mode on the same window edge.
    #[inline]
    pub const fn toggle_compact(self) -> Self {
        match self {
            Self::BottomTape => Self::BottomFull,
            Self::BottomFull => Self::BottomTape,
            Self::RightTape => Self::RightFull,
            Self::RightFull => Self::RightTape,
        }
    }

    /// Moves the panel between bottom and right edges while preserving compact vs full density.
    #[inline]
    pub const fn toggle_edge(self) -> Self {
        match self {
            Self::BottomTape => Self::RightTape,
            Self::RightTape => Self::BottomTape,
            Self::BottomFull => Self::RightFull,
            Self::RightFull => Self::BottomFull,
        }
    }

    /// Returns `true` for [`Self::BottomTape`] and [`Self::RightTape`].
    #[inline]
    pub const fn is_compact(self) -> bool {
        matches!(self, Self::BottomTape | Self::RightTape)
    }

    /// Returns `true` for [`Self::BottomTape`] and [`Self::BottomFull`].
    #[inline]
    pub const fn is_bottom(self) -> bool {
        matches!(self, Self::BottomTape | Self::BottomFull)
    }

    /// Returns `true` for [`Self::RightTape`] and [`Self::RightFull`].
    #[inline]
    pub const fn is_right(self) -> bool {
        matches!(self, Self::RightTape | Self::RightFull)
    }

    /// Human-readable layout label.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::BottomTape => "Bottom tape",
            Self::BottomFull => "Bottom full",
            Self::RightTape => "Right tape",
            Self::RightFull => "Right full",
        }
    }
}

/// Shared monotonic revision counters carried across `Hidden <-> Visible` transitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LifecycleCounters {
    pub last_capture: Capture,
    pub last_raw_gen: u64,
    pub last_proc_rev: u64,
    pub win_rev: u64,
    pub pub_rev: u64,
}

impl Default for LifecycleCounters {
    fn default() -> Self {
        Self {
            last_capture: Capture::Live,
            last_raw_gen: 0,
            last_proc_rev: u64::MAX,
            win_rev: 0,
            pub_rev: 0,
        }
    }
}

/// Reason a visible monitor must publish immediately on the next poll inside the `1 Hz` ceiling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ControlSync {
    #[default]
    Clean,
    ActivityOnly,
    NeedsPublish,
}

/// Non-rearming trailing-flush and idle-settle wake state while [`PanelLifecycle::Visible`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum IdleTimer {
    #[default]
    Quiet,
    TrailingFlush { due_clock: f64 },
    IdleSettle { due_clock: f64 },
}

/// Whether a visible panel holds a live process memory lease or retains a frozen process snapshot.
#[derive(Clone, Debug)]
pub enum CaptureLease {
    Live,
    Frozen {
        retained_process: ProcessMetrics,
        retained_history: Option<Box<ProcessHistory>>,
    },
}

/// Explicit warmup vs steady scalar publication phase while [`PanelLifecycle::Visible`].
#[derive(Clone, Debug)]
pub enum PublishedPhase {
    /// Opened cleanly, awaiting first snapshot publish (`250 ms` warmup ceiling).
    Initial,
    /// Published at least once, still missing first frame or OS memory sample (`250 ms` ceiling).
    Warming { snapshot: Rc<PanelSnapshot>, at: Instant, at_clock: f64 },
    /// Both frame data and non-waiting process status are available (`1000 ms` steady ceiling).
    Steady { snapshot: Rc<PanelSnapshot>, at: Instant, at_clock: f64 },
}

impl PublishedPhase {
    fn from_snapshot(snapshot: Rc<PanelSnapshot>, at: Instant, at_clock: f64) -> Self {
        let warming =
            !snapshot.window.has_frames() || snapshot.process.status == ProcessStatus::Waiting;
        if warming {
            Self::Warming { snapshot, at, at_clock }
        } else {
            Self::Steady { snapshot, at, at_clock }
        }
    }

    /// Borrowed published snapshot, if any.
    pub fn snapshot(&self) -> Option<&Rc<PanelSnapshot>> {
        match self {
            Self::Initial => None,
            Self::Warming { snapshot, .. } | Self::Steady { snapshot, .. } => Some(snapshot),
        }
    }

    /// Returns `true` during [`Self::Initial`] or [`Self::Warming`].
    #[inline]
    pub const fn is_warming(&self) -> bool {
        matches!(self, Self::Initial | Self::Warming { .. })
    }

    /// Returns `true` once in [`Self::Steady`].
    #[inline]
    pub const fn is_steady(&self) -> bool {
        matches!(self, Self::Steady { .. })
    }

    fn interval_elapsed(&self, now: Instant) -> bool {
        match self {
            Self::Initial => true,
            Self::Warming { at, .. } => now.saturating_duration_since(*at) >= WARMUP_INTERVAL,
            Self::Steady { at, .. } => now.saturating_duration_since(*at) >= PUBLISH_INTERVAL,
        }
    }

    fn ceil_rose(&self, ceil_ms: f32) -> bool {
        self.snapshot()
            .and_then(|s| s.window.ceil_ms)
            .is_some_and(|prev| ceil_ms.is_finite() && ceil_ms > prev)
    }

    fn trailing_due_clock(&self, clock: f64) -> f64 {
        match self {
            Self::Initial => clock + WARMUP_TRAILING_SECS,
            Self::Warming { at_clock, .. } => (at_clock + WARMUP_TRAILING_SECS).max(clock + 1e-3),
            Self::Steady { at_clock, .. } => (at_clock + TRAILING_FLUSH_SECS).max(clock + 1e-3),
        }
    }
}

fn pick_frozen_process(
    published: &PublishedPhase,
    fallback: Option<ProcessMetrics>,
) -> ProcessMetrics {
    match (published.snapshot().map(|s| &s.process), fallback) {
        (Some(prev), Some(fresh))
            if fresh.revision > prev.revision
                && (fresh.status != ProcessStatus::Waiting
                    || prev.status == ProcessStatus::Waiting) =>
        {
            fresh
        }
        (Some(prev), _) => prev.clone(),
        (None, Some(fresh)) => fresh,
        (None, None) => ProcessMetrics::empty(),
    }
}

/// Explicit per-window lifecycle state machine for [`PerfPanelState`].
#[derive(Clone, Debug)]
pub enum PanelLifecycle {
    /// Hidden or closed: zero active [`SamplingLease`], disabled [`FrameGate`], zero wakes.
    Hidden {
        retained: Option<Rc<PanelSnapshot>>,
        retained_history: Option<Box<ProcessHistory>>,
        counters: LifecycleCounters,
    },
    /// Actively visible inside a window slot.
    Visible {
        capture_lease: CaptureLease,
        timer: IdleTimer,
        published: PublishedPhase,
        control_sync: ControlSync,
        counters: LifecycleCounters,
    },
    /// Deterministic frozen snapshot installed for headless previews/scenes (zero leases/wakes).
    Seeded { snapshot: Rc<PanelSnapshot>, pub_rev: u64 },
}

impl Default for PanelLifecycle {
    fn default() -> Self {
        Self::Hidden {
            retained: None,
            retained_history: None,
            counters: LifecycleCounters::default(),
        }
    }
}

/// Pure event fed to [`step_lifecycle`].
#[derive(Clone, Debug)]
pub enum PanelEvent {
    Hide {
        fallback_history: Option<Box<ProcessHistory>>,
    },
    Close,
    Rest,
    ControlApplied {
        capture_after: Capture,
        fallback_process: Option<ProcessMetrics>,
        fallback_history: Option<Box<ProcessHistory>>,
    },
    Poll {
        displayed: bool,
        app_changed: bool,
        clock: f64,
        now: Instant,
        capture: Capture,
        raw_gen: u64,
        ceil_ms: f32,
        proc_rev: u64,
        fallback_process: Option<ProcessMetrics>,
        fallback_history: Option<Box<ProcessHistory>>,
    },
    Published {
        snapshot: Rc<PanelSnapshot>,
        now: Instant,
        clock: f64,
        raw_gen: u64,
        win_rev: u64,
        has_new_win: bool,
        settle_due: bool,
        self_only_draw: bool,
    },
    SettleNoChange,
    InstallSeeded(Rc<PanelSnapshot>),
}

/// Pure side effect returned by [`step_lifecycle`] for the caller to execute.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelEffect {
    SetGateVisible(bool),
    AcquireLease,
    DropLease,
    NoteRest,
    Publish {
        next_win_rev: u64,
        has_new_win: bool,
        settle_due: bool,
        only_settle: bool,
        self_only_draw: bool,
    },
    WakeAt(f64),
    CancelWake,
    SuppressNextSelfDraw,
}

/// Advances [`PanelLifecycle`] without performing I/O, timers, or lease mutation inline.
pub fn step_lifecycle(state: &mut PanelLifecycle, event: PanelEvent) -> Effects<PanelEffect> {
    let mut fx = Effects::none();
    match (std::mem::take(state), event) {
        (PanelLifecycle::Seeded { pub_rev, .. }, PanelEvent::InstallSeeded(next)) => {
            *state =
                PanelLifecycle::Seeded { snapshot: next, pub_rev: pub_rev.wrapping_add(1).max(1) };
        }
        (prev, PanelEvent::InstallSeeded(next)) => {
            let next_rev = match &prev {
                PanelLifecycle::Hidden { counters, .. }
                | PanelLifecycle::Visible { counters, .. } => {
                    counters.pub_rev.wrapping_add(1).max(1)
                }
                PanelLifecycle::Seeded { pub_rev, .. } => pub_rev.wrapping_add(1).max(1),
            };
            if let PanelLifecycle::Visible { timer, .. } = &prev {
                fx.push(PanelEffect::SetGateVisible(false));
                fx.push(PanelEffect::DropLease);
                if *timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
            }
            *state = PanelLifecycle::Seeded { snapshot: next, pub_rev: next_rev };
        }
        (PanelLifecycle::Seeded { .. }, PanelEvent::Close | PanelEvent::Hide { .. }) => {
            *state = PanelLifecycle::default();
        }
        (seeded @ PanelLifecycle::Seeded { .. }, _) => {
            *state = seeded;
        }
        (
            PanelLifecycle::Hidden { retained, retained_history, counters },
            PanelEvent::Hide { .. },
        ) => {
            *state = PanelLifecycle::Hidden { retained, retained_history, counters };
        }
        (
            PanelLifecycle::Visible { capture_lease, timer, published, counters, .. },
            PanelEvent::Hide { fallback_history },
        ) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen { retained_history, .. } => retained_history,
                CaptureLease::Live => fallback_history,
            };
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (PanelLifecycle::Hidden { retained, counters, .. }, PanelEvent::Close) => {
            *state = PanelLifecycle::Hidden { retained, retained_history: None, counters };
        }
        (PanelLifecycle::Visible { timer, published, counters, .. }, PanelEvent::Close) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history: None,
                counters,
            };
        }
        (hidden @ PanelLifecycle::Hidden { .. }, PanelEvent::Rest) => {
            *state = hidden;
        }
        (
            PanelLifecycle::Visible { capture_lease, timer, published, control_sync, counters },
            PanelEvent::Rest,
        ) => {
            if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                *state = PanelLifecycle::Visible {
                    capture_lease,
                    timer,
                    published,
                    control_sync,
                    counters,
                };
            } else {
                fx.push(PanelEffect::NoteRest);
                if timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
                let next_sync = match control_sync {
                    ControlSync::NeedsPublish => ControlSync::NeedsPublish,
                    ControlSync::Clean | ControlSync::ActivityOnly => ControlSync::ActivityOnly,
                };
                // Never schedule a wake from `on_rest`; wait for a real user wake.
                *state = PanelLifecycle::Visible {
                    capture_lease,
                    timer: IdleTimer::Quiet,
                    published,
                    control_sync: next_sync,
                    counters,
                };
            }
        }
        (
            PanelLifecycle::Hidden { retained, retained_history, mut counters },
            PanelEvent::ControlApplied { capture_after, .. },
        ) => {
            counters.last_capture = capture_after;
            let retained_history =
                if capture_after == Capture::Frozen { retained_history } else { None };
            *state = PanelLifecycle::Hidden { retained, retained_history, counters };
        }
        (
            PanelLifecycle::Visible { mut capture_lease, timer, published, mut counters, .. },
            PanelEvent::ControlApplied { capture_after, fallback_process, fallback_history },
        ) => {
            counters.last_capture = capture_after;
            if capture_after == Capture::Frozen {
                if matches!(capture_lease, CaptureLease::Live) {
                    let retained_process = pick_frozen_process(&published, fallback_process);
                    capture_lease = CaptureLease::Frozen {
                        retained_process,
                        retained_history: fallback_history,
                    };
                    fx.push(PanelEffect::DropLease);
                }
            } else if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                capture_lease = CaptureLease::Live;
                fx.push(PanelEffect::AcquireLease);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync: ControlSync::NeedsPublish,
                counters,
            };
        }
        (
            PanelLifecycle::Hidden { retained, retained_history, counters },
            PanelEvent::Poll { displayed: false, .. },
        ) => {
            *state = PanelLifecycle::Hidden { retained, retained_history, counters };
        }
        (
            PanelLifecycle::Visible { capture_lease, timer, published, counters, .. },
            PanelEvent::Poll { displayed: false, fallback_history, .. },
        ) => {
            fx.push(PanelEffect::SetGateVisible(false));
            fx.push(PanelEffect::DropLease);
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            let retained_history = match capture_lease {
                CaptureLease::Frozen { retained_history, .. } => retained_history,
                CaptureLease::Live => fallback_history,
            };
            *state = PanelLifecycle::Hidden {
                retained: published.snapshot().cloned(),
                retained_history,
                counters,
            };
        }
        (
            PanelLifecycle::Hidden { retained, retained_history, mut counters },
            PanelEvent::Poll {
                displayed: true,
                capture,
                fallback_process,
                fallback_history,
                ..
            },
        ) => {
            fx.push(PanelEffect::SetGateVisible(true));
            counters.last_capture = capture;
            let capture_lease = if capture == Capture::Frozen {
                let retained_process = retained
                    .as_ref()
                    .map(|s| s.process.clone())
                    .or(fallback_process)
                    .unwrap_or_else(ProcessMetrics::empty);
                CaptureLease::Frozen {
                    retained_process,
                    retained_history: retained_history.or(fallback_history),
                }
            } else {
                fx.push(PanelEffect::AcquireLease);
                CaptureLease::Live
            };
            let next_win_rev = counters.win_rev.wrapping_add(1);
            fx.push(PanelEffect::Publish {
                next_win_rev,
                has_new_win: true,
                settle_due: false,
                only_settle: false,
                self_only_draw: false,
            });
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published: PublishedPhase::Initial,
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PanelLifecycle::Visible {
                mut capture_lease,
                mut timer,
                published,
                control_sync,
                mut counters,
            },
            PanelEvent::Poll {
                displayed: true,
                app_changed,
                clock,
                now,
                capture,
                raw_gen,
                ceil_ms,
                proc_rev,
                fallback_process,
                fallback_history,
            },
        ) => {
            let trigger_fired =
                counters.last_capture == Capture::ArmedTrigger && capture == Capture::Frozen;
            counters.last_capture = capture;

            if capture == Capture::Frozen {
                if matches!(capture_lease, CaptureLease::Live) {
                    let retained_process = pick_frozen_process(&published, fallback_process);
                    capture_lease = CaptureLease::Frozen {
                        retained_process,
                        retained_history: fallback_history,
                    };
                    fx.push(PanelEffect::DropLease);
                }
            } else if matches!(capture_lease, CaptureLease::Frozen { .. }) {
                capture_lease = CaptureLease::Live;
                fx.push(PanelEffect::AcquireLease);
            }

            let effective_proc_rev = match &capture_lease {
                CaptureLease::Live => proc_rev,
                CaptureLease::Frozen { retained_process, .. } => retained_process.revision,
            };
            let has_new_win = raw_gen != counters.last_raw_gen;
            let has_new_proc = effective_proc_rev != counters.last_proc_rev;
            let interval_ok = published.interval_elapsed(now);
            let ceil_rose = published.ceil_rose(ceil_ms);
            let trailing_due = matches!(
                timer,
                IdleTimer::TrailingFlush { due_clock } if clock + 1e-6 >= due_clock
            );
            let settle_due = matches!(
                timer,
                IdleTimer::IdleSettle { due_clock } if clock + 1e-6 >= due_clock
            );
            let control_dirty = control_sync == ControlSync::NeedsPublish;
            let activity_dirty = control_sync == ControlSync::ActivityOnly;
            let immediate = matches!(published, PublishedPhase::Initial)
                || control_dirty
                || trigger_fired
                || ceil_rose;
            let should_publish = immediate
                || activity_dirty
                || ((has_new_win || has_new_proc) && interval_ok)
                || trailing_due
                || settle_due;

            if should_publish {
                let bump_win_rev = immediate || has_new_win;
                let next_win_rev =
                    if bump_win_rev { counters.win_rev.wrapping_add(1) } else { counters.win_rev };
                let only_settle = (settle_due || trailing_due)
                    && !immediate
                    && !activity_dirty
                    && !has_new_win
                    && !has_new_proc;
                fx.push(PanelEffect::Publish {
                    next_win_rev,
                    has_new_win,
                    settle_due,
                    only_settle,
                    self_only_draw: !app_changed,
                });
            } else if (has_new_win || (has_new_proc && published.is_warming()))
                && !interval_ok
                && capture != Capture::Frozen
                && !matches!(timer, IdleTimer::TrailingFlush { .. })
            {
                let due_clock = published.trailing_due_clock(clock);
                fx.push(PanelEffect::WakeAt(due_clock));
                timer = IdleTimer::TrailingFlush { due_clock };
            }

            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published,
                control_sync,
                counters,
            };
        }
        (
            PanelLifecycle::Visible { capture_lease, timer: prev_timer, mut counters, .. },
            PanelEvent::Published {
                snapshot,
                now,
                clock,
                raw_gen,
                win_rev,
                has_new_win,
                settle_due,
                self_only_draw,
            },
        ) => {
            let next_activity = snapshot.window.activity;
            let next_capture = snapshot.window.capture;
            let has_frames = snapshot.window.has_frames();
            counters.win_rev = win_rev;
            counters.last_raw_gen = raw_gen;
            counters.last_proc_rev = snapshot.process.revision;
            counters.pub_rev = counters.pub_rev.wrapping_add(1);

            let needs_settle = next_capture != Capture::Frozen
                && match next_activity {
                    Activity::Active { .. } | Activity::PhantomWake { .. } => true,
                    Activity::Unknown => has_frames || has_new_win,
                    Activity::Rest => !settle_due,
                    Activity::Idle => false,
                };
            let timer = if needs_settle {
                match prev_timer {
                    IdleTimer::IdleSettle { due_clock } if due_clock > clock + 1e-6 => {
                        IdleTimer::IdleSettle { due_clock }
                    }
                    _ => {
                        let due_clock = clock + IDLE_SETTLE_SECS;
                        fx.push(PanelEffect::WakeAt(due_clock));
                        IdleTimer::IdleSettle { due_clock }
                    }
                }
            } else {
                if prev_timer != IdleTimer::Quiet {
                    fx.push(PanelEffect::CancelWake);
                }
                IdleTimer::Quiet
            };
            if self_only_draw {
                fx.push(PanelEffect::SuppressNextSelfDraw);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer,
                published: PublishedPhase::from_snapshot(snapshot, now, clock),
                control_sync: ControlSync::Clean,
                counters,
            };
        }
        (
            PanelLifecycle::Visible { capture_lease, timer, published, control_sync, counters },
            PanelEvent::SettleNoChange,
        ) => {
            if timer != IdleTimer::Quiet {
                fx.push(PanelEffect::CancelWake);
            }
            *state = PanelLifecycle::Visible {
                capture_lease,
                timer: IdleTimer::Quiet,
                published,
                control_sync,
                counters,
            };
        }
        (other, PanelEvent::Published { .. } | PanelEvent::SettleNoChange) => {
            *state = other;
        }
    }
    fx
}

