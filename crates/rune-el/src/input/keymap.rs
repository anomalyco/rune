//! Core keymap engine: focus-scoped [`KeyContext`] predicates, multi-keystroke [`KeySequence`]
//! chords, comma-separated alternative [`KeyBindings`], explicit [`ChordMachine`] pending-sequence
//! state, continuation hints, exact/prefix conflict detection, [`KeyBinding`] priority rules, and
//! typed/string [`Action`] IDs.

use std::cmp::Reverse;
use std::fmt;
use std::time::Duration;

use crate::{Chord, Key, KeyEvent, KeyModifierState, KeyPlatform, PhysicalKeyCode};

mod analysis;
mod binding;
mod bindings;
pub(crate) mod index;
#[doc(hidden)] pub mod machine;
mod modal;
mod predicate;
mod sequence;

pub use analysis::{ChordContinuation, KeyConflict, KeyConflictKind};
pub use binding::{ActionScope, KeyBinding};
pub use bindings::{KeyBindings, fold_ctrl_char, fold_ctrl_char_on, types_character};
pub use machine::{
    BufferedKey, ChordEffect, ChordEvent, ChordMachine, ChordState, MAX_PENDING_STROKES,
    PendingScope,
};
pub use modal::{
    CaptureClass, CaptureSpec, ChordTimeoutPolicy, CountConfig, DEFAULT_AMBIGUOUS_TIMEOUT_SECS,
    DEFAULT_MAX_COUNT, KeymapOutcome, KeymapStep, MatchOptions, MatchedAction, MatchedCandidate,
    PendingCapture, PendingState, ResolvedMatch, ime_cancels_pending,
};
pub use predicate::{KeyContext, KeyPredicate};
pub use sequence::KeySequence;

/// Default timeout before an incomplete multi-keystroke chord sequence expires and replays
/// buffered keys (1.0 s on the runtime clock).
pub const DEFAULT_CHORD_TIMEOUT_SECS: f64 = 1.0;

/// A typed marker for a focus-scoped command dispatched through a [`Keymap`],
/// [`Tx::dispatch_typed_action`](crate::Tx::dispatch_typed_action), or
/// [`Runtime::dispatch_typed_action`](crate::Runtime::dispatch_typed_action).
///
/// Every typed action maps onto a stable string command ID (`Self::ID`), aligning directly with
/// `MenuItem::id`, command palettes, and user-editable keymap configuration files. The same
/// handler can be registered or triggered by either its typed `Action` or raw string ID.
pub trait Action: 'static {
    /// Stable command identifier (for example `"file.save"` or `"editor.comment_line"`).
    const ID: &'static str;
}

/// Error returned when parsing a [`KeySequence`], [`KeyBindings`], or [`KeyPredicate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeymapError(String);

impl KeymapError {
    #[doc(hidden)] pub fn sequence(input: &str, detail: &str) -> Self {
        Self(format!("invalid key sequence {input:?}: {detail}"))
    }

    #[doc(hidden)] pub fn alternatives(input: &str, detail: &str) -> Self {
        Self(format!("invalid key bindings {input:?}: {detail}"))
    }

    #[doc(hidden)] pub fn predicate(input: &str, detail: &str) -> Self {
        Self(format!("invalid key predicate {input:?}: {detail}"))
    }
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeymapError {}

/// Precedence key comparing two bindings whose predicates both match the resolved context.
/// Higher tuples win.
type Precedence = (i32, Option<usize>, bool, usize, usize);

#[inline]
fn precedence_of(binding: &KeyBinding, index: usize, root_to_leaf: &[&KeyContext]) -> Precedence {
    match &binding.when {
        Some(pred) => (
            binding.priority,
            pred.deepest_setter_depth(root_to_leaf),
            true,
            pred.specificity(),
            index,
        ),
        None => (binding.priority, None, false, 0, index),
    }
}

/// Borrowed view of one keystroke for layout-aware chord matching against a [`Keymap`].
#[derive(Clone, Copy, Debug)]
pub struct StrokeRef<'a> {
    pub ev: &'a KeyEvent,
    pub key_base: Option<char>,
    pub physical_key: Option<PhysicalKeyCode>,
    pub key_modifier_state: KeyModifierState,
    /// Optional [`KeyPlatform`] carried from [`Tx::key_platform`](crate::Tx::key_platform) via
    /// [`Self::from_tx`]; used by [`Keymap::match_strokes`] when the keymap has no explicit
    /// [`Keymap::platform`] override.
    pub key_platform: Option<KeyPlatform>,
}

