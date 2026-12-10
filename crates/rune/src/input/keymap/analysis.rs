//! Keymap continuation queries (for chord HUD/hint overlays) and exact/prefix conflict detection.

use std::cmp::Ordering;

use crate::{Chord, KeyPlatform};

use super::machine::ChordMachine;
use super::{KeyBinding, KeyContext, KeySequence, Keymap, Precedence, precedence_of};

/// One reachable next keystroke after a pending chord prefix, returned by
/// [`Keymap::continuations`] and [`Keymap::pending_continuations`] for chord HUD / hint overlays.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChordContinuation<'a> {
    /// Representative next chord stroke extending the pending prefix.
    pub chord: Chord,
    /// Winning command ID if pressing [`Self::chord`] completes a binding immediately, or `None`
    /// when it only leads to further strokes.
    pub action: Option<&'a str>,
    /// Whether at least one active, non-unbound binding extends past [`Self::chord`] with
    /// additional strokes.
    pub has_more: bool,
}

/// Classification of a duplicate or prefix clash between two bindings in a [`Keymap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum KeyConflictKind {
    /// Both bindings resolve to the exact same keystroke sequence on the target platform.
    Exact,
    /// The earlier binding ([`KeyConflict::first`]) is a strict prefix of the later binding
    /// ([`KeyConflict::second`]), for example `ctrl+k` shadowing `ctrl+k ctrl+c`.
    PrefixOfSecond,
    /// The later binding ([`KeyConflict::second`]) is a strict prefix of the earlier binding
    /// ([`KeyConflict::first`]), for example `ctrl+k ctrl+c` registered before `ctrl+k`.
    PrefixOfFirst,
}

/// A detected duplicate or prefix clash between two active, non-unbound entries in a [`Keymap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyConflict {
    /// Index of the earlier entry in [`Keymap::bindings`].
    pub first: usize,
    /// Index of the later entry in [`Keymap::bindings`].
    pub second: usize,
    /// Whether the two sequences are identical or one is a strict prefix of the other.
    pub kind: KeyConflictKind,
}

impl KeyConflict {
    /// Returns `true` when one sequence is a strict prefix of the other (not an exact duplicate).
    #[inline]
    pub const fn is_prefix(self) -> bool {
        !matches!(self.kind, KeyConflictKind::Exact)
    }
}

fn classify_conflict(
    a: &KeySequence,
    b: &KeySequence,
    platform: KeyPlatform,
) -> Option<KeyConflictKind> {
    if !a.clashes_with(b, platform) {
        return None;
    }
    Some(match a.len().cmp(&b.len()) {
        Ordering::Equal => KeyConflictKind::Exact,
        Ordering::Less => KeyConflictKind::PrefixOfSecond,
        Ordering::Greater => KeyConflictKind::PrefixOfFirst,
    })
}

fn unconditionally_unbound(
    bindings: &[KeyBinding],
    idx: usize,
    binding: &KeyBinding,
    platform: KeyPlatform,
) -> bool {
    bindings.iter().enumerate().any(|(u_idx, u)| {
        if u.action.is_some()
            || !u.active_on(platform)
            || !u.sequence.same_keys(&binding.sequence, platform)
        {
            return false;
        }
        let higher_order = (u.priority, u_idx) > (binding.priority, idx);
        (u.when.is_none() && u.priority > binding.priority)
            || (u.when == binding.when && higher_order)
    })
}

