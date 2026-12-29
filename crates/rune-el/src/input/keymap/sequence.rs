//! Multi-keystroke [`KeySequence`] chords and parsing helpers.

use std::fmt;
use std::str::FromStr;

use crate::{Chord, KeyPlatform};

use super::KeymapError;
use super::bindings::{tokenize_space_strokes, types_character};

/// Maximum number of strokes a sequence may expand to after any `<leader>` tokens are replaced.
const MAX_LEADER_EXPANDED_STROKES: usize = 256;

/// The panic for an invalid keymap literal, outlined so `KeySequence::new` and
/// `KeyBindings::new` stay small; `#[track_caller]` reports the literal's call site.
#[cold]
#[inline(never)]
#[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
#[doc(hidden)] pub fn invalid_literal(e: &KeymapError) -> ! {
    panic!("{e}")
}

/// A non-empty ordered sequence of one or more [`Chord`] strokes separated by whitespace (e.g.
/// `"mod+k mod+s"`, `"ctrl + k ctrl + s"`, or `"g c c"`).
///
/// One canonical grammar applies across the keymap API:
/// - **Whitespace** separates successive strokes inside a [`KeySequence`].
/// - **Commas** separate alternative bindings in
///   [`KeyBindings::parse_alternatives`](super::KeyBindings::parse_alternatives); passing a
///   separator comma to [`KeySequence::parse`] (such as `"mod+k, mod+c"`) returns an error.
/// - **Literal comma keys** stay attached when immediately following a modifier `+` (`"ctrl+,"`,
///   `"shift+,"`, `"mod+, mod+s"`, `"ctrl + ,"`). Use the named key `comma` when binding a bare
///   comma key (`"comma"`).
///
/// `Display` writes the canonical space-separated form using each chord's canonical spelling
/// (where literal comma chords format with `comma`, e.g. `"mod+comma"`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeySequence {
    chords: Vec<Chord>,
}

