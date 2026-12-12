//! Rewind: an opt-in recorder of the last 30 seconds of what a window presented, and a scrubber to
//! step back through it and hand a stretch to someone.
//!
//! Attach a [`Rewind`] with [`Tx::record_rewind`](crate::Tx::record_rewind) and every presented
//! frame records the rect and opacity of each keyed or trace-named element that changed, delta
//! encoded, in a ring that keeps the last 30 seconds (or less, within a physical byte budget). Nothing is
//! attached by default, and then a frame does nothing more than check for it.
//!
//! [`Rewind::freeze`] pauses recording and hands back a [`Clip`]: any frame's elements, what
//! changed in each frame and by how much, and an element's path over time. [`Scrub`] is a
//! ready-made scrubber over a clip: the view lays [`Scrub::view`] over its own, with its own
//! subtree's clock paused (`El::time_scale(0.0)`), and Send gives the app the selected
//! stretch, which [`Clip::write_bundle`] turns into a folder (a motion-lint trace, a contact
//! sheet and a summary).
//!
//! ```
//! # use rune::{Tx, el, rewind::{Rewind, Scrub, Sent}};
//! # struct App { rewind: Rewind, scrub: Scrub }
//! # impl App { fn handle_clip(&mut self, _: Sent) {} }
//! # fn _record(s: &mut App, tx: &mut Tx) {
//! // Start recording (a setting turned on):
//! tx.record_rewind(Some(&s.rewind));
//! // A shortcut freezes it:
//! s.scrub.open(&s.rewind);
//! # }
//! # let s = App { rewind: Rewind::new(), scrub: Scrub::default() };
//! # let app_view = el();
//! // The view, always wrapped the same way so the app's elements keep their paths:
//! # let _ =
//! el().child(app_view.time_scale(if s.scrub.is_open() { 0.0 } else { 1.0 }))
//!     .child(s.scrub.view(|s: &mut App| &mut s.scrub, |s, sent, _tx| s.handle_clip(sent)))
//! # ;
//! ```

#![forbid(unsafe_code)]

mod bundle;
pub mod capture;
mod clip;
pub mod replay;
mod scrub;
mod tape;
mod track;

#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod fast_tests;
#[cfg(test)]
mod ring_tests;
#[cfg(test)]
mod tests;

pub use bundle::Bundle;
pub use clip::{Change, Clip, Shot};
pub use scrub::{Keyed, Scrub, Sent};

pub(crate) use tape::{Q, quantize, stable_element_key};

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A recorder handle: cheap to clone, shared by the app and the window it's attached to.
#[derive(Clone)]
pub struct Rewind {
    tape: Arc<Mutex<tape::Tape>>,
}

impl Default for Rewind {
    fn default() -> Self { Self::new() }
}

impl std::fmt::Debug for Rewind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rewind").field("frames", &self.frames()).field("bytes", &self.bytes()).finish()
    }
}

impl Rewind {
    /// Default physical Rust-heap byte budget for a live recording (`2 MiB`).
    pub const DEFAULT_MAX_BYTES: usize = 2 << 20;

    /// Default retention window in seconds (`30.0 s`).
    pub const DEFAULT_WINDOW_SECS: f64 = 30.0;

    /// Keeps the last 30 seconds, within 2 MiB of physical heap.
    pub fn new() -> Self {
        Rewind {
            tape: Arc::new(Mutex::new(tape::Tape::new(
                Self::DEFAULT_WINDOW_SECS,
                Self::DEFAULT_MAX_BYTES,
            ))),
        }
    }

    /// Keeps the last 30 seconds within 2 MiB of physical heap, suppressing dynamic keys, paths,
    /// and secure element names at ingestion time (only compile-time `El::trace_name` labels are
    /// stored).
    pub fn new_privacy_safe() -> Self {
        Self::new().privacy_safe(true)
    }

    /// When enabled, dynamic keys, paths, and secure element names are never stored in the ring.
    pub fn privacy_safe(self, enabled: bool) -> Self {
        self.lock().privacy_safe = enabled;
        self
    }

    /// Whether ingestion-time dynamic-name suppression is enabled.
    pub fn is_privacy_safe(&self) -> bool {
        self.lock().privacy_safe
    }

    /// Copies out a non-pausing snapshot clip of what the recording currently holds.
    pub(crate) fn snapshot_clip(&self) -> Clip {
        let tape = self.lock();
        Clip::from_tape(&tape)
    }

    /// Keep the last `seconds` (at least one frame is always kept).
    pub fn seconds(self, seconds: f64) -> Self {
        self.lock().window = seconds.max(0.0);
        self
    }

    /// Drop the oldest frames once the recording's physical heap exceeds `bytes`.
    pub fn max_bytes(self, bytes: usize) -> Self {
        self.lock().max_bytes = bytes;
        self
    }

    /// Pauses recording and copies out what it holds. [`Rewind::resume`] carries on.
    pub fn freeze(&self) -> Arc<Clip> {
        let mut tape = self.lock();
        tape.step_rec(tape::RecEvent::Freeze);
        Arc::new(Clip::from_tape(&tape))
    }

    /// Records again after [`Rewind::freeze`], from where it left off.
    pub fn resume(&self) {
        self.lock().step_rec(tape::RecEvent::Resume);
    }

    pub fn is_paused(&self) -> bool { self.lock().is_paused() }

    /// Frames held.
    pub fn frames(&self) -> usize { self.lock().frames.len() }

    /// Bytes the recording holds, roughly.
    pub fn bytes(&self) -> usize { self.lock().bytes() }

    #[inline]
    pub(crate) fn same_tape(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.tape, &other.tape)
    }

    #[inline]
    pub(crate) fn mark_needs_resync(&self) {
        self.lock().step_rec(tape::RecEvent::MarkNeedsSync);
    }

    #[inline]
    pub(crate) fn can_record_unchanged(&self, writer_id: u64, viewport: (f32, f32)) -> bool {
        self.lock().can_record_unchanged(writer_id, viewport)
    }

    #[inline]
    pub(crate) fn record_unchanged(&self, writer_id: u64, t: f64, viewport: (f32, f32)) -> bool {
        self.lock().record_unchanged(writer_id, t, viewport)
    }

    #[inline]
    pub(crate) fn record_slot_deltas(
        &self,
        writer_id: u64,
        t: f64,
        viewport: (f32, f32),
        deltas: &[(u64, tape::Q, bool)],
    ) -> bool {
        self.lock().record_slot_deltas(writer_id, t, viewport, deltas)
    }

    /// Active soft trim (30 s cadence): compacts dead element IDs past threshold and tightens
    /// slack buffer capacities.
    #[cfg(any(test, not(target_arch = "wasm32")))]
    pub(crate) fn trim_unused(&self) {
        self.lock().trim_unused();
    }

    #[cfg(test)]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.lock().heap_bytes()
    }

    #[cfg(test)]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lock().gauge_bytes()
    }

    /// A window at rest (`window::rest`): what the recording no longer refers to goes.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn rest(&self) { self.lock().rest(); }

    pub(crate) fn lock(&self) -> MutexGuard<'_, tape::Tape> {
        self.tape.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
