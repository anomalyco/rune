//! Multi-keystroke [`KeySequence`] chords and parsing helpers.

use std::fmt;
use std::str::FromStr;

use crate::{Chord, KeyPlatform};

use super::KeymapError;
use super::bindings::{split_separator_commas, tokenize_space_strokes, types_character};

/// A non-empty ordered sequence of one or more [`Chord`] strokes (e.g. `"mod+k mod+s"` or
/// `"g c c"`).
///
/// [`KeySequence::parse`] / [`FromStr`] accepts whitespace-separated strokes (`"cmd+k cmd+s"`) as
/// well as legacy comma-separated strokes (`"ctrl+k, ctrl+s"`) for backwards compatibility, while
/// keeping literal comma keys after a modifier `+` intact (`"ctrl+,"`, `"shift+,"`,
/// `"mod+, mod+s"`). To parse **comma-separated alternative bindings** (where `"mod+k, mod+c"`
/// means *either* shortcut and `"mod+k mod+c"` is a chord), use
/// [`KeyBindings::parse_alternatives`](super::KeyBindings::parse_alternatives); for strict
/// whitespace-only sequence parsing, use [`KeySequence::parse_space_separated`]. Use the named key
/// `comma` when binding a bare comma key (`"comma"`). `Display` writes the canonical
/// space-separated form using each chord's canonical spelling.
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
    ///
    /// Retains legacy comma-separated multi-stroke syntax (`"ctrl+k, ctrl+s"`). Use
    /// [`Self::parse_space_separated`] to reject separator commas, or
    /// [`KeyBindings::parse_alternatives`](super::KeyBindings::parse_alternatives) when commas
    /// separate alternative bindings.
    pub fn parse(spec: &str) -> Result<Self, KeymapError> {
        spec.parse()
    }

    /// Parses strictly whitespace-separated [`Chord`] strokes, keeping spaces around modifier `+`
    /// (`"ctrl + k ctrl + s"`, `"mod + + s"`) and literal comma keys attached to a modifier `+`
    /// (`"ctrl+,"`, `"shift+,"`, `"mod+, mod+s"`). Any other `,` returns an error.
    pub fn parse_space_separated(spec: &str) -> Result<Self, KeymapError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::sequence(spec, "empty sequence"));
        }
        let tokens = tokenize_space_strokes(trimmed)?;
        if tokens.is_empty() {
            return Err(KeymapError::sequence(spec, "empty sequence"));
        }
        let mut chords = Vec::with_capacity(tokens.len());
        for tok in &tokens {
            if tok.is_empty() {
                return Err(KeymapError::sequence(spec, "empty stroke"));
            }
            let chord =
                Chord::parse(tok).map_err(|e| KeymapError::sequence(spec, &e.to_string()))?;
            chords.push(chord);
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
        self.chords
            .iter()
            .map(|c| c.label_on(platform))
            .collect::<Vec<_>>()
            .join(" ")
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
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err(KeymapError::sequence(input, "empty sequence"));
        }
        let comma_parts = split_separator_commas(trimmed);
        if comma_parts.len() > 1 {
            let mut chords = Vec::with_capacity(comma_parts.len());
            for part in comma_parts {
                if part.is_empty() {
                    return Err(KeymapError::sequence(input, "empty stroke"));
                }
                let chord =
                    Chord::parse(part).map_err(|e| KeymapError::sequence(input, &e.to_string()))?;
                chords.push(chord);
            }
            return Ok(Self { chords });
        }
        Self::parse_space_separated(trimmed)
    }
}
