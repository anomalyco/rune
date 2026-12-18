//! Serialized, generation-tagged presentation gate for native Metal surfaces.
//!
//! Shared between `MetalSurface` and every checked-out `MetalOutput` so a hide during
//! `wait_until_scheduled()` or a full hide–restore cycle before `presentDrawable:` cannot present
//! a stale drawable. Always a strict leaf lock (never acquire `layer_lock`, `configured`, or
//! `Shared::state` while holding `PresentGate`).

#![cfg_attr(feature = "test-gpu-noop", allow(dead_code))]

use rune_core::sync::{Mutex, MutexGuard};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PresentGateState {
    suppressed: bool,
    generation: u64,
}

/// Active lease permitting `presentDrawable:` / `present` while blocking concurrent
/// `suppress_and_bump` transitions until dropped.
pub(crate) struct PresentPermit<'a> {
    _guard: MutexGuard<'a, PresentGateState>,
}

/// Leaf-locked `(suppressed, generation)` gate shared by a `MetalSurface` and its outputs.
#[derive(Debug, Default)]
pub(crate) struct PresentGate {
    state: Mutex<PresentGateState>,
}

impl PresentGate {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_suppressed(&self) -> bool {
        self.state.lock().suppressed
    }

    pub(crate) fn is_current(&self, acquired_generation: u64) -> bool {
        let st = self.state.lock();
        !st.suppressed && st.generation == acquired_generation
    }

    /// Returns the current presentation generation when presentation is allowed, or `None` while
    /// suppressed.
    pub(crate) fn try_acquire_generation(&self) -> Option<u64> {
        let st = self.state.lock();
        (!st.suppressed).then_some(st.generation)
    }

    /// Suppresses presentation and bumps the monotonic generation so any previously acquired
    /// drawable is rejected even after a subsequent [`Self::allow`].
    pub(crate) fn suppress_and_bump(&self) -> u64 {
        let mut st = self.state.lock();
        st.suppressed = true;
        st.generation = st.generation.wrapping_add(1);
        st.generation
    }

    /// Re-enables acquisition and presentation without resetting the generation counter.
    pub(crate) fn allow(&self) {
        self.state.lock().suppressed = false;
    }

    /// Acquires a [`PresentPermit`] only when `!suppressed && generation == acquired_generation`.
    pub(crate) fn try_lock_present(&self, acquired_generation: u64) -> Option<PresentPermit<'_>> {
        let guard = self.state.lock();
        if !guard.suppressed && guard.generation == acquired_generation {
            Some(PresentPermit { _guard: guard })
        } else {
            None
        }
    }

    /// Runs `f` while holding [`PresentPermit`] iff `!suppressed && generation == acquired_generation`.
    pub(crate) fn run_if_current<R>(
        &self,
        acquired_generation: u64,
        f: impl FnOnce() -> R,
    ) -> Option<R> {
        let _permit = self.try_lock_present(acquired_generation)?;
        Some(f())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, mpsc};

    use super::PresentGate;

    #[test]
    fn hide_during_wait_and_hide_restore_reject_stale_generation_while_signaling_completion() {
        let gate = PresentGate::new();
        let g0 = gate
            .try_acquire_generation()
            .expect("initial acquire allowed");
        assert_eq!(g0, 0);
        assert!(!gate.is_suppressed());

        // Simulate hide landing while the caller waits in `wait_until_scheduled()`.
        let bumped = gate.suppress_and_bump();
        assert_eq!(bumped, 1);
        assert!(gate.is_suppressed());
        assert_eq!(gate.try_acquire_generation(), None);

        let mut presented = 0usize;
        let mut signaled = 0usize;
        let did_present = gate.run_if_current(g0, || presented += 1).is_some();
        signaled += 1; // Fence signaling still runs when present is skipped.
        assert!(!did_present);
        assert_eq!((presented, signaled), (0, 1));

        // Repeated purge bumps generation monotonically even while already suppressed.
        assert_eq!(gate.suppress_and_bump(), 2);

        // Full hide–restore cycle: `g0` remains stale; only a fresh `g1` may present.
        gate.allow();
        assert!(!gate.is_suppressed());
        assert!(gate.run_if_current(g0, || presented += 1).is_none());
        signaled += 1;
        assert_eq!((presented, signaled), (0, 2));

        let g1 = gate
            .try_acquire_generation()
            .expect("fresh acquire after restore");
        assert_eq!(g1, 2);
        assert!(gate.run_if_current(g1, || presented += 1).is_some());
        assert_eq!(presented, 1);
    }

    #[test]
    fn present_permit_serializes_against_concurrent_suppress_and_bump() {
        let gate = Arc::new(PresentGate::new());
        let g0 = gate.try_acquire_generation().unwrap();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let state = Arc::new(AtomicUsize::new(0));

        let g_thread = Arc::clone(&gate);
        let s_thread = Arc::clone(&state);
        let presenter = std::thread::spawn(move || {
            let ran = g_thread
                .run_if_current(g0, || {
                    s_thread.store(1, Ordering::SeqCst);
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    s_thread.store(2, Ordering::SeqCst);
                })
                .is_some();
            assert!(ran);
        });

        entered_rx.recv().unwrap();
        let g_hider = Arc::clone(&gate);
        let s_hider = Arc::clone(&state);
        let (hid_tx, hid_rx) = mpsc::channel();
        let hider = std::thread::spawn(move || {
            let next = g_hider.suppress_and_bump();
            // Must only acquire the gate after the presenter exited its critical section.
            assert_eq!(s_hider.load(Ordering::SeqCst), 2);
            hid_tx.send(next).unwrap();
        });

        release_tx.send(()).unwrap();
        assert_eq!(hid_rx.recv().unwrap(), 1);
        presenter.join().unwrap();
        hider.join().unwrap();
        assert!(!gate.is_current(g0));
    }
}
