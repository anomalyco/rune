//! Press/release tracking for global shortcuts (hold-to-talk).
//!
//! Each phase-aware global shortcut moves through an explicit `HoldState` machine so stray
//! OS auto-repeats never emit duplicate `Pressed` events, orphan releases never emit
//! unmatched `Released` events, and unregistering or losing a session while held synthesizes
//! a single clean `Released` event.

use super::ShortcutId;
use crate::machine::Effects;
use rune_core::fx::FxHashMap;

/// Whether a global shortcut transition is a press or a release.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutPhase {
    /// The chord was pressed, or the second press of a modifier double-press began.
    Pressed,
    /// A held chord (or held second press of a modifier double-press) was released, or
    /// synthesized when a held registration was unregistered or cancelled.
    Released,
}

/// Event delivered to a phase-aware global shortcut handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GlobalShortcutEvent {
    pub id: ShortcutId,
    pub phase: ShortcutPhase,
}

/// Whether a registered shortcut is currently held down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum HoldState {
    #[default]
    Idle,
    Held,
}

/// A transition reported for one registered shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoldEvent {
    Press,
    Release,
    /// Unregistered, torn down, or session lost while possibly held.
    Cancel,
}

/// What a transition asks its caller to deliver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoldEffect {
    Emit(ShortcutPhase),
}

/// Steps one shortcut's hold state and returns whether a phase should be emitted.
#[doc(hidden)] pub fn step(state: &mut HoldState, event: HoldEvent) -> Effects<HoldEffect> {
    match (*state, event) {
        (HoldState::Idle, HoldEvent::Press) => {
            *state = HoldState::Held;
            Effects::one(HoldEffect::Emit(ShortcutPhase::Pressed))
        }
        (HoldState::Held, HoldEvent::Press) => Effects::none(),
        (HoldState::Held, HoldEvent::Release | HoldEvent::Cancel) => {
            *state = HoldState::Idle;
            Effects::one(HoldEffect::Emit(ShortcutPhase::Released))
        }
        (HoldState::Idle, HoldEvent::Release | HoldEvent::Cancel) => Effects::none(),
    }
}

/// Tracks the held state of every active global shortcut on one host.
#[derive(Default)]
#[doc(hidden)] pub struct HoldTracker {
    states: FxHashMap<ShortcutId, HoldState>,
}

impl HoldTracker {
    /// Applies a backend phase transition for `id` and returns the phase to deliver, if any.
    #[doc(hidden)] pub fn transition(&mut self, id: ShortcutId, phase: ShortcutPhase) -> Option<ShortcutPhase> {
        let event = match phase {
            ShortcutPhase::Pressed => HoldEvent::Press,
            ShortcutPhase::Released => HoldEvent::Release,
        };
        self.apply(id, event)
    }

    /// Cancels `id` (e.g. on unregister), returning `Some(ShortcutPhase::Released)` iff it
    /// was held and removing its entry.
    #[doc(hidden)] pub fn cancel(&mut self, id: ShortcutId) -> Option<ShortcutPhase> {
        let mut state = self.states.remove(&id).unwrap_or_default();
        first_emitted(step(&mut state, HoldEvent::Cancel))
    }

    fn apply(&mut self, id: ShortcutId, event: HoldEvent) -> Option<ShortcutPhase> {
        let mut state = self.states.get(&id).copied().unwrap_or_default();
        let emitted = first_emitted(step(&mut state, event));
        match state {
            HoldState::Held => { self.states.insert(id, state); }
            HoldState::Idle => { self.states.remove(&id); }
        }
        emitted
    }
}

fn first_emitted(effects: Effects<HoldEffect>) -> Option<ShortcutPhase> {
    effects.into_iter().next().map(|HoldEffect::Emit(phase)| phase)
}
