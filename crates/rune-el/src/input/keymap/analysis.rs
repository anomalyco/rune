//! Keymap continuation queries (for chord HUD/hint overlays) and exact/prefix conflict detection.

use std::cmp::Ordering;
use std::collections::HashMap;

use rune_core::keys::fold;

use crate::{Chord, ChordKey, ChordMod, KeyPlatform};

use super::machine::ChordMachine;
use super::{KeyBinding, KeyContext, KeyPredicate, KeySequence, Keymap, Precedence, precedence_of};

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

const ALL_CHORD_MODS: [ChordMod; 6] = [
    ChordMod::Primary, ChordMod::Ctrl, ChordMod::Alt,
    ChordMod::Shift, ChordMod::Super, ChordMod::Hyper,
];

/// Platform-folded first-chord key matching [`Chord::same_keys`]'s equivalence relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CanonicalChord(ChordKey, u8);

fn canonical_first_chord(sequence: &KeySequence, platform: KeyPlatform) -> Option<CanonicalChord> {
    let chord = sequence.chords().first()?;
    let bits = ALL_CHORD_MODS
        .into_iter()
        .fold(0u8, |acc, m| if chord.has(m) { acc | m.bit() } else { acc });
    Some(CanonicalChord(chord.key(), fold(bits, platform)))
}

