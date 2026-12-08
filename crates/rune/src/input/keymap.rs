//! Core keymap engine: focus-scoped [`KeyContext`] predicates, multi-keystroke
//! [`KeySequence`] chords, [`KeyBinding`] priority rules, and typed/string [`Action`] IDs.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::{Chord, KeyEvent, KeyModifierState, KeyPlatform, PhysicalKeyCode};

pub(crate) mod machine;
mod predicate;

pub use predicate::{KeyContext, KeyPredicate};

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

/// Error returned when parsing a [`KeySequence`] or [`KeyPredicate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeymapError(String);

impl KeymapError {
    pub(crate) fn sequence(input: &str, detail: &str) -> Self {
        Self(format!("invalid key sequence {input:?}: {detail}"))
    }

    pub(crate) fn predicate(input: &str, detail: &str) -> Self {
        Self(format!("invalid key predicate {input:?}: {detail}"))
    }
}

impl fmt::Display for KeymapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeymapError {}

/// A non-empty ordered sequence of one or more [`Chord`] strokes (e.g. `"mod+k mod+s"`,
/// `"ctrl+k, ctrl+s"`, or `"g c c"`).
///
/// Both whitespace-separated (`"cmd+k cmd+s"`, `"ctrl+x ctrl+f"`) and comma-separated
/// (`"ctrl+k, ctrl+s"`) forms are accepted by [`KeySequence::parse`]. Use the named key
/// `comma` inside a chord (`"mod+comma mod+s"`) when binding the comma key itself.
/// `Display` writes the canonical space-separated form using each chord's canonical spelling.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeySequence {
    chords: Vec<Chord>,
}

impl KeySequence {
    /// Parses a sequence literal, panicking if invalid. Use [`Self::parse`] or [`str::parse`] for
    /// user-supplied input.
    #[track_caller]
    pub fn new(spec: &str) -> Self {
        Self::parse(spec).unwrap_or_else(|e| panic!("{e}"))
    }

    /// Parses a sequence string into one or more [`Chord`] strokes.
    pub fn parse(spec: &str) -> Result<Self, KeymapError> {
        spec.parse()
    }

    /// Constructs a single-stroke sequence.
    pub fn single(chord: Chord) -> Self {
        Self { chords: vec![chord] }
    }

    /// Constructs a sequence from an explicit list of chords; returns an error if empty.
    pub fn from_chords(chords: impl Into<Vec<Chord>>) -> Result<Self, KeymapError> {
        let chords = chords.into();
        if chords.is_empty() {
            return Err(KeymapError::sequence("", "sequence must contain at least one chord"));
        }
        Ok(Self { chords })
    }

    /// The ordered chords in this sequence.
    #[inline]
    pub fn chords(&self) -> &[Chord] {
        &self.chords
    }

    /// Number of keystrokes in this sequence (always `>= 1`).
    #[inline]
    pub fn len(&self) -> usize {
        self.chords.len()
    }

    /// Always `false` for a valid [`KeySequence`].
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chords.is_empty()
    }

    /// Human-readable platform label for the current platform (e.g. `"⌘K ⌘S"` or `"Ctrl+K Ctrl+S"`).
    pub fn label(&self) -> String {
        self.label_on(KeyPlatform::current())
    }

    /// Human-readable platform label on `platform`.
    pub fn label_on(&self, platform: KeyPlatform) -> String {
        self.chords.iter().map(|c| c.label_on(platform)).collect::<Vec<_>>().join(" ")
    }

    /// Whether two sequences represent the exact same keystrokes on `platform`.
    pub fn same_keys(&self, other: &Self, platform: KeyPlatform) -> bool {
        self.chords.len() == other.chords.len()
            && self.chords.iter().zip(&other.chords).all(|(a, b)| a.same_keys(b, platform))
    }
}

impl From<Chord> for KeySequence {
    fn from(chord: Chord) -> Self {
        Self::single(chord)
    }
}

impl fmt::Display for KeySequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, chord) in self.chords.iter().enumerate() {
            if i > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{chord}")?;
        }
        Ok(())
    }
}

impl FromStr for KeySequence {
    type Err = KeymapError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::sequence(input, "empty sequence"));
        }
        let tokens: Vec<String> = if trimmed.contains(',') {
            trimmed.split(',').map(|part| part.trim().to_owned()).collect()
        } else {
            let mut merged: Vec<String> = Vec::new();
            for raw in trimmed.split_whitespace() {
                let join = merged.last().is_some_and(|prev| {
                    (prev.ends_with('+') && !prev.ends_with("++") && prev != "+")
                        || (raw == "+" && !prev.ends_with("++"))
                        || (raw.starts_with('+') && raw.len() > 1)
                });
                if join {
                    if let Some(prev) = merged.last_mut() {
                        prev.push_str(raw);
                    }
                } else {
                    merged.push(raw.to_owned());
                }
            }
            merged
        };
        if tokens.is_empty() {
            return Err(KeymapError::sequence(input, "empty sequence"));
        }
        let mut chords = Vec::with_capacity(tokens.len());
        for tok in &tokens {
            if tok.is_empty() {
                return Err(KeymapError::sequence(input, "empty stroke"));
            }
            let chord = Chord::parse(tok).map_err(|e| KeymapError::sequence(input, &e.to_string()))?;
            chords.push(chord);
        }
        Ok(Self { chords })
    }
}

