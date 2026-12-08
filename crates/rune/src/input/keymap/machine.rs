//! Explicit `rune::machine` state machine for pending multi-keystroke chord sequences.
//!
//! All timeouts are fenced with an [`Attempt`] token and evaluated against the runtime's logical
//! clock (`f64` seconds) so stale timer ticks are ignored and no wall-clock `Instant::now` calls
//! exist.

use rune_core::machine::{Attempt, Effects, Seq};

use crate::{Chord, KeyEvent, KeyFallback, KeyModifierState, PhysicalKeyCode};

use super::{KeyContext, KeySequence};

/// One keystroke buffered while waiting for the next stroke of a multi-keystroke [`KeySequence`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BufferedKey {
    pub ev: KeyEvent,
    pub physical_key: Option<PhysicalKeyCode>,
    pub key_base: Option<char>,
    pub key_modifier_state: KeyModifierState,
    pub key_fallback: Option<KeyFallback>,
    /// Representative chord matched at this step (for UI pending-sequence feedback).
    pub chord: Chord,
}

/// Snapshot of the focus and modal scope when a pending sequence was entered.
///
/// On timeout or mismatch, buffered keys are replayed only if the active scope still equals this
/// snapshot; otherwise the sequence is cancelled without replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingScope {
    pub focus_gen: u64,
    pub focus_path: Option<String>,
    pub layer_path: Option<String>,
    pub modal_top: Option<String>,
    pub context: KeyContext,
}

/// State of an in-progress multi-keystroke chord sequence.
#[derive(Clone, Debug, Default)]
pub(crate) enum ChordState {
    #[default]
    Idle,
    Pending {
        attempt: Attempt,
        due: f64,
        keys: Vec<BufferedKey>,
        /// Length (`1..=keys.len()`) of the longest buffered prefix that also had an exact-match
        /// binding in scope, so timeout or mismatch can dispatch that binding before replaying any
        /// trailing buffered keys.
        last_exact_len: Option<usize>,
        scope: PendingScope,
    },
}

/// Inputs driving [`ChordMachine::step`].
#[derive(Clone, Debug)]
pub(crate) enum ChordEvent {
    /// Enter or extend a pending prefix sequence.
    Buffer {
        key: BufferedKey,
        has_exact_match: bool,
        scope: PendingScope,
        now: f64,
        timeout_secs: f64,
    },
    /// The buffered sequence just completed a binding.
    Completed,
    /// Cancel any pending sequence immediately without replay (Escape, focus move, modal
    /// transition, pointer press, window blur, IME composition start, or keymap replacement).
    Cancel,
    /// A non-matching key arrived while pending.
    Mismatch { scope_matches: bool },
    /// Runtime clock reached or passed a wake scheduled for `attempt`.
    Due { attempt: Attempt, now: f64, scope_matches: bool },
}

/// Side effects emitted by [`ChordMachine::step`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ChordEffect {
    /// Ensure the runtime wakes at `due` (seconds on the logical clock).
    WakeAt(f64),
    /// Flush buffered keys: if `exact_len` is `Some(n)`, try dispatching the exact binding for
    /// `&keys[..n]` first (replaying `&keys[..n]` if no handler consumes it), then replay
    /// `&keys[n..]` through the post-keymap key pipeline.
    Flush { keys: Vec<BufferedKey>, exact_len: Option<usize> },
    /// Observable pending-sequence UI state changed.
    PendingChanged,
}

/// Owns the monotonic [`Seq`] and current [`ChordState`].
#[derive(Clone, Debug, Default)]
pub(crate) struct ChordMachine {
    seq: Seq,
    state: ChordState,
}

impl ChordMachine {
    #[inline]
    pub(crate) fn is_pending(&self) -> bool {
        matches!(self.state, ChordState::Pending { .. })
    }

    #[inline]
    pub(crate) fn pending_deadline(&self) -> Option<f64> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { due, .. } => Some(*due),
        }
    }

    #[inline]
    pub(crate) fn pending_attempt(&self) -> Option<Attempt> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { attempt, .. } => Some(*attempt),
        }
    }

    #[inline]
    pub(crate) fn pending_keys(&self) -> &[BufferedKey] {
        match &self.state {
            ChordState::Idle => &[],
            ChordState::Pending { keys, .. } => keys,
        }
    }

    #[inline]
    pub(crate) fn pending_scope(&self) -> Option<&PendingScope> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { scope, .. } => Some(scope),
        }
    }

    pub(crate) fn pending_sequence(&self) -> Option<KeySequence> {
        let keys = self.pending_keys();
        if keys.is_empty() {
            return None;
        }
        KeySequence::from_chords(keys.iter().map(|k| k.chord).collect::<Vec<_>>()).ok()
    }

    pub(crate) fn step(&mut self, event: ChordEvent) -> Effects<ChordEffect> {
        let mut effects = Effects::none();
        match (std::mem::take(&mut self.state), event) {
            (ChordState::Idle, ChordEvent::Buffer { key, has_exact_match, scope, now, timeout_secs }) => {
                let attempt = self.seq.next();
                let due = now + timeout_secs;
                let last_exact_len = has_exact_match.then_some(1);
                self.state = ChordState::Pending {
                    attempt,
                    due,
                    keys: vec![key],
                    last_exact_len,
                    scope,
                };
                effects.push(ChordEffect::WakeAt(due));
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending { mut keys, mut last_exact_len, .. },
                ChordEvent::Buffer { key, has_exact_match, scope, now, timeout_secs },
            ) => {
                let attempt = self.seq.next();
                let due = now + timeout_secs;
                keys.push(key);
                if has_exact_match {
                    last_exact_len = Some(keys.len());
                }
                self.state = ChordState::Pending { attempt, due, keys, last_exact_len, scope };
                effects.push(ChordEffect::WakeAt(due));
                effects.push(ChordEffect::PendingChanged);
            }
            (ChordState::Pending { .. }, ChordEvent::Completed | ChordEvent::Cancel) => {
                self.state = ChordState::Idle;
                effects.push(ChordEffect::PendingChanged);
            }
            (ChordState::Pending { keys, last_exact_len, .. }, ChordEvent::Mismatch { scope_matches }) => {
                self.state = ChordState::Idle;
                if scope_matches {
                    effects.push(ChordEffect::Flush { keys, exact_len: last_exact_len });
                }
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending { attempt, due, keys, last_exact_len, scope },
                ChordEvent::Due { attempt: a, now, scope_matches },
            ) => {
                if attempt == a && now >= due {
                    self.state = ChordState::Idle;
                    if scope_matches {
                        effects.push(ChordEffect::Flush { keys, exact_len: last_exact_len });
                    }
                    effects.push(ChordEffect::PendingChanged);
                } else {
                    self.state = ChordState::Pending { attempt, due, keys, last_exact_len, scope };
                }
            }
            (ChordState::Idle, ChordEvent::Completed | ChordEvent::Cancel | ChordEvent::Mismatch { .. } | ChordEvent::Due { .. }) => {
                self.state = ChordState::Idle;
            }
        }
        effects
    }
}
