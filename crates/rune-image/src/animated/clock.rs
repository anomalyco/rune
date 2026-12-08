//! Per-atlas animation clock gate and shared wall-clock extrapolation stamp.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

/// Maximum wall-clock extrapolation gap (in seconds) applied by [`super::AnimationControl`]
/// queries and transport methods between painted frames (matches `rune`'s `FrameClock::MAX_GAP`).
pub(crate) const MAX_GAP: f64 = 0.25;

/// Sampled logical timestamp from [`AnimClock`], converting effective deadlines back to raw
/// animation-clock time without floating-point drift on resume frames.
#[derive(Clone, Copy)]
pub(crate) struct ClockSample {
    pub(crate) eff: f64,
    raw_anchor: f64,
    eff_anchor: f64,
    pub(crate) paused: bool,
}

impl ClockSample {
    #[inline]
    pub(crate) fn to_raw(self, eff_deadline: f64) -> f64 {
        let mut raw = self.raw_anchor + (eff_deadline - self.eff_anchor);
        if raw.is_finite() && self.eff_anchor + (raw - self.raw_anchor) < eff_deadline {
            raw = raw.next_up();
        }
        raw
    }
}

/// Snapshot of an atlas [`AnimClock`]'s epoch recorded when a controlled animation painted.
///
/// Even epochs mark a running clock; odd epochs mark a paused or resuming clock. Wall-clock
/// extrapolation runs only while the originating atlas is still alive and stays on the same even
/// epoch, so pausing freezes queries immediately without needing a repaint and resuming keeps
/// unpainted controls frozen until they re-anchor on a draw.
#[derive(Clone, Debug)]
pub(crate) struct ClockStamp {
    gate: Weak<AtomicU64>,
    epoch: u64,
}

impl ClockStamp {
    #[inline]
    pub(crate) fn is_running(&self) -> bool {
        self.epoch & 1 == 0
            && self
                .gate
                .upgrade()
                .is_some_and(|gate| gate.load(Ordering::Acquire) == self.epoch)
    }
}

#[derive(Clone, Copy, Debug)]
enum Phase {
    Running {
        raw_anchor: f64,
        eff_anchor: f64,
        last_eff: Option<f64>,
    },
    Paused {
        frozen_eff: f64,
    },
    Resuming {
        frozen_eff: f64,
    },
}

/// Per-atlas animation clock gate that freezes animated image playback while paused and absorbs
/// the paused duration on the first timed animated draw after resume.
#[derive(Debug)]
pub(crate) struct AnimClock {
    phase: Phase,
    /// Even while `Running`, odd while `Paused` or `Resuming`.
    epoch: u64,
    /// Lazily shared with [`super::AnimationControl`] handles drawn through this atlas.
    gate: Option<Arc<AtomicU64>>,
}

impl Default for AnimClock {
    fn default() -> Self {
        Self {
            phase: Phase::Running { raw_anchor: 0.0, eff_anchor: 0.0, last_eff: None },
            epoch: 0,
            gate: None,
        }
    }
}

impl AnimClock {
    #[inline]
    pub(crate) fn is_paused(&self) -> bool {
        matches!(self.phase, Phase::Paused { .. })
    }

    #[inline]
    pub(crate) fn is_frozen(&self) -> bool {
        !matches!(self.phase, Phase::Running { .. })
    }

    #[inline]
    fn bump_epoch(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(gate) = &self.gate {
            gate.store(self.epoch, Ordering::Release);
        }
    }

    pub(crate) fn stamp(&mut self) -> ClockStamp {
        let epoch = self.epoch;
        let gate = self.gate.get_or_insert_with(|| Arc::new(AtomicU64::new(epoch)));
        ClockStamp { gate: Arc::downgrade(gate), epoch }
    }

    pub(crate) fn set_paused(&mut self, paused: bool) -> bool {
        match (self.phase, paused) {
            (Phase::Running { last_eff, .. }, true) => {
                self.phase = Phase::Paused { frozen_eff: last_eff.unwrap_or(0.0) };
                self.bump_epoch();
                debug_assert_eq!(self.epoch & 1 == 1, self.is_frozen());
                true
            }
            (Phase::Resuming { frozen_eff }, true) => {
                self.phase = Phase::Paused { frozen_eff };
                debug_assert_eq!(self.epoch & 1 == 1, self.is_frozen());
                true
            }
            (Phase::Paused { frozen_eff }, false) => {
                self.phase = Phase::Resuming { frozen_eff };
                debug_assert_eq!(self.epoch & 1 == 1, self.is_frozen());
                true
            }
            (Phase::Paused { .. }, true) | (Phase::Running { .. } | Phase::Resuming { .. }, false) => {
                false
            }
        }
    }

    pub(crate) fn sample(&mut self, now: f64) -> ClockSample {
        let now = if now.is_finite() { now } else { 0.0 };
        match &mut self.phase {
            Phase::Running { raw_anchor, eff_anchor, last_eff } => {
                let eff = *eff_anchor + (now - *raw_anchor);
                *last_eff = Some(eff);
                ClockSample { eff, raw_anchor: *raw_anchor, eff_anchor: *eff_anchor, paused: false }
            }
            Phase::Resuming { frozen_eff } => {
                let eff = *frozen_eff;
                self.phase = Phase::Running { raw_anchor: now, eff_anchor: eff, last_eff: Some(eff) };
                self.bump_epoch();
                debug_assert_eq!(self.epoch & 1 == 1, self.is_frozen());
                ClockSample { eff, raw_anchor: now, eff_anchor: eff, paused: false }
            }
            Phase::Paused { frozen_eff } => {
                ClockSample { eff: *frozen_eff, raw_anchor: now, eff_anchor: *frozen_eff, paused: true }
            }
        }
    }
}
