//! Explicit `rune::machine` state machine for pending multi-keystroke chord sequences.
//!
//! All timeouts are fenced with an [`Attempt`] token and evaluated against the caller's logical
//! clock (`f64` seconds) so stale timer ticks are ignored and no wall-clock `Instant::now` calls
//! exist. Pass `timeout_secs = f64::INFINITY` for no-timeout chord HUD workflows (where a sequence
//! stays pending until completed, popped with [`ChordEvent::Pop`], cancelled, or mismatched).
//! Pending buffers are strictly capped at [`MAX_PENDING_STROKES`].

use rune_core::machine::{Attempt, Effects, Seq};

use crate::{Chord, KeyEvent, KeyFallback, KeyModifierState, PhysicalKeyCode};

use super::{DEFAULT_CHORD_TIMEOUT_SECS, KeyContext, KeySequence, StrokeRef};

/// Maximum number of strokes [`ChordMachine`] buffers in [`ChordState::Pending`].
///
/// Attempting to buffer a stroke when [`ChordMachine::pending_len`] has already reached this cap
/// resets the machine cleanly to [`ChordState::Idle`] (dropping buffered strokes without replay)
/// and emits [`ChordEffect::PendingChanged`], preventing unbounded buffer growth in no-timeout
/// mode (`timeout_secs = f64::INFINITY`).
pub const MAX_PENDING_STROKES: usize = 64;

/// Computes the logical-clock deadline stored in [`ChordState::Pending::due`].
///
/// - Only explicit `+f64::INFINITY` enables no-timeout mode (`due = f64::INFINITY`, no `WakeAt`
///   effect emitted, [`ChordMachine::pending_deadline`] returns `None`).
/// - `NaN`, `-f64::INFINITY`, `0.0`, and negative `timeout_secs` fall back to
///   [`DEFAULT_CHORD_TIMEOUT_SECS`], matching
///   [`Keymap::set_chord_timeout`](super::Keymap::set_chord_timeout).
/// - Non-finite `now` is normalized to `0.0`, and finite-sum overflow clamps to `f64::MAX`.
/// - The returned value is never `NaN`, preserving `PartialEq` reflexivity on [`ChordState`] and
///   [`ChordMachine`].
#[inline]
fn compute_due(now: f64, timeout_secs: f64) -> f64 {
    if timeout_secs.is_infinite() && timeout_secs.is_sign_positive() {
        return f64::INFINITY;
    }
    let effective = if timeout_secs.is_finite() && timeout_secs > 0.0 {
        timeout_secs
    } else {
        DEFAULT_CHORD_TIMEOUT_SECS
    };
    let base = if now.is_finite() { now } else { 0.0 };
    let due = base + effective;
    if due.is_finite() { due } else { f64::MAX }
}

/// One keystroke buffered while waiting for the next stroke of a multi-keystroke [`KeySequence`].
#[derive(Clone, Debug, PartialEq)]
pub struct BufferedKey {
    pub ev: KeyEvent,
    pub physical_key: Option<PhysicalKeyCode>,
    pub key_base: Option<char>,
    pub key_modifier_state: KeyModifierState,
    pub key_fallback: Option<KeyFallback>,
    /// Representative chord matched at this step (for UI pending-sequence feedback).
    pub chord: Chord,
}

impl BufferedKey {
    /// Borrows this buffered keystroke as a [`StrokeRef`] for matching against a
    /// [`Keymap`](super::Keymap).
    #[inline]
    pub fn as_stroke(&self) -> StrokeRef<'_> {
        StrokeRef {
            ev: &self.ev,
            key_base: self.key_base,
            physical_key: self.physical_key,
            key_modifier_state: self.key_modifier_state,
            key_platform: None,
        }
    }
}

/// Snapshot of the focus and modal scope when a pending sequence was entered.
///
/// On timeout or mismatch, buffered keys are replayed only if the active scope still equals this
/// snapshot; otherwise the sequence is cancelled without replay.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingScope {
    pub focus_gen: u64,
    pub focus_path: Option<String>,
    pub layer_path: Option<String>,
    pub modal_top: Option<String>,
    pub context: KeyContext,
}

/// State of an in-progress multi-keystroke chord sequence.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum ChordState {
    #[default]
    Idle,
    Pending {
        attempt: Attempt,
        due: f64,
        keys: Vec<BufferedKey>,
        /// Sorted prefix lengths (`1..=keys.len()`) that had an exact-match binding in scope, so
        /// [`ChordEvent::Pop`] restores the exact match of the shorter prefix accurately and
        /// timeout/mismatch can dispatch the longest remaining exact binding before replaying any
        /// trailing buffered keys. Empty (zero heap allocation) when no buffered prefix matched.
        exact_lens: Vec<usize>,
        scope: PendingScope,
    },
}

