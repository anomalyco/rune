//! Pure explicit lifecycle state machine for [`super::PerfPanelState`].
//!
//! All lease acquisition/release, frame-gate mutation, timer wakes, and snapshot projections are
//! returned as [`PanelEffect`] values inside [`rune::machine::Effects`] for the caller to run.

use std::rc::Rc;

use rune::time::Instant;

use crate::ui::snapshot::{PanelSnapshot, ProcessMetrics};
use crate::{Capture, ProcessHistory};

mod phase;
mod poll;
mod step;

pub(crate) use phase::pick_frozen_process;
pub use phase::{PUBLISH_INTERVAL, PublishedPhase, WARMUP_INTERVAL};
pub use step::step_lifecycle;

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
    TrailingFlush {
        due_clock: f64,
    },
    IdleSettle {
        due_clock: f64,
    },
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
    Seeded {
        snapshot: Rc<PanelSnapshot>,
        pub_rev: u64,
    },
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
        at: Instant,
        raw_gen: u64,
        fallback_process: Option<ProcessMetrics>,
        fallback_history: Option<Box<ProcessHistory>>,
        frozen_snapshot: Option<Rc<PanelSnapshot>>,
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