impl<'a> StrokeRef<'a> {
    /// Creates a [`StrokeRef`] from a bare [`KeyEvent`] with no layout base key, physical key, or
    /// extended modifier flags.
    #[inline]
    pub fn from_event(ev: &'a KeyEvent) -> Self {
        Self {
            ev,
            key_base: None,
            physical_key: None,
            key_modifier_state: KeyModifierState::default(),
            key_platform: None,
        }
    }

    /// Creates a [`StrokeRef`] from `ev` and the active layout, modifier, and key-platform
    /// metadata on [`Tx`](crate::Tx).
    #[inline]
    pub fn from_tx(ev: &'a KeyEvent, tx: &crate::Tx) -> Self {
        Self {
            ev,
            key_base: tx.key_base(),
            physical_key: tx.physical_key(),
            key_modifier_state: tx.key_modifier_state(),
            key_platform: Some(tx.key_platform()),
        }
    }

    /// Returns whether this stroke matches `chord` on `platform`, folding ASCII C0 control
    /// characters (`U+0001..=U+001A` with Control held -> `'a'..='z'`) without allocating.
    ///
    /// Shifted comma (`Shift+,` arriving as `'<'`) is handled directly by `Chord`'s layout and
    /// US-unshifted matching without rewriting `'<'` into `','`, so `mod+shift+comma` matches
    /// without falsely matching plain `mod+comma`.
    #[inline]
    pub fn matches(&self, chord: &Chord, platform: KeyPlatform) -> bool {
        if chord.matches_with(
            self.ev,
            self.key_base,
            self.physical_key,
            Some(self.key_modifier_state),
            platform,
        ) {
            return true;
        }
        let Some(letter) = fold_ctrl_char_on(self.ev, platform) else {
            return false;
        };
        let folded = KeyEvent {
            key: Key::Command(letter),
            mods: self.ev.mods,
        };
        chord.matches_with(
            &folded,
            self.key_base,
            self.physical_key,
            Some(self.key_modifier_state),
            platform,
        )
    }
}

/// Result of matching a slice of strokes against a [`Keymap`] in a resolved context.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StrokeMatch {
    /// Matching exact-length candidates sorted highest-precedence first. `None` denotes an
    /// explicit unbind, which stops dispatch before lower-precedence candidates.
    pub exact: Vec<Option<String>>,
    /// Whether at least one active, non-unbound binding extends this stroke slice with additional
    /// strokes.
    pub has_longer_prefix: bool,
    /// Representative chord for the last stroke (taken from the highest-precedence matching
    /// prefix or exact binding), used for pending-sequence UI feedback.
    pub last_chord: Option<Chord>,
}

/// Declarative, opt-in keymap mapping single- and multi-keystroke [`KeySequence`]s to string
/// command IDs under optional [`KeyPredicate`] guards.
///
/// Precedence among matching bindings (highest wins):
/// 1. Higher explicit [`KeyBinding::priority`] (default `0`).
/// 2. Deeper focus-chain node defining a tag or key referenced by the predicate (innermost
///    focused context beats outer ancestor context).
/// 3. Conditional binding (`when`) over unconditional global binding.
/// 4. Higher predicate leaf-atom count (`Editor && mode == normal` beats `Editor`).
/// 5. Later registration index (user overrides appended after defaults win ties).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keymap {
    bindings: Vec<KeyBinding>,
    chord_timeout: Duration,
    platform: Option<KeyPlatform>,
    timeout_policy: Option<ChordTimeoutPolicy>,
    leader: Option<KeySequence>,
}

impl Default for Keymap {
    fn default() -> Self {
        Self::new()
    }
}

impl Keymap {
    /// Creates an empty keymap using [`DEFAULT_CHORD_TIMEOUT_SECS`] (1.0 s) and the host platform.
    pub fn new() -> Self {
        Self {
            bindings: Vec::new(),
            chord_timeout: Duration::from_secs_f64(DEFAULT_CHORD_TIMEOUT_SECS),
            platform: None,
            timeout_policy: None,
            leader: None,
        }
    }