/// Inputs driving [`ChordMachine::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum ChordEvent {
    /// Enter or extend a pending prefix sequence (up to [`MAX_PENDING_STROKES`]).
    ///
    /// Pass explicit `f64::INFINITY` for `timeout_secs` to keep the chord open without scheduling
    /// a timer wake. `NaN`, `-f64::INFINITY`, and non-positive `timeout_secs` fall back to
    /// [`DEFAULT_CHORD_TIMEOUT_SECS`]; non-finite `now` normalizes to `0.0`. Buffering when
    /// already at [`MAX_PENDING_STROKES`] cancels cleanly to [`ChordState::Idle`] and emits
    /// [`ChordEffect::PendingChanged`].
    Buffer {
        key: BufferedKey,
        has_exact_match: bool,
        scope: PendingScope,
        now: f64,
        timeout_secs: f64,
    },
    /// Pop the most recently buffered stroke (for example on unmodified `Backspace`).
    ///
    /// Popping the only buffered stroke returns cleanly to [`ChordState::Idle`] with
    /// [`ChordEffect::PendingChanged`]. Popping from two or more strokes removes the last key,
    /// trims any recorded exact-match length past the new length, mints a fresh [`Attempt`],
    /// refreshes the deadline (using the same `timeout_secs` / `now` rules as
    /// [`ChordEvent::Buffer`]), and emits [`ChordEffect::WakeAt`] (when finite) plus
    /// [`ChordEffect::PendingChanged`]. When idle, does nothing and emits no effects.
    Pop { now: f64, timeout_secs: f64 },
    /// The buffered sequence just completed a binding.
    Completed,
    /// Cancel any pending sequence immediately without replay (Escape, focus move, modal
    /// transition, pointer press, window blur, IME composition start, or keymap replacement).
    Cancel,
    /// A non-matching key arrived while pending. Pass `scope_matches: false` to drop buffered
    /// keys without emitting [`ChordEffect::Flush`].
    Mismatch { scope_matches: bool },
    /// Logical clock reached or passed a wake scheduled for `attempt`.
    Due {
        attempt: Attempt,
        now: f64,
        scope_matches: bool,
    },
}

/// Side effects emitted by [`ChordMachine::step`].
#[derive(Clone, Debug, PartialEq)]
pub enum ChordEffect {
    /// Ensure the caller wakes at `due` (seconds on the logical clock).
    WakeAt(f64),
    /// Flush buffered keys: if `exact_len` is `Some(n)`, try dispatching the exact binding for
    /// `&keys[..n]` first (replaying `&keys[..n]` if no handler consumes it), then replay
    /// `&keys[n..]` through the post-keymap key pipeline.
    Flush {
        keys: Vec<BufferedKey>,
        exact_len: Option<usize>,
    },
    /// Observable pending-sequence UI state changed.
    PendingChanged,
}

/// Owns the monotonic [`Seq`] and current [`ChordState`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChordMachine {
    seq: Seq,
    state: ChordState,
}

impl ChordMachine {
    /// Creates an idle chord state machine (zero heap allocation).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// The current explicit [`ChordState`].
    #[inline]
    pub fn state(&self) -> &ChordState {
        &self.state
    }

    /// Whether a multi-keystroke sequence is currently pending.
    #[inline]
    pub fn is_pending(&self) -> bool {
        matches!(self.state, ChordState::Pending { .. })
    }

    /// Number of buffered strokes (`0` when idle, always `<= MAX_PENDING_STROKES`).
    #[inline]
    pub fn pending_len(&self) -> usize {
        self.pending_keys().len()
    }