#[derive(Default)]
struct ChordBucket<'a> {
    first: Option<(usize, &'a KeyBinding)>,
    rest: Vec<(usize, &'a KeyBinding)>,
    unbinds: Vec<(usize, &'a KeyBinding)>,
}

impl<'a> ChordBucket<'a> {
    fn push(&mut self, idx: usize, binding: &'a KeyBinding) {
        if binding.action.is_none() {
            self.unbinds.push((idx, binding));
        } else if self.first.is_none() {
            self.first = Some((idx, binding));
        } else {
            self.rest.push((idx, binding));
        }
    }

    fn bindings(&self) -> impl Iterator<Item = (usize, &'a KeyBinding)> + '_ {
        self.first.into_iter().chain(self.rest.iter().copied())
    }
}

fn unconditionally_unbound(
    unbinds: &[(usize, &KeyBinding)],
    idx: usize,
    binding: &KeyBinding,
    platform: KeyPlatform,
) -> bool {
    unbinds.iter().any(|&(u_idx, u)| {
        u.sequence.same_keys(&binding.sequence, platform)
            && ((u.when.is_none() && u.priority > binding.priority)
                || (u.when == binding.when && (u.priority, u_idx) > (binding.priority, idx)))
    })
}

fn mode_disjoint(a: &KeyBinding, b: &KeyBinding) -> bool {
    match (a.when.as_ref(), b.when.as_ref()) {
        (Some(pa), Some(pb)) => pa.is_mode_disjoint_from(pb),
        _ => false,
    }
}

fn push_conflict(
    a: (usize, &KeyBinding),
    b: (usize, &KeyBinding),
    platform: KeyPlatform,
    skip_disjoint_modes: bool,
    conflicts: &mut Vec<KeyConflict>,
) {
    let ((first, a), (second, b)) = if a.0 < b.0 { (a, b) } else { (b, a) };
    if skip_disjoint_modes && mode_disjoint(a, b) {
        return;
    }
    if let Some(kind) = classify_conflict(&a.sequence, &b.sequence, platform)
        && !(kind == KeyConflictKind::Exact
            && a.action == b.action
            && a.capture_spec() == b.capture_spec())
    {
        conflicts.push(KeyConflict { first, second, kind });
    }
}

/// Appends exact duplicates (different actions) and prefix clashes between each pair in `active`.
fn pairwise_conflicts(
    active: &[(usize, &KeyBinding)],
    platform: KeyPlatform,
    skip_disjoint_modes: bool,
    conflicts: &mut Vec<KeyConflict>,
) {
    for (pos, &a) in active.iter().enumerate() {
        for &b in &active[pos + 1..] {
            push_conflict(a, b, platform, skip_disjoint_modes, conflicts);
        }
    }
}

/// Buckets entries active on `platform` by canonical first chord via SipHash [`HashMap`] (keymaps
/// may come from untrusted user/workspace/plugin configs); returns `None` if `< 2` are bound.
fn bucket_active_bindings(
    bindings: &[KeyBinding],
    platform: KeyPlatform,
) -> Option<(HashMap<CanonicalChord, ChordBucket<'_>>, ChordBucket<'_>)> {
    let has_two = bindings.len() >= 2
        && bindings.iter().filter(|b| b.action.is_some() && b.active_on(platform)).nth(1).is_some();
    if !has_two { return None; }
    let mut buckets: HashMap<CanonicalChord, ChordBucket<'_>> = HashMap::new();
    let mut empty = ChordBucket::default();
    for (idx, binding) in bindings.iter().enumerate() {
        if !binding.active_on(platform) { continue; }
        match canonical_first_chord(&binding.sequence, platform) {
            Some(key) => buckets.entry(key).or_default().push(idx, binding),
            None => empty.push(idx, binding),
        }
    }
    Some((buckets, empty))
}

fn collect_bucketed_conflicts<'a>(
    buckets: &HashMap<CanonicalChord, ChordBucket<'a>>,
    empty: &ChordBucket<'a>,
    platform: KeyPlatform,
    skip_disjoint_modes: bool,
    mut active_in: impl FnMut(&ChordBucket<'a>, &mut Vec<(usize, &'a KeyBinding)>),
) -> Vec<KeyConflict> {
    let mut empty_active: Vec<(usize, &'a KeyBinding)> = Vec::new();
    if empty.first.is_some() { active_in(empty, &mut empty_active); }
    let mut conflicts: Vec<KeyConflict> = Vec::new();
    if empty_active.len() >= 2 {
        pairwise_conflicts(&empty_active, platform, skip_disjoint_modes, &mut conflicts);
    }
    let mut active: Vec<(usize, &'a KeyBinding)> = Vec::new();
    for bucket in buckets.values() {
        if bucket.first.is_none() || (bucket.rest.is_empty() && empty_active.is_empty()) { continue; }
        active.clear();
        active_in(bucket, &mut active);
        if active.len() >= 2 {
            pairwise_conflicts(&active, platform, skip_disjoint_modes, &mut conflicts);
        }
        for &a in &empty_active {
            for &b in &active {
                push_conflict(a, b, platform, skip_disjoint_modes, &mut conflicts);
            }
        }
    }
    if conflicts.len() >= 2 {
        rune_core::sort::small_sort_unstable_by(&mut conflicts, |a, b| (a.first, a.second) < (b.first, b.second));
    }
    conflicts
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
        let matches = |c: &[Chord]| prefix.iter().zip(c).all(|(a, b)| a.same_keys(b, platform));
        self.continuations_for_prefix(prefix.len(), matches, platform, resolved, root_to_leaf)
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
        if machine.pending_capture().is_some() {
            return Vec::new();
        }
        let keys = machine.pending_keys();
        let platform = self.effective_platform();
        let matches = |c: &[Chord]| {
            keys.iter()
                .zip(c)
                .all(|(k, b)| k.as_stroke().matches(b, platform))
        };
        self.continuations_for_prefix(keys.len(), matches, platform, resolved, root_to_leaf)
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
        let mut winners: Vec<(&KeySequence, Option<&str>, bool, Precedence)> = Vec::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            let chords = binding.sequence.chords();
            if !binding.active_on(platform)
                || chords.len() <= prefix_len
                || !matches_prefix(chords)
                || !binding.when.as_ref().is_none_or(|p| p.matches(resolved))
            {
                continue;
            }
            let prec = precedence_of(binding, idx, root_to_leaf);
            let winner = (
                &binding.sequence,
                binding.action.as_deref(),
                binding.capture_spec().is_some(),
                prec,
            );
            match winners
                .iter_mut()
                .find(|w| w.0.same_keys(&binding.sequence, platform))
            {
                Some(existing) if winner.3 > existing.3 => *existing = winner,
                Some(_) => {}
                None => winners.push(winner),
            }
        }
        let mut out: Vec<ChordContinuation<'_>> = Vec::with_capacity(winners.len());
        for (sequence, action, has_capture, _) in winners {
            let Some(action) = action else { continue };
            let next_chord = sequence.chords()[prefix_len];
            let ends = sequence.len() == prefix_len + 1;
            match out
                .iter_mut()
                .find(|e| e.chord.same_keys(&next_chord, platform))
            {
                Some(entry) if ends => {
                    entry.action = Some(action);
                    if has_capture {
                        entry.has_more = true;
                    }
                }
                Some(entry) => entry.has_more = true,
                None => out.push(ChordContinuation {
                    chord: next_chord,
                    action: ends.then_some(action),
                    has_more: !ends || has_capture,
                }),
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
    /// predicates are not evaluated without a concrete [`KeyContext`], pairs with different
    /// predicates are still reported conservatively; use [`Self::detect_conflicts_in`] to check conflicts inside a specific context.
    pub fn detect_conflicts(&self) -> Vec<KeyConflict> {
        self.detect_conflicts_on(self.effective_platform())
    }

    /// Platform-parameterized variant of [`Self::detect_conflicts`].
    pub fn detect_conflicts_on(&self, platform: KeyPlatform) -> Vec<KeyConflict> {
        let Some((buckets, empty)) = bucket_active_bindings(&self.bindings, platform) else {
            return Vec::new();
        };
        collect_bucketed_conflicts(&buckets, &empty, platform, false, |bucket, active| {
            if bucket.unbinds.is_empty() {
                active.extend(bucket.bindings());
            } else {
                active.extend(bucket.bindings().filter(|&(idx, b)| {
                    !unconditionally_unbound(&bucket.unbinds, idx, b, platform)
                }));
            }
        })
    }

    /// Detects exact duplicates and prefix clashes across all entries active on
    /// [`Self::effective_platform`], skipping pairs whose mode predicates are disjoint.
    pub fn detect_conflicts_by_mode(&self) -> Vec<KeyConflict> {
        self.detect_conflicts_by_mode_on(self.effective_platform())
    }

    /// Platform-parameterized variant of [`Self::detect_conflicts_by_mode`].
    pub fn detect_conflicts_by_mode_on(&self, platform: KeyPlatform) -> Vec<KeyConflict> {
        let Some((buckets, empty)) = bucket_active_bindings(&self.bindings, platform) else {
            return Vec::new();
        };
        collect_bucketed_conflicts(&buckets, &empty, platform, true, |bucket, active| {
            let keep = |b: &KeyBinding| {
                !b.when.as_ref().is_some_and(|p| p.is_mode_disjoint_from(p))
            };
            if bucket.unbinds.is_empty() {
                active.extend(bucket.bindings().filter(|(_, b)| keep(b)));
            } else {
                active.extend(bucket.bindings().filter(|&(idx, b)| {
                    keep(b) && !unconditionally_unbound(&bucket.unbinds, idx, b, platform)
                }));
            }
        })
    }

    /// Detects exact duplicates and prefix clashes that can occur in `mode` on
    /// [`Self::effective_platform`].
    pub fn detect_conflicts_for_mode(&self, mode: &str) -> Vec<KeyConflict> {
        self.detect_conflicts_for_mode_on(mode, self.effective_platform())
    }

    /// Platform-parameterized variant of [`Self::detect_conflicts_for_mode`].
    pub fn detect_conflicts_for_mode_on(
        &self,
        mode: &str,
        platform: KeyPlatform,
    ) -> Vec<KeyConflict> {
        let Some((buckets, empty)) = bucket_active_bindings(&self.bindings, platform) else {
            return Vec::new();
        };
        let target = KeyPredicate::mode(mode);
        collect_bucketed_conflicts(&buckets, &empty, platform, true, |bucket, active| {
            active.extend(bucket.bindings().filter(|(_, b)| {
                b.when.as_ref().is_none_or(|p| {
                    !p.is_mode_disjoint_from(&target) && !p.is_mode_disjoint_from(p)
                })
            }));
            if active.is_empty() || bucket.unbinds.is_empty() {
                return;
            }
            active.retain(|&(idx, b)| {
                !bucket.unbinds.iter().any(|&(u_idx, u)| {
                    u.sequence.same_keys(&b.sequence, platform)
                        && ((u.when.is_none() && u.priority > b.priority)
                            || (u.when == b.when && (u.priority, u_idx) > (b.priority, idx))
                            || (u.when.as_ref() == Some(&target)
                                && (u.priority > b.priority
                                    || (b.when.is_none() && u.priority >= b.priority))))
                })
            });
        })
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
        if self.bindings.len() < 2 { return Vec::new(); }
        let platform = self.effective_platform();
        let Some((buckets, empty)) = bucket_active_bindings(&self.bindings, platform) else {
            return Vec::new();
        };
        let mut active_unbinds: Vec<(Precedence, &KeyBinding)> = Vec::new();
        collect_bucketed_conflicts(&buckets, &empty, platform, false, |bucket, active| {
            active.extend(bucket.bindings().filter(|(_, b)| b.when.as_ref().is_none_or(|p| p.matches(resolved))));
            if active.is_empty() || bucket.unbinds.is_empty() { return; }
            active_unbinds.clear();
            active_unbinds.extend(
                bucket.unbinds.iter().copied()
                    .filter(|(_, u)| u.when.as_ref().is_none_or(|p| p.matches(resolved)))
                    .map(|(u_idx, u)| (precedence_of(u, u_idx, root_to_leaf), u)),
            );
            if active_unbinds.is_empty() { return; }
            active.retain(|&(idx, b)| {
                let mut prec: Option<Precedence> = None;
                !active_unbinds.iter().any(|&(u_prec, u)| {
                    u.priority >= b.priority
                        && u.sequence.same_keys(&b.sequence, platform)
                        && u_prec > *prec.get_or_insert_with(|| precedence_of(b, idx, root_to_leaf))
                })
            });
        })
    }
}

#[cfg(test)]
mod fast_lookup_tests {
    use super::super::KeyPredicate;
    use super::*;

    fn ref_pairwise(active: &[(usize, &KeyBinding)], platform: KeyPlatform) -> Vec<KeyConflict> {
        let mut out = Vec::new();
        for (pos, &(first, a)) in active.iter().enumerate() {
            for &(second, b) in &active[pos + 1..] {
                if let Some(kind) = classify_conflict(&a.sequence, &b.sequence, platform)
                    && !(kind == KeyConflictKind::Exact && a.action == b.action)
                {
                    out.push(KeyConflict { first, second, kind });
                }
            }
        }
        out
    }

    fn ref_detect_on(keymap: &Keymap, platform: KeyPlatform) -> Vec<KeyConflict> {
        let bindings = keymap.bindings();
        let active: Vec<(usize, &KeyBinding)> = bindings
            .iter()
            .enumerate()
            .filter(|&(idx, b)| {
                b.action.is_some()
                    && b.active_on(platform)
                    && !bindings.iter().enumerate().any(|(u_idx, u)| {
                        u.action.is_none()
                            && u.active_on(platform)
                            && u.sequence.same_keys(&b.sequence, platform)
                            && ((u.when.is_none() && u.priority > b.priority)
                                || (u.when == b.when && (u.priority, u_idx) > (b.priority, idx)))
                    })
            })
            .collect();
        ref_pairwise(&active, platform)
    }

    fn ref_detect_in_chain(
        keymap: &Keymap,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Vec<KeyConflict> {
        let platform = keymap.effective_platform();
        let matching: Vec<(usize, Precedence, &KeyBinding)> = keymap
            .bindings()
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
        ref_pairwise(&active, platform)
    }

    #[test]
    fn canonical_first_chord_and_single_active_fast_paths() {
        let mod_k = KeySequence::new("mod+k");
        let ctrl_k = KeySequence::new("ctrl+k");
        let cmd_k = KeySequence::new("cmd+k");
        assert_eq!(canonical_first_chord(&mod_k, KeyPlatform::Linux), canonical_first_chord(&ctrl_k, KeyPlatform::Linux));
        assert_eq!(canonical_first_chord(&mod_k, KeyPlatform::Windows), canonical_first_chord(&ctrl_k, KeyPlatform::Windows));
        assert_ne!(canonical_first_chord(&mod_k, KeyPlatform::Mac), canonical_first_chord(&ctrl_k, KeyPlatform::Mac));
        assert_eq!(canonical_first_chord(&mod_k, KeyPlatform::Mac), canonical_first_chord(&cmd_k, KeyPlatform::Mac));
        assert_ne!(canonical_first_chord(&mod_k, KeyPlatform::Linux), canonical_first_chord(&cmd_k, KeyPlatform::Linux));

        let empty_ctx = KeyContext::new();
        assert!(Keymap::new().detect_conflicts_on(KeyPlatform::Linux).is_empty());
        assert!(Keymap::new().bind("mod+k", "a").detect_conflicts_on(KeyPlatform::Linux).is_empty());
        let unbinds_only = Keymap::new().unbind("mod+k").unbind("ctrl+k").bind("mod+k", "a");
        assert!(unbinds_only.detect_conflicts_on(KeyPlatform::Linux).is_empty());
        assert!(unbinds_only.detect_conflicts_in_chain(&empty_ctx, &[]).is_empty());

        let one_linux = Keymap::new()
            .platform(KeyPlatform::Linux)
            .with_binding(KeyBinding::new(KeySequence::new("cmd+k"), "m1").platform(KeyPlatform::Mac))
            .with_binding(KeyBinding::new(KeySequence::new("cmd+k"), "m2").platform(KeyPlatform::Mac))
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+k"), "l1").platform(KeyPlatform::Linux));
        assert!(one_linux.detect_conflicts_on(KeyPlatform::Linux).is_empty());
        assert!(one_linux.detect_conflicts_in_chain(&empty_ctx, &[]).is_empty());
        assert_eq!(one_linux.detect_conflicts_on(KeyPlatform::Mac).len(), 1);
    }

    #[test]
    fn detect_conflicts_matches_reference_across_platforms_and_chains() {
        let km = Keymap::new()
            .bind("mod+k", "a_mod_k")
            .bind("ctrl+k ctrl+c", "a_ctrl_kc")
            .bind("cmd+k ctrl+d", "a_cmd_kd")
            .bind("mod+ctrl+k", "a_mod_ctrl_k")
            .bind("mod+cmd+k", "a_mod_cmd_k")
            .bind("ctrl+k", "a_ctrl_k")
            .bind("cmd+k", "a_cmd_k")
            .bind("mod+s", "save")
            .bind("ctrl+s", "save")
            .bind("cmd+s", "save_cmd")
            .bind("g c c", "gcc")
            .bind("g", "goto")
            .bind("g c", "gc")
            .with_binding(KeyBinding::new(KeySequence::single(Chord::new(ChordKey::Char('\u{00C9}'))), "upper_e"))
            .with_binding(KeyBinding::new(KeySequence::single(Chord::new(ChordKey::Char('\u{00E9}'))), "lower_e"))
            .with_binding(KeyBinding::new(KeySequence::single(Chord::new(ChordKey::Char('{'))), "brace"))
            .bind("shift+[", "shift_bracket")
            .bind("alt+hyper+f1", "ah_f1_a")
            .bind("hyper+alt+f1 x", "ah_f1_b")
            .with_binding(KeyBinding::unbind(KeySequence::new("ctrl+z")).priority(5))
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+z"), "z1").when(KeyPredicate::new("Editor")))
            .with_binding(KeyBinding::new(KeySequence::new("mod+z"), "z2").when(KeyPredicate::new("Editor")))
            .bind_when("ctrl+p", "Root", "p_root")
            .bind_when("ctrl+p ctrl+x", "Leaf", "p_leaf")
            .unbind_when("ctrl+p", "Leaf")
            .bind("ctrl+u", "u1")
            .unbind("mod+u")
            .bind("ctrl+u ctrl+v", "u2")
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+w"), "w_mac").platform(KeyPlatform::Mac))
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+w"), "w_win").platform(KeyPlatform::Windows));

        let empty = KeyContext::new();
        let root = KeyContext::new().with_tag("Root").with_tag("Editor");
        let leaf = KeyContext::new().with_tag("Leaf");
        let unset = KeyContext::new().with_unset_tag("Editor");
        let res_rl = KeyContext::resolve([&leaf, &root]);
        let res_ru = KeyContext::resolve([&unset, &root]);
        let chains: &[(&KeyContext, &[&KeyContext])] = &[
            (&empty, &[]),
            (&root, &[&root]),
            (&res_rl, &[&root, &leaf]),
            (&res_ru, &[&root, &unset]),
        ];

        for platform in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
            let expected_on = ref_detect_on(&km, platform);
            assert!(!expected_on.is_empty());
            let plat_km = km.clone().platform(platform);
            for _ in 0..8 {
                let got_on = km.detect_conflicts_on(platform);
                assert_eq!(got_on, expected_on, "detect_conflicts_on mismatch on {platform:?}");
                assert!(got_on.windows(2).all(|w| (w[0].first, w[0].second) < (w[1].first, w[1].second)));
            }
            for &(resolved, chain) in chains {
                let expected_in = ref_detect_in_chain(&plat_km, resolved, chain);
                for _ in 0..4 {
                    let got_in = plat_km.detect_conflicts_in_chain(resolved, chain);
                    assert_eq!(got_in, expected_in, "detect_conflicts_in_chain mismatch on {platform:?}");
                    assert!(got_in.windows(2).all(|w| (w[0].first, w[0].second) < (w[1].first, w[1].second)));
                }
            }
        }
    }
}