impl KeySequence {
    /// Parses a sequence literal, panicking if invalid. Use [`Self::parse`] or [`str::parse`] for
    /// user-supplied input.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn new(spec: &str) -> Self {
        match Self::parse(spec) {
            Ok(seq) => seq,
            Err(e) => invalid_literal(&e),
        }
    }

    /// Parses strictly whitespace-separated [`Chord`] strokes into a [`KeySequence`], keeping
    /// spaces around modifier `+` (`"ctrl + k ctrl + s"`, `"mod + + s"`) and literal comma keys
    /// attached to a modifier `+` (`"ctrl+,"`, `"shift+,"`, `"mod+, mod+s"`).
    ///
    /// Any other `,` returns an error; use
    /// [`KeyBindings::parse_alternatives`](super::KeyBindings::parse_alternatives) when commas
    /// separate alternative bindings.
    pub fn parse(spec: &str) -> Result<Self, KeymapError> {
        spec.parse()
    }

    /// Parses a sequence literal, expanding standalone whitespace-separated `<leader>` tokens
    /// (ASCII case-insensitive) into the strokes of `leader` at parse time.
    ///
    /// `leader` may be one stroke (for example `ctrl+k`) or several strokes (for example
    /// `space g`); each standalone `<leader>` token expands to all of its strokes. Attached forms
    /// such as `"ctrl+<leader>"` or `"<leader><leader>"` are not recognized as leader tokens and
    /// fail to parse. The expanded sequence is capped at 256 strokes.
    pub fn parse_with_leader(spec: &str, leader: &KeySequence) -> Result<Self, KeymapError> {
        Self::parse_opt_leader(spec, Some(leader))
    }

    /// Shared implementation for [`Self::parse`] and [`Self::parse_with_leader`].
    pub(super) fn parse_opt_leader(
        input: &str,
        leader: Option<&KeySequence>,
    ) -> Result<Self, KeymapError> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::sequence(input, "empty sequence"));
        }
        let tokens = tokenize_space_strokes(trimmed)?;
        if tokens.is_empty() {
            return Err(KeymapError::sequence(input, "empty sequence"));
        }
        let mut chords = Vec::with_capacity(tokens.len());
        let mut expanded = false;
        for tok in &tokens {
            if tok.is_empty() {
                return Err(KeymapError::sequence(input, "empty stroke"));
            }
            if tok.eq_ignore_ascii_case("<leader>") {
                let leader = match leader {
                    None => {
                        return Err(KeymapError::sequence(
                            input,
                            "<leader> requires a configured leader sequence",
                        ));
                    }
                    Some(leader) if leader.is_empty() => {
                        return Err(KeymapError::sequence(
                            input,
                            "leader sequence must not be empty",
                        ));
                    }
                    Some(leader) => leader,
                };
                let fits = chords
                    .len()
                    .checked_add(leader.len())
                    .is_some_and(|n| n <= MAX_LEADER_EXPANDED_STROKES);
                if !fits {
                    return Err(KeymapError::sequence(
                        input,
                        "expanded <leader> sequence exceeds maximum length",
                    ));
                }
                chords.extend_from_slice(leader.chords());
                expanded = true;
            } else {
                let chord = Chord::parse(tok)
                    .map_err(|e| KeymapError::sequence(input, &e.to_string()))?;
                chords.push(chord);
            }
        }
        if expanded && chords.len() > MAX_LEADER_EXPANDED_STROKES {
            return Err(KeymapError::sequence(
                input,
                "expanded <leader> sequence exceeds maximum length",
            ));
        }
        Ok(Self { chords })
    }

    /// Constructs a single-stroke sequence.
    pub fn single(chord: Chord) -> Self {
        Self {
            chords: vec![chord],
        }
    }

    /// Constructs a sequence from an explicit list of chords; returns an error if empty.
    pub fn from_chords(chords: impl Into<Vec<Chord>>) -> Result<Self, KeymapError> {
        let chords = chords.into();
        if chords.is_empty() {
            return Err(KeymapError::sequence(
                "",
                "sequence must contain at least one chord",
            ));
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
        let mut out = String::with_capacity(self.chords.len().saturating_mul(12));
        for (i, chord) in self.chords.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            chord.write_label_on(platform, &mut out);
        }
        out
    }

    /// Keycap labels on the host platform: per-key caps for a single stroke (`["⌘", "K"]`), or one
    /// formatted stroke label per step for multi-stroke sequences (`["⌘K", "⌘S"]`).
    pub fn keycaps(&self) -> Vec<String> {
        self.keycaps_on(KeyPlatform::current())
    }

    /// Keycap labels on `platform`: per-key caps for a single stroke, or one formatted stroke
    /// label per step for multi-stroke sequences.
    pub fn keycaps_on(&self, platform: KeyPlatform) -> Vec<String> {
        match self.chords.as_slice() {
            [one] => one.keycaps_on(platform),
            many => many.iter().map(|c| c.label_on(platform)).collect(),
        }
    }

    /// Whether two sequences represent the exact same keystrokes on `platform`.
    pub fn same_keys(&self, other: &Self, platform: KeyPlatform) -> bool {
        self.chords.len() == other.chords.len()
            && self
                .chords
                .iter()
                .zip(&other.chords)
                .all(|(a, b)| a.same_keys(b, platform))
    }

    /// Whether `self` begins with `prefix` on `platform` (including exact equality).
    pub fn starts_with(&self, prefix: &[Chord], platform: KeyPlatform) -> bool {
        self.chords.len() >= prefix.len()
            && prefix
                .iter()
                .zip(&self.chords)
                .all(|(a, b)| a.same_keys(b, platform))
    }

    /// Symmetric prefix-clash test on `platform`: returns `true` when `self` and `other` are equal
    /// or either is a prefix of the other (for example `ctrl+k` and `ctrl+k ctrl+c`).
    pub fn clashes_with(&self, other: &Self, platform: KeyPlatform) -> bool {
        self.chords
            .iter()
            .zip(&other.chords)
            .all(|(a, b)| a.same_keys(b, platform))
    }

    /// Whether this sequence's first stroke satisfies [`types_character`].
    #[inline]
    pub fn types_character(&self) -> bool {
        self.chords.first().is_some_and(|c| types_character(*c))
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
        Self::parse_opt_leader(input, None)
    }
}