    /// Finite timeout deadline in logical clock seconds, or `None` when idle or in no-timeout mode.
    #[inline]
    pub fn pending_deadline(&self) -> Option<f64> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { due, .. } => due.is_finite().then_some(*due),
        }
    }

    /// Fencing token for the currently pending sequence, or `None` when idle.
    #[inline]
    pub fn pending_attempt(&self) -> Option<Attempt> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { attempt, .. } => Some(*attempt),
        }
    }

    /// Buffered keystrokes so far (empty slice when idle).
    #[inline]
    pub fn pending_keys(&self) -> &[BufferedKey] {
        match &self.state {
            ChordState::Idle => &[],
            ChordState::Pending { keys, .. } => keys,
        }
    }

    /// Zero-allocation iterator over the representative [`Chord`] of each buffered stroke.
    #[inline]
    pub fn pending_chords(&self) -> impl Iterator<Item = Chord> + '_ {
        self.pending_keys().iter().map(|k| k.chord)
    }

    /// Focus and modal scope captured for the pending sequence, or `None` when idle.
    #[inline]
    pub fn pending_scope(&self) -> Option<&PendingScope> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { scope, .. } => Some(scope),
        }
    }

    /// Longest buffered prefix length (`1..=pending_len()`) that had an exact-match binding, if
    /// any.
    #[inline]
    pub fn pending_last_exact_len(&self) -> Option<usize> {
        match &self.state {
            ChordState::Idle => None,
            ChordState::Pending { exact_lens, .. } => exact_lens.last().copied(),
        }
    }

    /// Representative pending [`KeySequence`], or `None` when idle (zero allocation when idle).
    pub fn pending_sequence(&self) -> Option<KeySequence> {
        let keys = self.pending_keys();
        if keys.is_empty() {
            return None;
        }
        KeySequence::from_chords(keys.iter().map(|k| k.chord).collect::<Vec<_>>()).ok()
    }

    /// Advances the state machine by one [`ChordEvent`] and returns the resulting [`ChordEffect`]s
    /// for the caller to execute. Performs zero heap allocations while staying [`ChordState::Idle`].
    pub fn step(&mut self, event: ChordEvent) -> Effects<ChordEffect> {
        let mut effects = Effects::none();
        match (std::mem::take(&mut self.state), event) {
            (
                ChordState::Idle,
                ChordEvent::Buffer {
                    key,
                    has_exact_match,
                    scope,
                    now,
                    timeout_secs,
                },
            ) => {
                let attempt = self.seq.next();
                let due = compute_due(now, timeout_secs);
                let exact_lens = if has_exact_match { vec![1] } else { Vec::new() };
                self.state = ChordState::Pending {
                    attempt,
                    due,
                    keys: vec![key],
                    exact_lens,
                    scope,
                };
                if due.is_finite() {
                    effects.push(ChordEffect::WakeAt(due));
                }
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending {
                    mut keys,
                    mut exact_lens,
                    ..
                },
                ChordEvent::Buffer {
                    key,
                    has_exact_match,
                    scope,
                    now,
                    timeout_secs,
                },
            ) => {
                if keys.len() >= MAX_PENDING_STROKES {
                    self.state = ChordState::Idle;
                    effects.push(ChordEffect::PendingChanged);
                    return effects;
                }
                let attempt = self.seq.next();
                let due = compute_due(now, timeout_secs);
                keys.push(key);
                if has_exact_match {
                    exact_lens.push(keys.len());
                }
                self.state = ChordState::Pending {
                    attempt,
                    due,
                    keys,
                    exact_lens,
                    scope,
                };
                if due.is_finite() {
                    effects.push(ChordEffect::WakeAt(due));
                }
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending {
                    mut keys,
                    mut exact_lens,
                    scope,
                    ..
                },
                ChordEvent::Pop { now, timeout_secs },
            ) => {
                keys.pop();
                if keys.is_empty() {
                    self.state = ChordState::Idle;
                    effects.push(ChordEffect::PendingChanged);
                } else {
                    while exact_lens.last().is_some_and(|&len| len > keys.len()) {
                        exact_lens.pop();
                    }
                    let attempt = self.seq.next();
                    let due = compute_due(now, timeout_secs);
                    self.state = ChordState::Pending {
                        attempt,
                        due,
                        keys,
                        exact_lens,
                        scope,
                    };
                    if due.is_finite() {
                        effects.push(ChordEffect::WakeAt(due));
                    }
                    effects.push(ChordEffect::PendingChanged);
                }
            }
            (ChordState::Pending { .. }, ChordEvent::Completed | ChordEvent::Cancel) => {
                self.state = ChordState::Idle;
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending {
                    keys, exact_lens, ..
                },
                ChordEvent::Mismatch { scope_matches },
            ) => {
                self.state = ChordState::Idle;
                if scope_matches {
                    effects.push(ChordEffect::Flush {
                        keys,
                        exact_len: exact_lens.last().copied(),
                    });
                }
                effects.push(ChordEffect::PendingChanged);
            }
            (
                ChordState::Pending {
                    attempt,
                    due,
                    keys,
                    exact_lens,
                    scope,
                },
                ChordEvent::Due {
                    attempt: a,
                    now,
                    scope_matches,
                },
            ) => {
                if attempt == a && due.is_finite() && now >= due {
                    self.state = ChordState::Idle;
                    if scope_matches {
                        effects.push(ChordEffect::Flush {
                            keys,
                            exact_len: exact_lens.last().copied(),
                        });
                    }
                    effects.push(ChordEffect::PendingChanged);
                } else {
                    self.state = ChordState::Pending {
                        attempt,
                        due,
                        keys,
                        exact_lens,
                        scope,
                    };
                }
            }
            (
                ChordState::Idle,
                ChordEvent::Pop { .. }
                | ChordEvent::Completed
                | ChordEvent::Cancel
                | ChordEvent::Mismatch { .. }
                | ChordEvent::Due { .. },
            ) => {
                self.state = ChordState::Idle;
            }
        }
        effects
    }
}