    /// Appends an unconditional binding. Panics if `sequence` fails to parse.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind(mut self, sequence: &str, action: impl Into<String>) -> Self {
        let seq = match self.parse_sequence(sequence) {
            Ok(seq) => seq,
            Err(e) => sequence::invalid_literal(&e),
        };
        self.bindings.push(KeyBinding::new(seq, action));
        self
    }

    /// Appends a context-guarded binding. Panics if `sequence` or `when` fails to parse.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_when(mut self, sequence: &str, when: &str, action: impl Into<String>) -> Self {
        let seq = match self.parse_sequence(sequence) {
            Ok(seq) => seq,
            Err(e) => sequence::invalid_literal(&e),
        };
        self.bindings
            .push(KeyBinding::new(seq, action).when(KeyPredicate::new(when)));
        self
    }

    /// Appends unconditional bindings parsed via [`KeyBindings::parse_alternatives`] (comma
    /// separates alternatives, whitespace separates chord strokes; `"none"` / `""` adds nothing).
    /// Panics if `spec` fails to parse.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_alternatives(mut self, spec: &str, action: impl Into<String>) -> Self {
        let parsed = match self.parse_alternatives(spec) {
            Ok(parsed) => parsed,
            Err(e) => sequence::invalid_literal(&e),
        };
        self.push_alternatives(parsed, action);
        self
    }

    /// Appends context-guarded bindings parsed via [`KeyBindings::parse_alternatives`]. Panics if
    /// `spec` or `when` fails to parse.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_alternatives_when(self, spec: &str, when: &str, action: impl Into<String>) -> Self {
        self.try_bind_alternatives_when(spec, when, action)
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// Appends an unconditional binding for typed action `A`. Panics if `sequence` is invalid.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_action<A: Action>(self, sequence: &str) -> Self {
        self.bind(sequence, A::ID)
    }

    /// Appends a context-guarded binding for typed action `A`.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn bind_action_when<A: Action>(self, sequence: &str, when: &str) -> Self {
        self.bind_when(sequence, when, A::ID)
    }

    /// Fallible version of [`Self::bind`] for user-editable configuration files.
    pub fn try_bind(
        mut self,
        sequence: &str,
        action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        let seq = self.parse_sequence(sequence)?;
        self.bindings.push(KeyBinding::new(seq, action));
        Ok(self)
    }

    /// Fallible version of [`Self::bind_when`] for user-editable configuration files.
    pub fn try_bind_when(
        mut self,
        sequence: &str,
        when: &str,
        action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        let seq = self.parse_sequence(sequence)?;
        self.bindings
            .push(KeyBinding::new(seq, action).when(KeyPredicate::parse(when)?));
        Ok(self)
    }

    /// Fallible version of [`Self::bind_alternatives`] for saved shortcut settings.
    pub fn try_bind_alternatives(
        mut self,
        spec: &str,
        action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        let parsed = self.parse_alternatives(spec)?;
        self.push_alternatives(parsed, action);
        Ok(self)
    }

    /// Fallible version of [`Self::bind_alternatives_when`] for saved shortcut settings.
    pub fn try_bind_alternatives_when(
        mut self,
        spec: &str,
        when: &str,
        action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        let parsed = self.parse_alternatives(spec)?;
        let predicate = KeyPredicate::parse(when)?;
        if parsed.is_empty() {
            return Ok(self);
        }
        self.push_alternatives_when(parsed, predicate, action.into());
        Ok(self)
    }

    /// Non-generic body of [`Self::try_bind_alternatives_when`] for non-empty `parsed`.
    fn push_alternatives_when(&mut self, parsed: KeyBindings, predicate: KeyPredicate, action: String) {
        for (rank, seq) in parsed.into_iter().enumerate() {
            self.bindings.push(
                KeyBinding::new(seq, action.clone())
                    .when(predicate.clone())
                    .with_alt_rank(rank),
            );
        }
    }

    /// Appends an unconditional unbind entry suppressing lower-precedence bindings for `sequence`.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn unbind(mut self, sequence: &str) -> Self {
        let seq = match self.parse_sequence(sequence) {
            Ok(seq) => seq,
            Err(e) => sequence::invalid_literal(&e),
        };
        self.bindings.push(KeyBinding::unbind(seq));
        self
    }

    /// Appends a context-guarded unbind entry for `sequence`.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn unbind_when(mut self, sequence: &str, when: &str) -> Self {
        let seq = match self.parse_sequence(sequence) {
            Ok(seq) => seq,
            Err(e) => sequence::invalid_literal(&e),
        };
        self.bindings
            .push(KeyBinding::unbind(seq).when(KeyPredicate::new(when)));
        self
    }

    /// Appends a pre-built [`KeyBinding`] in place.
    pub fn push(&mut self, binding: KeyBinding) -> &mut Self {
        self.bindings.push(binding);
        self
    }

    /// Appends all alternative sequences in `bindings` for `action` in order.
    pub fn push_alternatives(
        &mut self,
        bindings: KeyBindings,
        action: impl Into<String>,
    ) -> &mut Self {
        if bindings.is_empty() {
            return self;
        }
        self.push_alternatives_owned(bindings, action.into())
    }

    /// Non-generic body of [`Self::push_alternatives`] for non-empty `bindings`.
    fn push_alternatives_owned(&mut self, bindings: KeyBindings, action: String) -> &mut Self {
        for (rank, seq) in bindings.into_iter().enumerate() {
            self.bindings
                .push(KeyBinding::new(seq, action.clone()).with_alt_rank(rank));
        }
        self
    }

    /// Replaces all existing bindings targeting `action` with `bindings` in place (reclaiming
    /// replaced entries without leaking memory).
    ///
    /// Preserves `when`, `platform`, `priority`, `scope`, and `capture` from the first existing
    /// entry targeting `action` that is active on [`Self::effective_platform`] (falling back to
    /// the first entry for `action`, or unconditional focus-local priority `0` when `action` was
    /// not previously bound) so rebinding a scoped command preserves its isolation and fallback
    /// metadata. Passing an empty [`KeyBindings`] removes every entry targeting `action`. Use
    /// [`Self::replace_action_bindings_with`] to supply explicit metadata.
    pub fn replace_action_bindings(&mut self, action: &str, bindings: KeyBindings) -> &mut Self {
        let platform = self.effective_platform();
        let template = self
            .bindings
            .iter()
            .find(|b| b.action.as_deref() == Some(action) && b.active_on(platform))
            .or_else(|| {
                self.bindings
                    .iter()
                    .find(|b| b.action.as_deref() == Some(action))
            })
            .map(|b| (
                b.when.clone(),
                b.platform,
                b.priority,
                b.scope,
                b.capture_spec().cloned(),
            ));
        let (when, target_platform, priority, scope, capture) =
            template.unwrap_or((None, None, 0, ActionScope::FocusLocal, None));
        self.replace_action_bindings_with(action, bindings, |mut entry| {
            entry = entry.priority(priority).scope(scope);
            if let Some(pred) = &when {
                entry = entry.when(pred.clone());
            }
            if let Some(p) = target_platform {
                entry = entry.platform(p);
            }
            if let Some(spec) = &capture {
                entry = entry.capture(spec.clone());
            }
            entry
        })
    }

    /// Replaces all existing bindings targeting `action` with `bindings`, applying `configure` to
    /// each newly inserted [`KeyBinding`] (for example to attach an explicit `when` predicate,
    /// platform filter, or priority).
    pub fn replace_action_bindings_with(
        &mut self,
        action: &str,
        bindings: KeyBindings,
        configure: impl Fn(KeyBinding) -> KeyBinding,
    ) -> &mut Self {
        self.bindings
            .retain(|b| b.action.as_deref() != Some(action));
        for (rank, seq) in bindings.into_iter().enumerate() {
            let entry = configure(KeyBinding::new(seq, action.to_owned())).with_alt_rank(rank);
            self.bindings.push(entry);
        }
        self
    }

    /// Builder that appends a pre-built [`KeyBinding`].
    pub fn with_binding(mut self, binding: KeyBinding) -> Self {
        self.bindings.push(binding);
        self
    }

    /// Appends an iterator of [`KeyBinding`]s in place.
    pub fn extend_bindings(&mut self, bindings: impl IntoIterator<Item = KeyBinding>) -> &mut Self {
        self.bindings.extend(bindings);
        self
    }

    /// Sets the timeout before a pending multi-keystroke sequence expires and replays.
    /// Passing [`Duration::ZERO`] resets to [`DEFAULT_CHORD_TIMEOUT_SECS`].
    pub fn chord_timeout(mut self, timeout: Duration) -> Self {
        self.set_chord_timeout(timeout);
        self
    }

    /// Updates the pending chord timeout in place. Passing [`Duration::ZERO`] resets to
    /// [`DEFAULT_CHORD_TIMEOUT_SECS`].
    pub fn set_chord_timeout(&mut self, timeout: Duration) -> &mut Self {
        let secs = timeout.as_secs_f64();
        self.chord_timeout = if secs.is_finite() && secs > 0.0 {
            timeout
        } else {
            Duration::from_secs_f64(DEFAULT_CHORD_TIMEOUT_SECS)
        };
        self.timeout_policy = None;
        self
    }

    /// Overrides the [`KeyPlatform`] used to resolve `mod` and platform-filtered bindings
    /// (useful in tests or for user-selectable keymap presets).
    pub fn platform(mut self, platform: KeyPlatform) -> Self {
        self.platform = Some(platform);
        self
    }

    /// All registered bindings in insertion order.
    #[inline]
    pub fn bindings(&self) -> &[KeyBinding] {
        &self.bindings
    }

    /// Number of registered bindings.
    #[inline]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// Whether this keymap has no bindings.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Whether this keymap registers at least one [`ActionScope::WindowFallback`] binding.
    #[inline]
    #[doc(hidden)] pub fn has_window_fallback(&self) -> bool {
        self.bindings
            .iter()
            .any(|b| b.scope == ActionScope::WindowFallback)
    }

    /// Pending chord timeout duration.
    #[inline]
    pub fn timeout(&self) -> Duration {
        self.chord_timeout
    }

    /// Pending chord timeout in seconds.
    #[inline]
    #[doc(hidden)] pub fn timeout_secs(&self) -> f64 {
        self.chord_timeout.as_secs_f64()
    }

    /// Effective platform used when resolving bindings.
    #[inline]
    pub fn effective_platform(&self) -> KeyPlatform {
        self.platform.unwrap_or_else(KeyPlatform::current)
    }

    /// All bindings in this keymap targeting `action`, in registration order.
    pub fn bindings_for_action<'a>(
        &'a self,
        action: &'a str,
    ) -> impl Iterator<Item = &'a KeyBinding> {
        self.bindings
            .iter()
            .filter(move |b| b.action.as_deref() == Some(action))
    }

    /// Returns the human-readable shortcut label of the highest-precedence active binding for
    /// `action` under `context`, excluding sequences shadowed by a higher-precedence binding or
    /// unbind.
    ///
    /// Within a single alternative group added via [`Self::bind_alternatives`] (or
    /// [`Self::push_alternatives`] / [`Self::replace_action_bindings`]), prefers the first
    /// unshadowed alternative in listed order (matching [`KeyBindings::label`]).
    pub fn shortcut_label(&self, action: &str, context: &KeyContext) -> Option<String> {
        self.shortcut_label_in(action, context, &[context])
    }

    #[doc(hidden)] pub fn shortcut_label_in(
        &self,
        action: &str,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Option<String> {
        self.shortcut_label_in_on(action, resolved, root_to_leaf, KeyPlatform::current())
    }

    #[doc(hidden)] pub fn shortcut_label_in_on(
        &self,
        action: &str,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
        fallback_platform: KeyPlatform,
    ) -> Option<String> {
        type LabelPrecedence = (i32, Option<usize>, bool, usize, usize, Reverse<u32>);
        let platform = self.platform.unwrap_or(fallback_platform);
        let mut best: Option<(LabelPrecedence, &KeySequence)> = None;
        for (idx, binding) in self.bindings.iter().enumerate() {
            if binding.action.as_deref() != Some(action)
                || !binding.active_on(platform)
                || best.is_some_and(|(bp, _)| binding.priority < bp.0)
                || !binding.when.as_ref().is_none_or(|p| p.matches(resolved))
            {
                continue;
            }
            let prec = precedence_of(binding, idx, root_to_leaf);
            let rank = usize::try_from(binding.alt_rank).unwrap_or(usize::MAX);
            let label_prec = (
                prec.0,
                prec.1,
                prec.2,
                prec.3,
                prec.4.saturating_sub(rank),
                Reverse(binding.alt_rank),
            );
            // `idx` is strictly increasing, so an equal `label_prec` (only possible when
            // `saturating_sub` clamps `group_start` to 0) has strictly higher `prec` than `best`,
            // matching the prior descending-`prec` scan's first-winner rule.
            if best.is_some_and(|(bp, _)| label_prec < bp) {
                continue;
            }
            let shadowed = self.bindings.iter().enumerate().any(|(other_idx, other)| {
                other.action.as_deref() != Some(action)
                    && other.active_on(platform)
                    && other.priority >= binding.priority
                    && other.sequence.same_keys(&binding.sequence, platform)
                    && other.when.as_ref().is_none_or(|p| p.matches(resolved))
                    && precedence_of(other, other_idx, root_to_leaf) > prec
            });
            if !shadowed {
                best = Some((label_prec, &binding.sequence));
            }
        }
        best.map(|(_, seq)| seq.label_on(platform))
    }

    /// Matches `strokes` against all active bindings under `resolved` / `root_to_leaf`.
    ///
    /// Does not allocate when `strokes` is empty or no binding matches.
    pub fn match_strokes(
        &self,
        strokes: &[StrokeRef<'_>],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> StrokeMatch {
        self.match_strokes_filtered(strokes, resolved, root_to_leaf, |_| false)
    }

    /// Like [`Self::match_strokes`], but when matching an initial stroke (`strokes.len() == 1`),
    /// skips any binding whose first chord satisfies `suppress_first`.
    ///
    /// Pass `|chord| text_focused && types_character(chord)` so bare typing keys are never eaten
    /// while a text field holds keyboard focus, while continuation strokes inside an already
    /// pending chord (`strokes.len() > 1`, such as `c` in `ctrl+k c`) still match normally.
    #[inline]
    pub fn match_strokes_filtered(
        &self,
        strokes: &[StrokeRef<'_>],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
        suppress_first: impl Fn(Chord) -> bool,
    ) -> StrokeMatch {
        self.match_strokes_filtered_inner(strokes, resolved, root_to_leaf, None, &suppress_first)
    }

    /// Matches `strokes` restricted to bindings participating in `scope`, applying
    /// `suppress_first` on initial strokes (`strokes.len() == 1`).
    #[inline]
    #[doc(hidden)] pub fn match_strokes_scoped(
        &self,
        strokes: &[StrokeRef<'_>],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
        scope: ActionScope,
        suppress_first: impl Fn(Chord) -> bool,
    ) -> StrokeMatch {
        self.match_strokes_filtered_inner(
            strokes,
            resolved,
            root_to_leaf,
            Some(scope),
            &suppress_first,
        )
    }

    fn match_strokes_filtered_inner(
        &self,
        strokes: &[StrokeRef<'_>],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
        scope: Option<ActionScope>,
        suppress_first: &dyn Fn(Chord) -> bool,
    ) -> StrokeMatch {
        let n = strokes.len();
        if n == 0 || self.bindings.is_empty() {
            return StrokeMatch::default();
        }
        let platform = self
            .platform
            .or_else(|| strokes.iter().rev().find_map(|s| s.key_platform))
            .unwrap_or_else(KeyPlatform::current);
        let mut exact: Vec<(Precedence, Option<String>, Chord)> = Vec::new();
        let mut longer: Vec<(Precedence, &KeyBinding)> = Vec::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            if !binding.active_on(platform)
                || scope.is_some_and(|s| !binding.matches_scope(s))
                || binding.sequence.len() < n
            {
                continue;
            }
            let chords = binding.sequence.chords();
            if n == 1 && suppress_first(chords[0]) {
                continue;
            }
            if !binding.when.as_ref().is_none_or(|p| p.matches(resolved)) {
                continue;
            }
            if !strokes
                .iter()
                .zip(chords.iter())
                .all(|(s, c)| s.matches(c, platform))
            {
                continue;
            }
            let prec = precedence_of(binding, idx, root_to_leaf);
            if chords.len() == n {
                exact.push((prec, binding.action.clone(), chords[n - 1]));
            } else {
                longer.push((prec, binding));
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut exact, |a, b| b.0 < a.0);
        rune_core::sort::small_sort_unstable_by(&mut longer, |a, b| b.0 < a.0);

        // A longer sequence stays active only if no higher-precedence explicit unbind suppresses it.
        let mut prefix_chord: Option<Chord> = None;
        for (prec, binding) in &longer {
            if binding.action.is_none() {
                continue;
            }
            let unbound = longer.iter().any(|(other_prec, other)| {
                other_prec > prec
                    && other.action.is_none()
                    && other.sequence.same_keys(&binding.sequence, platform)
            });
            if !unbound {
                prefix_chord = Some(binding.sequence.chords()[n - 1]);
                break;
            }
        }
        let has_longer_prefix = prefix_chord.is_some();
        let last_chord = prefix_chord.or_else(|| exact.first().map(|(_, _, c)| *c));
        let exact = exact.into_iter().map(|(_, action, _)| action).collect();
        StrokeMatch {
            exact,
            has_longer_prefix,
            last_chord,
        }
    }
}


#[cfg(test)]
mod layout_mode_tests;

#[cfg(test)]
mod machine_tests;

#[cfg(test)]
mod modal_tests;

#[cfg(test)]
mod parity_tests;

#[cfg(test)]
mod fast_lookup_tests {
    use super::*;

    fn ref_shortcut_label_in_on(
        keymap: &Keymap,
        action: &str,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
        fallback_platform: KeyPlatform,
    ) -> Option<String> {
        type LabelPrecedence = (i32, Option<usize>, bool, usize, usize, Reverse<u32>);
        let platform = keymap.platform.unwrap_or(fallback_platform);
        let mut active: Vec<(Precedence, &KeyBinding)> = keymap
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                b.active_on(platform) && b.when.as_ref().is_none_or(|p| p.matches(resolved))
            })
            .map(|(idx, b)| (precedence_of(b, idx, root_to_leaf), b))
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut active, |a, b| b.0 < a.0);
        let mut best: Option<(LabelPrecedence, &KeySequence)> = None;
        for (prec, binding) in &active {
            if binding.action.as_deref() != Some(action) {
                continue;
            }
            let shadowed = active.iter().any(|(other_prec, other)| {
                other_prec > prec
                    && other.sequence.same_keys(&binding.sequence, platform)
                    && other.action.as_deref() != Some(action)
            });
            let rank = usize::try_from(binding.alt_rank).unwrap_or(usize::MAX);
            let group_start = prec.4.saturating_sub(rank);
            let label_prec = (
                prec.0,
                prec.1,
                prec.2,
                prec.3,
                group_start,
                Reverse(binding.alt_rank),
            );
            if !shadowed && best.is_none_or(|(bp, _)| label_prec > bp) {
                best = Some((label_prec, &binding.sequence));
            }
        }
        best.map(|(_, seq)| seq.label_on(platform))
    }

    #[test]
    fn shortcut_label_shadowing_unbinds_and_non_shadowing() {
        let empty = KeyContext::new();
        let editor = KeyContext::new().with_tag("Editor");
        assert_eq!(Keymap::new().shortcut_label("save", &empty), None);

        // Inactive platform, lower priority, false `when`, prefix, and earlier unbind do not shadow.
        let km = Keymap::new()
            .platform(KeyPlatform::Mac)
            .unbind("mod+s")
            .bind("mod+s", "save")
            .with_binding(
                KeyBinding::new(KeySequence::new("cmd+s"), "win_save")
                    .platform(KeyPlatform::Windows)
                    .priority(99),
            )
            .with_binding(KeyBinding::new(KeySequence::new("cmd+s"), "low_save").priority(-1))
            .with_binding(
                KeyBinding::new(KeySequence::new("cmd+s"), "modal_save")
                    .when(KeyPredicate::new("Modal"))
                    .priority(50),
            )
            .bind("mod+s mod+a", "save_all");
        assert_eq!(km.shortcut_label("save", &empty).as_deref(), Some("⌘S"));

        // Higher-precedence `cmd+s` shadows `mod+s` on Mac; `ctrl+s` does not.
        let ctrl_other = km.clone().bind("ctrl+s", "other");
        assert_eq!(ctrl_other.shortcut_label("save", &empty).as_deref(), Some("⌘S"));
        let cmd_other = km.bind("cmd+s", "other");
        assert_eq!(cmd_other.shortcut_label("save", &empty), None);

        // On Linux, `ctrl+s` shadows `mod+s` while `cmd+s` does not.
        let linux = Keymap::new()
            .platform(KeyPlatform::Linux)
            .bind("mod+s", "save")
            .bind("cmd+s", "super_other");
        assert_eq!(linux.shortcut_label("save", &empty).as_deref(), Some("Ctrl+S"));
        assert_eq!(linux.bind("ctrl+s", "ctrl_other").shortcut_label("save", &empty), None);

        // Unbind: unconditional same-priority does not shadow conditional; higher-priority does;
        // lower-priority later unbind does not shadow.
        let unbind_km = Keymap::new()
            .platform(KeyPlatform::Linux)
            .with_binding(KeyBinding::unbind(KeySequence::new("ctrl+u")).priority(10))
            .with_binding(
                KeyBinding::new(KeySequence::new("ctrl+u"), "u_act")
                    .when(KeyPredicate::new("Editor"))
                    .priority(5),
            )
            .bind_when("ctrl+k", "Editor", "k_act")
            .unbind("ctrl+k")
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+l"), "l_act").priority(5))
            .with_binding(KeyBinding::unbind(KeySequence::new("ctrl+l")).priority(1));
        assert_eq!(unbind_km.shortcut_label("u_act", &editor), None);
        assert_eq!(unbind_km.shortcut_label("k_act", &editor).as_deref(), Some("Ctrl+K"));
        assert_eq!(unbind_km.shortcut_label("l_act", &empty).as_deref(), Some("Ctrl+L"));
    }

    #[test]
    fn shortcut_label_tie_breaks_and_same_action_multi_bindings() {
        let root = KeyContext::new().with_tag("Root");
        let leaf = KeyContext::new().with_tag("Leaf").with_kv("mode", "normal");
        let resolved = KeyContext::resolve([&leaf, &root]);
        let chain = [&root, &leaf];

        // Priority, depth, specificity, and fallback when higher-precedence candidate is shadowed.
        let km = Keymap::new()
            .platform(KeyPlatform::Linux)
            .bind("ctrl+1", "act")
            .bind_when("ctrl+2", "Root", "act")
            .bind_when("ctrl+3", "Leaf", "act")
            .bind_when("ctrl+4", "Leaf && mode == normal", "act")
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+5"), "act").priority(2));
        assert_eq!(km.shortcut_label_in("act", &resolved, &chain).as_deref(), Some("Ctrl+5"));
        let km = km.with_binding(KeyBinding::new(KeySequence::new("ctrl+5"), "other").priority(3));
        assert_eq!(km.shortcut_label_in("act", &resolved, &chain).as_deref(), Some("Ctrl+4"));
        let km = km.unbind_when("ctrl+4", "Leaf && mode == normal");
        assert_eq!(km.shortcut_label_in("act", &resolved, &chain).as_deref(), Some("Ctrl+3"));
        let km = km.unbind_when("ctrl+3", "Leaf");
        assert_eq!(km.shortcut_label_in("act", &resolved, &chain).as_deref(), Some("Ctrl+2"));
        let km = km.unbind_when("ctrl+2", "Root");
        assert_eq!(km.shortcut_label_in("act", &resolved, &chain).as_deref(), Some("Ctrl+1"));

        // Same-action binding on the same key never shadows its own action.
        let same = Keymap::new()
            .platform(KeyPlatform::Linux)
            .bind_alternatives("ctrl+a, ctrl+a, ctrl+b", "dup");
        assert_eq!(same.shortcut_label("dup", &resolved).as_deref(), Some("Ctrl+A"));

        // Clamped `group_start` (0.saturating_sub(5) == 1.saturating_sub(5) == 0) picks higher idx.
        let clamped = Keymap::new()
            .platform(KeyPlatform::Linux)
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+a"), "clamp").with_alt_rank(5))
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+b"), "clamp").with_alt_rank(5));
        assert_eq!(clamped.shortcut_label("clamp", &resolved).as_deref(), Some("Ctrl+B"));
    }

    #[test]
    fn shortcut_label_matches_reference_matrix() {
        let km = Keymap::new()
            .bind_alternatives("mod+a, ctrl+b", "a1")
            .with_binding(KeyBinding::new(KeySequence::new("ctrl+a"), "a1").with_alt_rank(9))
            .with_binding(KeyBinding::new(KeySequence::new("alt+a"), "a1").with_alt_rank(9))
            .bind_when("mod+a", "Editor", "a2")
            .unbind_when("ctrl+a", "Editor")
            .with_binding(KeyBinding::unbind(KeySequence::new("cmd+a")).priority(1))
            .with_binding(
                KeyBinding::new(KeySequence::new("mod+a"), "a1")
                    .platform(KeyPlatform::Mac)
                    .when(KeyPredicate::new("Editor && mode == vim"))
                    .priority(2),
            )
            .bind_when("ctrl+b", "Leaf", "a3")
            .with_binding(
                KeyBinding::unbind(KeySequence::new("ctrl+b")).when(KeyPredicate::new("Leaf")),
            )
            .bind("mod+x", "a1");

        let empty = KeyContext::new();
        let root = KeyContext::new().with_tag("Editor");
        let leaf = KeyContext::new().with_tag("Leaf").with_kv("mode", "vim");
        let unset = KeyContext::new().with_unset_tag("Editor");
        let res_el = KeyContext::resolve([&leaf, &root]);
        let res_eu = KeyContext::resolve([&unset, &root]);
        let cases: &[(&KeyContext, &[&KeyContext])] = &[
            (&empty, &[]),
            (&root, &[&root]),
            (&res_el, &[&root, &leaf]),
            (&res_eu, &[&root, &unset]),
        ];
        for fallback in [KeyPlatform::Mac, KeyPlatform::Windows, KeyPlatform::Linux] {
            for &(resolved, chain) in cases {
                for action in ["a1", "a2", "a3", "missing"] {
                    assert_eq!(
                        km.shortcut_label_in_on(action, resolved, chain, fallback),
                        ref_shortcut_label_in_on(&km, action, resolved, chain, fallback),
                        "mismatch for action={action} fallback={fallback:?}"
                    );
                }
            }
        }
    }
}