/// One entry in a [`Keymap`]: maps a [`KeySequence`] to a string command ID (or explicit unbind),
/// optionally guarded by a [`KeyPredicate`], target [`KeyPlatform`], and explicit `priority`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyBinding {
    sequence: KeySequence,
    action: Option<String>,
    when: Option<KeyPredicate>,
    platform: Option<KeyPlatform>,
    priority: i32,
}

impl KeyBinding {
    /// Creates a binding from `sequence` to command ID `action`.
    pub fn new(sequence: KeySequence, action: impl Into<String>) -> Self {
        Self {
            sequence,
            action: Some(action.into()),
            when: None,
            platform: None,
            priority: 0,
        }
    }

    /// Creates an explicit unbind entry that suppresses lower-precedence bindings for `sequence`
    /// in matching contexts.
    pub fn unbind(sequence: KeySequence) -> Self {
        Self {
            sequence,
            action: None,
            when: None,
            platform: None,
            priority: 0,
        }
    }

    /// Guards this binding with `predicate`.
    pub fn when(mut self, predicate: KeyPredicate) -> Self {
        self.when = Some(predicate);
        self
    }

    /// Parses and attaches a [`KeyPredicate`] expression.
    pub fn when_str(mut self, expr: &str) -> Result<Self, KeymapError> {
        self.when = Some(KeyPredicate::parse(expr)?);
        Ok(self)
    }

    /// Restricts this binding to `platform`.
    pub fn platform(mut self, platform: KeyPlatform) -> Self {
        self.platform = Some(platform);
        self
    }

    /// Sets an explicit precedence priority (default `0`). Higher values win over lower values
    /// regardless of context depth or registration order.
    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// The chord sequence bound by this entry.
    #[inline]
    pub fn sequence(&self) -> &KeySequence {
        &self.sequence
    }

    /// Command ID bound by this entry, or `None` for an explicit unbind.
    #[inline]
    pub fn action(&self) -> Option<&str> {
        self.action.as_deref()
    }

    /// Optional context predicate guarding this binding.
    #[inline]
    pub fn predicate(&self) -> Option<&KeyPredicate> {
        self.when.as_ref()
    }

    /// Optional target platform filter.
    #[inline]
    pub fn target_platform(&self) -> Option<KeyPlatform> {
        self.platform
    }

    /// Explicit precedence priority (default `0`).
    #[inline]
    pub fn priority_value(&self) -> i32 {
        self.priority
    }

    #[inline]
    fn active_on(&self, platform: KeyPlatform) -> bool {
        self.platform.is_none_or(|p| p == platform)
    }
}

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
#[derive(Clone, Copy)]
pub(crate) struct StrokeRef<'a> {
    pub ev: &'a KeyEvent,
    pub key_base: Option<char>,
    pub physical_key: Option<PhysicalKeyCode>,
    pub key_modifier_state: KeyModifierState,
}

impl<'a> StrokeRef<'a> {
    #[inline]
    pub(crate) fn matches(&self, chord: &Chord, platform: KeyPlatform) -> bool {
        chord.matches_with(
            self.ev,
            self.key_base,
            self.physical_key,
            Some(self.key_modifier_state),
            platform,
        )
    }
}

