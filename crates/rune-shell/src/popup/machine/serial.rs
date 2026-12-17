//! Bounded per-host input serial freshness tracker for [`crate::popup::PopupHost`].

use std::collections::VecDeque;

use super::super::types::{PopupInputKind, PopupSerial};

/// Upper bound on rejected serials remembered per host so the cache never grows unbounded.
const MAX_REJECTED_SERIALS: usize = 16;

/// Outcome of validating a [`PopupSerial`] against [`SerialTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SerialValidation {
    /// Serial matches the active parent generation and has not been invalidated or rejected.
    Valid,
    /// Serial is from an older generation, a removed seat, or was rejected by the compositor.
    Stale,
}

/// Tracks the parent's monotonic focus generation, the latest serial, and compositor-rejected pairs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SerialTracker {
    generation: u64,
    latest: Option<PopupSerial>,
    rejected: VecDeque<(u32, u32)>,
}

impl SerialTracker {
    /// Creates an empty serial tracker starting at generation `1`.
    pub fn new() -> Self {
        Self {
            generation: 1,
            ..Self::default()
        }
    }

    /// Current parent focus/input generation.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Records a newly captured input serial in the current generation and returns it.
    pub fn record(&mut self, seat: u32, serial: u32, kind: PopupInputKind) -> PopupSerial {
        self.generation = self.generation.max(1);
        // If a compositor wrapped a 32-bit serial and emitted it freshly, clear an old rejection.
        self.rejected.retain(|&pair| pair != (seat, serial));
        let entry = PopupSerial::new(seat, serial, self.generation, kind);
        *self.latest.insert(entry)
    }

    /// Returns the latest non-rejected serial from the current generation, if any.
    pub fn latest(&self) -> Option<PopupSerial> {
        let entry = self.latest?;
        (self.validate(entry) == SerialValidation::Valid).then_some(entry)
    }

    /// Validates whether `candidate` is still fresh for `xdg_popup.grab`.
    pub fn validate(&self, candidate: PopupSerial) -> SerialValidation {
        let current = self.generation != 0 && candidate.generation() == self.generation;
        let pair = (candidate.seat(), candidate.serial());
        if current && !self.rejected.contains(&pair) {
            SerialValidation::Valid
        } else {
            SerialValidation::Stale
        }
    }

    /// Marks `serial`'s `(seat, serial)` pair rejected after an immediate pre-configure `popup_done`.
    pub fn reject(&mut self, serial: PopupSerial) {
        let pair = (serial.seat(), serial.serial());
        if !self.rejected.contains(&pair) {
            if self.rejected.len() >= MAX_REJECTED_SERIALS {
                let _ = self.rejected.pop_front();
            }
            self.rejected.push_back(pair);
        }
        self.latest = self.latest.filter(|cur| (cur.seat(), cur.serial()) != pair);
    }

    /// Invalidates every captured serial (parent deactivation, surface destruction, focus loss).
    pub fn invalidate_all(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.latest = None;
    }

    /// On `wl_seat` removal, forgets `seat`'s latest serial and fails every held serial closed.
    pub fn invalidate_seat(&mut self, seat: u32) {
        self.latest = self.latest.filter(|cur| cur.seat() != seat);
        self.generation = self.generation.wrapping_add(1).max(1);
    }
}
