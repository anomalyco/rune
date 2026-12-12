//! Warmup vs steady publication phase carried by [`super::PanelLifecycle::Visible`].

use std::rc::Rc;
use std::time::Duration;

use rune::time::Instant;

use crate::ui::snapshot::{PanelSnapshot, ProcessMetrics, ProcessStatus};

/// Faster initial publication ceiling (`4 Hz`) while awaiting the first frame or memory sample.
pub const WARMUP_INTERVAL: Duration = Duration::from_millis(250);

/// Steady-state scalar publication ceiling (`1 Hz`). Live GPU bar charts repaint inside
/// `El::shape_with_rev` via the passive `drawn_gen` cell, paced to ~`30 Hz`
/// (`LIVE_CHART_PACE`, `33 ms`) during continuous high-refresh drawing while updating immediately
/// on the first frame, ceiling step-up, clear/resume, freeze, and publish flush.
pub const PUBLISH_INTERVAL: Duration = Duration::from_millis(1_000);

const WARMUP_TRAILING_SECS: f64 = 0.25;
const TRAILING_FLUSH_SECS: f64 = 1.0;

/// Explicit warmup vs steady scalar publication phase while [`PanelLifecycle::Visible`](super::PanelLifecycle::Visible).
#[derive(Clone, Debug)]
pub enum PublishedPhase {
    /// Opened cleanly, awaiting first snapshot publish (`250 ms` warmup ceiling).
    Initial,
    /// Published at least once, still missing first frame or OS memory sample (`250 ms` ceiling).
    Warming {
        snapshot: Rc<PanelSnapshot>,
        at: Instant,
        at_clock: f64,
    },
    /// Both frame data and non-waiting process status are available (`1000 ms` steady ceiling).
    Steady {
        snapshot: Rc<PanelSnapshot>,
        at: Instant,
        at_clock: f64,
    },
}

impl PublishedPhase {
    pub(super) fn from_snapshot(snapshot: Rc<PanelSnapshot>, at: Instant, at_clock: f64) -> Self {
        let warming =
            !snapshot.window.has_frames() || snapshot.process.status == ProcessStatus::Waiting;
        if warming {
            Self::Warming {
                snapshot,
                at,
                at_clock,
            }
        } else {
            Self::Steady {
                snapshot,
                at,
                at_clock,
            }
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

    pub(super) fn interval_elapsed(&self, now: Instant) -> bool {
        match self {
            Self::Initial => true,
            Self::Warming { at, .. } => now.saturating_duration_since(*at) >= WARMUP_INTERVAL,
            Self::Steady { at, .. } => now.saturating_duration_since(*at) >= PUBLISH_INTERVAL,
        }
    }

    pub(super) fn ceil_rose(&self, ceil_ms: f32) -> bool {
        self.snapshot()
            .and_then(|s| s.window.ceil_ms)
            .is_some_and(|prev| ceil_ms.is_finite() && ceil_ms > prev)
    }

    pub(super) fn trailing_due_clock(&self, clock: f64) -> f64 {
        match self {
            Self::Initial => clock + WARMUP_TRAILING_SECS,
            Self::Warming { at_clock, .. } => (at_clock + WARMUP_TRAILING_SECS).max(clock + 1e-3),
            Self::Steady { at_clock, .. } => (at_clock + TRAILING_FLUSH_SECS).max(clock + 1e-3),
        }
    }
}

pub(crate) fn pick_frozen_process(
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