impl Keymap {
    /// Returns deduplicated reachable next keystrokes extending `prefix` under `context`.
    ///
    /// Returns an empty `Vec` without allocating when `prefix` is empty or the keymap is empty.
    /// Sequences whose highest-precedence active entry is an explicit `unbind` are excluded.
    /// Ordering preserves the first-seen registration order of each active next stroke while
    /// reporting the highest-precedence winning action for immediate completions.
    pub fn continuations(
        &self,
        prefix: &[Chord],
        context: &KeyContext,
    ) -> Vec<ChordContinuation<'_>> {
        self.continuations_in(prefix, context, &[context])
    }

    /// Full focus-chain variant of [`Self::continuations`] using `root_to_leaf` (outermost to
    /// focused) for context-depth precedence.
    pub fn continuations_in(
        &self,
        prefix: &[Chord],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Vec<ChordContinuation<'_>> {
        let platform = self.effective_platform();
        self.continuations_for_prefix(
            prefix.len(),
            |chords| {
                prefix
                    .iter()
                    .zip(chords)
                    .all(|(a, b)| a.same_keys(b, platform))
            },
            platform,
            resolved,
            root_to_leaf,
        )
    }

    /// Returns deduplicated reachable next keystrokes for `machine`'s currently pending strokes
    /// under `context`, without allocating when `machine` is idle or constructing an intermediate
    /// prefix `Vec`.
    ///
    /// Matches each buffered stroke's recorded [`KeyEvent`](crate::KeyEvent) and layout metadata
    /// via [`BufferedKey::as_stroke`](super::BufferedKey::as_stroke), so ambiguous keys (such as
    /// `Ctrl+Shift+=` matching both `ctrl+plus a` and `ctrl+shift+= b` on a US layout) surface
    /// every reachable continuation.
    pub fn pending_continuations(
        &self,
        machine: &ChordMachine,
        context: &KeyContext,
    ) -> Vec<ChordContinuation<'_>> {
        self.pending_continuations_in(machine, context, &[context])
    }

    /// Full focus-chain variant of [`Self::pending_continuations`].
    pub fn pending_continuations_in(
        &self,
        machine: &ChordMachine,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Vec<ChordContinuation<'_>> {
        let keys = machine.pending_keys();
        let platform = self.effective_platform();
        self.continuations_for_prefix(
            keys.len(),
            |chords| {
                keys.iter()
                    .zip(chords)
                    .all(|(k, b)| k.as_stroke().matches(b, platform))
            },
            platform,
            resolved,
            root_to_leaf,
        )
    }

    fn continuations_for_prefix(
        &self,
        prefix_len: usize,
        matches_prefix: impl Fn(&[Chord]) -> bool,
        platform: KeyPlatform,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Vec<ChordContinuation<'_>> {
        if prefix_len == 0 || self.bindings.is_empty() {
            return Vec::new();
        }
        struct SeqWinner<'a> {
            sequence: &'a KeySequence,
            action: Option<&'a str>,
            prec: Precedence,
        }
        let mut winners: Vec<SeqWinner<'_>> = Vec::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            if !binding.active_on(platform) {
                continue;
            }
            let chords = binding.sequence.chords();
            if chords.len() <= prefix_len || !matches_prefix(chords) {
                continue;
            }
            if !binding.when.as_ref().is_none_or(|p| p.matches(resolved)) {
                continue;
            }
            let prec = precedence_of(binding, idx, root_to_leaf);
            if let Some(existing) = winners
                .iter_mut()
                .find(|w| w.sequence.same_keys(&binding.sequence, platform))
            {
                if prec > existing.prec {
                    existing.sequence = &binding.sequence;
                    existing.action = binding.action.as_deref();
                    existing.prec = prec;
                }
            } else {
                winners.push(SeqWinner {
                    sequence: &binding.sequence,
                    action: binding.action.as_deref(),
                    prec,
                });
            }
        }
        let mut out: Vec<ChordContinuation<'_>> = Vec::with_capacity(winners.len());
        for winner in winners {
            let Some(action) = winner.action else {
                continue;
            };
            let next_chord = winner.sequence.chords()[prefix_len];
            let ends = winner.sequence.len() == prefix_len + 1;
            if let Some(entry) = out
                .iter_mut()
                .find(|e| e.chord.same_keys(&next_chord, platform))
            {
                if ends {
                    entry.action = Some(action);
                } else {
                    entry.has_more = true;
                }
            } else {
                out.push(ChordContinuation {
                    chord: next_chord,
                    action: ends.then_some(action),
                    has_more: !ends,
                });
            }
        }
        out
    }

    /// Detects exact duplicates and prefix clashes (such as `ctrl+k` shadowing `ctrl+k ctrl+c`)
    /// across all entries active on [`Self::effective_platform`].
    ///
    /// Exact duplicates targeting the **same** action (for example cross-platform aliases such as
    /// `"mod+enter, ctrl+enter"` folding to the same chord on Windows and Linux) are excluded;
    /// strict prefix clashes on the same action are still reported because the shorter sequence
    /// shadows or delays the longer one. Entries suppressed by a higher-precedence unconditional
    /// `unbind` (or an `unbind` carrying the exact same predicate) are excluded. Because context
    /// predicates are not evaluated without
    /// a concrete [`KeyContext`], pairs with different predicates are still reported conservatively;
    /// use [`Self::detect_conflicts_in`] to check conflicts inside a specific context.
    pub fn detect_conflicts(&self) -> Vec<KeyConflict> {
        self.detect_conflicts_on(self.effective_platform())
    }

    /// Platform-parameterized variant of [`Self::detect_conflicts`].
    pub fn detect_conflicts_on(&self, platform: KeyPlatform) -> Vec<KeyConflict> {
        if self.bindings.len() < 2 {
            return Vec::new();
        }
        let active: Vec<(usize, &KeyBinding)> = self
            .bindings
            .iter()
            .enumerate()
            .filter(|&(idx, b)| {
                b.action.is_some()
                    && b.active_on(platform)
                    && !unconditionally_unbound(&self.bindings, idx, b, platform)
            })
            .collect();
        let mut conflicts = Vec::new();
        for (pos, &(first, a)) in active.iter().enumerate() {
            for &(second, b) in &active[pos + 1..] {
                if let Some(kind) = classify_conflict(&a.sequence, &b.sequence, platform)
                    && !(kind == KeyConflictKind::Exact && a.action == b.action)
                {
                    conflicts.push(KeyConflict {
                        first,
                        second,
                        kind,
                    });
                }
            }
        }
        conflicts
    }

    /// Detects exact duplicates and prefix clashes among bindings active in `context` on
    /// [`Self::effective_platform`], excluding entries suppressed by a higher-precedence active
    /// explicit `unbind`.
    pub fn detect_conflicts_in(&self, context: &KeyContext) -> Vec<KeyConflict> {
        self.detect_conflicts_in_chain(context, &[context])
    }

    /// Full focus-chain variant of [`Self::detect_conflicts_in`] using `root_to_leaf` (outermost
    /// to focused) for context-depth precedence when resolving explicit `unbind`s.
    pub fn detect_conflicts_in_chain(
        &self,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Vec<KeyConflict> {
        if self.bindings.len() < 2 {
            return Vec::new();
        }
        let platform = self.effective_platform();
        let matching: Vec<(usize, Precedence, &KeyBinding)> = self
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.active_on(platform) && b.when.as_ref().is_none_or(|p| p.matches(resolved))
            })
            .map(|(idx, b)| (idx, precedence_of(b, idx, root_to_leaf), b))
            .collect();
        let active: Vec<(usize, &KeyBinding)> = matching
            .iter()
            .filter(|(_, prec, b)| {
                b.action.is_some()
                    && !matching.iter().any(|(_, u_prec, u)| {
                        u_prec > prec
                            && u.action.is_none()
                            && u.sequence.same_keys(&b.sequence, platform)
                    })
            })
            .map(|&(idx, _, b)| (idx, b))
            .collect();
        let mut conflicts = Vec::new();
        for (pos, &(first, a)) in active.iter().enumerate() {
            for &(second, b) in &active[pos + 1..] {
                if let Some(kind) = classify_conflict(&a.sequence, &b.sequence, platform)
                    && !(kind == KeyConflictKind::Exact && a.action == b.action)
                {
                    conflicts.push(KeyConflict {
                        first,
                        second,
                        kind,
                    });
                }
            }
        }
        conflicts
    }
}