/// Result of matching a slice of strokes against a [`Keymap`] in a resolved context.
pub(crate) struct StrokeMatch {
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
        }
    }

    /// Appends an unconditional binding. Panics if `sequence` fails to parse.
    #[track_caller]
    pub fn bind(mut self, sequence: &str, action: impl Into<String>) -> Self {
        self.bindings.push(KeyBinding::new(KeySequence::new(sequence), action));
        self
    }

    /// Appends a context-guarded binding. Panics if `sequence` or `when` fails to parse.
    #[track_caller]
    pub fn bind_when(mut self, sequence: &str, when: &str, action: impl Into<String>) -> Self {
        self.bindings.push(KeyBinding::new(KeySequence::new(sequence), action).when(KeyPredicate::new(when)));
        self
    }

    /// Appends an unconditional binding for typed action `A`. Panics if `sequence` is invalid.
    #[track_caller]
    pub fn bind_action<A: Action>(self, sequence: &str) -> Self {
        self.bind(sequence, A::ID)
    }

    /// Appends a context-guarded binding for typed action `A`.
    #[track_caller]
    pub fn bind_action_when<A: Action>(self, sequence: &str, when: &str) -> Self {
        self.bind_when(sequence, when, A::ID)
    }

    /// Fallible version of [`Self::bind`] for user-editable configuration files.
    pub fn try_bind(mut self, sequence: &str, action: impl Into<String>) -> Result<Self, KeymapError> {
        self.bindings.push(KeyBinding::new(KeySequence::parse(sequence)?, action));
        Ok(self)
    }

    /// Fallible version of [`Self::bind_when`] for user-editable configuration files.
    pub fn try_bind_when(
        mut self,
        sequence: &str,
        when: &str,
        action: impl Into<String>,
    ) -> Result<Self, KeymapError> {
        self.bindings.push(KeyBinding::new(KeySequence::parse(sequence)?, action).when(KeyPredicate::parse(when)?));
        Ok(self)
    }

    /// Appends an unconditional unbind entry suppressing lower-precedence bindings for `sequence`.
    #[track_caller]
    pub fn unbind(mut self, sequence: &str) -> Self {
        self.bindings.push(KeyBinding::unbind(KeySequence::new(sequence)));
        self
    }

    /// Appends a context-guarded unbind entry for `sequence`.
    #[track_caller]
    pub fn unbind_when(mut self, sequence: &str, when: &str) -> Self {
        self.bindings.push(KeyBinding::unbind(KeySequence::new(sequence)).when(KeyPredicate::new(when)));
        self
    }

    /// Appends a pre-built [`KeyBinding`] in place.
    pub fn push(&mut self, binding: KeyBinding) -> &mut Self {
        self.bindings.push(binding);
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

    /// Pending chord timeout duration.
    #[inline]
    pub fn timeout(&self) -> Duration {
        self.chord_timeout
    }

    /// Pending chord timeout in seconds.
    #[inline]
    pub(crate) fn timeout_secs(&self) -> f64 {
        self.chord_timeout.as_secs_f64()
    }

    /// Effective platform used when resolving bindings.
    #[inline]
    pub fn effective_platform(&self) -> KeyPlatform {
        self.platform.unwrap_or_else(KeyPlatform::current)
    }

    /// All bindings in this keymap targeting `action`, in registration order.
    pub fn bindings_for_action<'a>(&'a self, action: &'a str) -> impl Iterator<Item = &'a KeyBinding> {
        self.bindings.iter().filter(move |b| b.action.as_deref() == Some(action))
    }

    /// Returns the human-readable shortcut label of the highest-precedence active binding for
    /// `action` under `context`, excluding sequences shadowed by a higher-precedence binding or
    /// unbind.
    pub fn shortcut_label(&self, action: &str, context: &KeyContext) -> Option<String> {
        self.shortcut_label_in(action, context, &[context])
    }

    pub(crate) fn shortcut_label_in(
        &self,
        action: &str,
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> Option<String> {
        let platform = self.effective_platform();
        let mut active: Vec<(Precedence, &KeyBinding)> = self
            .bindings
            .iter()
            .enumerate()
            .filter(|(_, b)| b.active_on(platform) && b.when.as_ref().is_none_or(|p| p.matches(resolved)))
            .map(|(idx, b)| (precedence_of(b, idx, root_to_leaf), b))
            .collect();
        active.sort_by(|a, b| b.0.cmp(&a.0));
        let mut best: Option<(Precedence, &KeySequence)> = None;
        for (prec, binding) in &active {
            if binding.action.as_deref() != Some(action) {
                continue;
            }
            let shadowed = active.iter().any(|(other_prec, other)| {
                other_prec > prec
                    && other.sequence.same_keys(&binding.sequence, platform)
                    && other.action.as_deref() != Some(action)
            });
            if !shadowed && best.is_none_or(|(bp, _)| *prec > bp) {
                best = Some((*prec, &binding.sequence));
            }
        }
        best.map(|(_, seq)| seq.label_on(platform))
    }

    /// Matches `strokes` against all active bindings under `resolved` / `root_to_leaf`.
    pub(crate) fn match_strokes(
        &self,
        strokes: &[StrokeRef<'_>],
        resolved: &KeyContext,
        root_to_leaf: &[&KeyContext],
    ) -> StrokeMatch {
        let n = strokes.len();
        if n == 0 || self.bindings.is_empty() {
            return StrokeMatch { exact: Vec::new(), has_longer_prefix: false, last_chord: None };
        }
        let platform = self.effective_platform();
        let mut exact: Vec<(Precedence, Option<String>, Chord)> = Vec::new();
        let mut longer: Vec<(Precedence, &KeyBinding)> = Vec::new();
        for (idx, binding) in self.bindings.iter().enumerate() {
            if !binding.active_on(platform) || binding.sequence.len() < n {
                continue;
            }
            if !binding.when.as_ref().is_none_or(|p| p.matches(resolved)) {
                continue;
            }
            let chords = binding.sequence.chords();
            if !strokes.iter().zip(chords.iter()).all(|(s, c)| s.matches(c, platform)) {
                continue;
            }
            let prec = precedence_of(binding, idx, root_to_leaf);
            if chords.len() == n {
                exact.push((prec, binding.action.clone(), chords[n - 1]));
            } else {
                longer.push((prec, binding));
            }
        }
        exact.sort_by(|a, b| b.0.cmp(&a.0));
        longer.sort_by(|a, b| b.0.cmp(&a.0));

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
        StrokeMatch { exact, has_longer_prefix, last_chord }
    }
}

#[cfg(test)]
#[path = "keymap_tests.rs"]
mod tests;
