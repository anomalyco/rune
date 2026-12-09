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

/// Bounded per-host input serial freshness tracker.
///
/// Tracks the parent window's monotonic focus generation, the latest observed serial, and a small
/// bounded queue of compositor-rejected `(seat, serial)` pairs.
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
            latest: None,
            rejected: VecDeque::new(),
        }
    }

    /// Current parent focus/input generation.
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Records a newly captured input serial in the current generation and returns it.
    pub fn record(&mut self, seat: u32, serial: u32, kind: PopupInputKind) -> PopupSerial {
        if self.generation == 0 {
            self.generation = 1;
        }
        // If a compositor wrapped a 32-bit serial and emitted it freshly, clear an old rejection.
        self.rejected.retain(|&pair| pair != (seat, serial));
        let entry = PopupSerial::new(seat, serial, self.generation, kind);
        self.latest = Some(entry);
        entry
    }

    /// Returns the latest non-rejected serial from the current generation, if any.
    pub fn latest(&self) -> Option<PopupSerial> {
        let entry = self.latest?;
        (self.validate(entry) == SerialValidation::Valid).then_some(entry)
    }

    /// Validates whether `candidate` is still fresh for `xdg_popup.grab`.
    pub fn validate(&self, candidate: PopupSerial) -> SerialValidation {
        if self.generation == 0 || candidate.generation() != self.generation {
            return SerialValidation::Stale;
        }
        if self
            .rejected
            .contains(&(candidate.seat(), candidate.serial()))
        {
            return SerialValidation::Stale;
        }
        SerialValidation::Valid
    }

    /// Marks `(serial.seat(), serial.serial())` rejected after an immediate pre-configure
    /// `popup_done` from the compositor.
    pub fn reject(&mut self, serial: PopupSerial) {
        let pair = (serial.seat(), serial.serial());
        if !self.rejected.contains(&pair) {
            if self.rejected.len() >= MAX_REJECTED_SERIALS {
                let _ = self.rejected.pop_front();
            }
            self.rejected.push_back(pair);
        }
        if self
            .latest
            .is_some_and(|cur| (cur.seat(), cur.serial()) == pair)
        {
            self.latest = None;
        }
    }

    /// Invalidates all previously captured serials by advancing the focus generation (for example
    /// on parent deactivation, surface destruction, or focus loss).
    pub fn invalidate_all(&mut self) {
        self.generation = self.generation.wrapping_add(1).max(1);
        self.latest = None;
    }

    /// Fail-closed invalidation on `wl_seat` removal: clears any latest serial from `seat` and
    /// advances the generation so caller-held serials referencing the removed seat are rejected.
    pub fn invalidate_seat(&mut self, seat: u32) {
        if self.latest.is_some_and(|cur| cur.seat() == seat) {
            self.latest = None;
        }
        self.generation = self.generation.wrapping_add(1).max(1);
    }
}
