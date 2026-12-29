//! Comma-separated alternative [`KeyBindings`], literal-comma-safe tokenization, typing-key
//! suppression (`types_character`), and ASCII C0 Control-character folding.

use std::fmt;
use std::str::FromStr;

use crate::edit::{CTRL, PRIMARY, held};
use crate::input::key_table::modifier_named;
use crate::{Chord, ChordKey, ChordMod, Key, KeyEvent, KeyPlatform};

use super::{KeySequence, KeymapError};

/// Explicit scanner state for chord tokenization and separator-comma splitting.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ScanState {
    /// Start of segment or after finishing a key token (with whitespace separating non-modifiers).
    Ready,
    /// Immediately after a recognized modifier name (`mod`, `ctrl`, `alt`, `shift`, `super`,
    /// `hyper`, or an alias), preserved across spaces so `"ctrl + ,"` stays one chord.
    AfterMod,
    /// Immediately after a non-modifier word with no trailing whitespace yet, so an adjacent `+`
    /// (such as invalid `"foo+,"`) stays attached and fails cleanly in `Chord::parse`.
    AfterOtherWord,
    /// Immediately after a modifier-joining `+`; the next non-whitespace token (including literal
    /// `,` or `+`) is consumed as part of the current chord rather than as a separator.
    ExpectPart,
}

/// Returns `true` when `word` matches a known ASCII modifier name (case-insensitive) without
/// allocating on the heap.
fn is_modifier_token(word: &str) -> bool {
    if !word.is_ascii() || word.len() > 8 {
        return false;
    }
    let mut buf = [0u8; 8];
    for (dst, &src) in buf.iter_mut().zip(word.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..word.len()]).is_ok_and(|lower| modifier_named(lower).is_some())
}

/// Splits `input` on separator commas while keeping literal comma keys attached to a preceding
/// modifier `+` (`"ctrl+,"`, `"shift+,"`, `"mod+shift+,"`, `"ctrl + ,"`).
///
/// Plus keys (`"mod++"`, `"mod + +"`, `"+"`) transition back to [`ScanState::Ready`] so a comma
/// immediately after `"mod++"` (`"mod++, mod+-"`) is still treated as a separator.
#[doc(hidden)] pub fn split_separator_commas(input: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut seg_start = 0usize;
    let mut state = ScanState::Ready;
    let mut iter = input.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch.is_whitespace() {
            if state == ScanState::AfterOtherWord {
                state = ScanState::Ready;
            }
        } else if ch == '+' {
            state = match state {
                ScanState::AfterMod | ScanState::AfterOtherWord => ScanState::ExpectPart,
                ScanState::ExpectPart | ScanState::Ready => ScanState::Ready,
            };
        } else if ch == ',' {
            if state == ScanState::ExpectPart {
                state = ScanState::Ready;
            } else {
                out.push(input[seg_start..idx].trim());
                seg_start = idx + ','.len_utf8();
                state = ScanState::Ready;
            }
        } else {
            let mut word_end = idx + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if next_ch.is_whitespace() || next_ch == '+' || next_ch == ',' {
                    break;
                }
                word_end = next_idx + next_ch.len_utf8();
                iter.next();
            }
            state = if is_modifier_token(&input[idx..word_end]) {
                ScanState::AfterMod
            } else {
                ScanState::AfterOtherWord
            };
        }
    }
    out.push(input[seg_start..].trim());
    out
}

/// Splits a single space-separated sequence string into chord tokens, preserving spaces around
/// modifier `+` (`"ctrl + k"`, `"mod + + s"`, `"ctrl + , ctrl + s"`).
///
/// Any comma that does not immediately follow a modifier `+` returns an error so comma-separated
/// alternatives are never silently misread as a multi-stroke sequence.
#[doc(hidden)] pub fn tokenize_space_strokes(input: &str) -> Result<Vec<String>, KeymapError> {
    let mut tokens: Vec<String> = Vec::new();
    let mut state = ScanState::Ready;
    let mut had_space = true;
    let mut iter = input.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        if ch.is_whitespace() {
            had_space = true;
            if state == ScanState::AfterOtherWord {
                state = ScanState::Ready;
            }
        } else if ch == '+' {
            match state {
                ScanState::AfterMod | ScanState::AfterOtherWord => {
                    if let Some(last) = tokens.last_mut() {
                        last.push('+');
                    }
                    state = ScanState::ExpectPart;
                }
                ScanState::ExpectPart => {
                    if let Some(last) = tokens.last_mut() {
                        last.push('+');
                    }
                    state = ScanState::Ready;
                }
                ScanState::Ready => {
                    if !had_space && let Some(last) = tokens.last_mut() {
                        last.push('+');
                    } else {
                        tokens.push("+".to_owned());
                    }
                    state = ScanState::Ready;
                }
            }
            had_space = false;
        } else if ch == ',' {
            if state == ScanState::ExpectPart {
                if let Some(last) = tokens.last_mut() {
                    last.push(',');
                }
                state = ScanState::Ready;
                had_space = false;
            } else {
                return Err(KeymapError::sequence(
                    input,
                    "unexpected ',' (separate strokes with spaces, use 'comma' for a bare comma key, or KeyBindings::parse_alternatives for alternatives)",
                ));
            }
        } else {
            let mut word_end = idx + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = iter.peek() {
                if next_ch.is_whitespace() || next_ch == '+' || next_ch == ',' {
                    break;
                }
                word_end = next_idx + next_ch.len_utf8();
                iter.next();
            }
            let word = &input[idx..word_end];
            if (state == ScanState::ExpectPart || !had_space)
                && let Some(last) = tokens.last_mut()
            {
                last.push_str(word);
            } else {
                tokens.push(word.to_owned());
            }
            state = if is_modifier_token(word) {
                ScanState::AfterMod
            } else {
                ScanState::AfterOtherWord
            };
            had_space = false;
        }
    }
    Ok(tokens)
}

/// Ordered alternative [`KeySequence`] bindings for a single command (for example
/// `"mod+k, mod+shift+p"` or `"mod+k mod+c, mod+shift+c"`).
///
/// Comma `,` separates alternatives while whitespace separates successive strokes inside each
/// [`KeySequence`]. A literal comma immediately after a modifier `+` (`"ctrl+,"`, `"shift+,"`,
/// `"mod+shift+,"`, `"ctrl + ,"`) stays part of that chord instead of splitting alternatives; use
/// the canonical name `comma` when binding a bare comma key (`"comma, period"`). Empty strings and
/// `"none"` (ASCII case-insensitive) parse as an empty (unbound) binding list.
///
/// `Display` writes `"none"` when empty, or the canonical sequences joined by `", "` (where comma
/// chords format with the named `comma` key, e.g. `"mod+comma, mod+shift+comma"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct KeyBindings {
    sequences: Vec<KeySequence>,
}

impl KeyBindings {
    /// Creates an empty (unbound) binding list.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            sequences: Vec::new(),
        }
    }

    /// Parses comma-separated alternative bindings, panicking if invalid. Use
    /// [`Self::parse_alternatives`] or [`str::parse`] for user-supplied input.
    #[cfg_attr(any(debug_assertions, not(target_arch = "wasm32")), track_caller)]
    pub fn new(spec: &str) -> Self {
        match Self::parse_alternatives(spec) {
            Ok(bindings) => bindings,
            Err(e) => super::sequence::invalid_literal(&e),
        }
    }

    /// Parses comma-separated alternative [`KeySequence`]s without splitting literal comma chords
    /// such as `"ctrl+,"`, `"shift+,"`, `"mod+,"`, or `"mod+shift+,"`.
    ///
    /// Returns an empty [`KeyBindings`] for empty/whitespace-only input or `"none"` (ASCII
    /// case-insensitive). Rejects leading, trailing, or consecutive empty alternatives.
    pub fn parse_alternatives(spec: &str) -> Result<Self, KeymapError> {
        Self::parse_alternatives_opt_leader(spec, None)
    }

    /// Parses comma-separated alternative bindings, expanding standalone whitespace-separated
    /// `<leader>` tokens (ASCII case-insensitive) into the strokes of `leader` at parse time.
    ///
    /// Empty/whitespace-only input and `"none"` (ASCII case-insensitive) still produce an empty
    /// binding list. See [`KeySequence::parse_with_leader`] for leader token rules.
    pub fn parse_alternatives_with_leader(
        spec: &str,
        leader: &KeySequence,
    ) -> Result<Self, KeymapError> {
        Self::parse_alternatives_opt_leader(spec, Some(leader))
    }

    /// Shared implementation for [`Self::parse_alternatives`] and
    /// [`Self::parse_alternatives_with_leader`].
    pub(super) fn parse_alternatives_opt_leader(
        spec: &str,
        leader: Option<&KeySequence>,
    ) -> Result<Self, KeymapError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
            return Ok(Self::empty());
        }
        let parts = split_separator_commas(trimmed);
        let mut sequences = Vec::with_capacity(parts.len());
        for part in parts {
            if part.is_empty() {
                return Err(KeymapError::alternatives(spec, "empty alternative"));
            }
            let seq = KeySequence::parse_opt_leader(part, leader)
                .map_err(|e| KeymapError::alternatives(spec, &e.to_string()))?;
            sequences.push(seq);
        }
        Ok(Self { sequences })
    }

    /// Alias for [`Self::parse_alternatives`].
    #[inline]
    pub fn parse(spec: &str) -> Result<Self, KeymapError> {
        Self::parse_alternatives(spec)
    }

    /// Wraps an explicit list of alternative [`KeySequence`]s, preserving order.
    #[inline]
    pub fn from_sequences(sequences: impl Into<Vec<KeySequence>>) -> Self {
        Self {
            sequences: sequences.into(),
        }
    }

    /// The ordered alternative sequences (first entry is the primary display binding).
    #[inline]
    pub fn sequences(&self) -> &[KeySequence] {
        &self.sequences
    }

    /// Consumes `self` and returns the owned alternative sequences.
    #[inline]
    pub fn into_sequences(self) -> Vec<KeySequence> {
        self.sequences
    }

    /// The first (primary) alternative sequence, if any.
    #[inline]
    pub fn first(&self) -> Option<&KeySequence> {
        self.sequences.first()
    }

    /// Number of alternative sequences (`0` when unbound).
    #[inline]
    pub fn len(&self) -> usize {
        self.sequences.len()
    }

    /// Whether no alternative sequences are bound.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.sequences.is_empty()
    }

    /// Human-readable label for the first alternative on the host platform, or `""` when unbound.
    pub fn label(&self) -> String {
        self.label_on(KeyPlatform::current())
    }

    /// Human-readable label for the first alternative on `platform`, or `""` when unbound.
    pub fn label_on(&self, platform: KeyPlatform) -> String {
        self.first()
            .map_or_else(String::new, |s| s.label_on(platform))
    }

    /// Keycap labels for the first alternative on the host platform, or empty when unbound.
    pub fn keycaps(&self) -> Vec<String> {
        self.keycaps_on(KeyPlatform::current())
    }

    /// Keycap labels for the first alternative on `platform`, or empty when unbound.
    pub fn keycaps_on(&self, platform: KeyPlatform) -> Vec<String> {
        self.first()
            .map_or_else(Vec::new, |s| s.keycaps_on(platform))
    }

    /// Returns `true` if any sequence in `self` clashes with (equals or prefixes) any sequence in
    /// `other` on `platform`.
    pub fn clashes_with(&self, other: &Self, platform: KeyPlatform) -> bool {
        self.sequences
            .iter()
            .any(|a| other.sequences.iter().any(|b| a.clashes_with(b, platform)))
    }
}

impl FromStr for KeyBindings {
    type Err = KeymapError;

    fn from_str(spec: &str) -> Result<Self, Self::Err> {
        Self::parse_alternatives(spec)
    }
}

impl fmt::Display for KeyBindings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.sequences.is_empty() {
            return f.write_str("none");
        }
        for (i, seq) in self.sequences.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{seq}")?;
        }
        Ok(())
    }
}

impl From<KeySequence> for KeyBindings {
    fn from(sequence: KeySequence) -> Self {
        Self {
            sequences: vec![sequence],
        }
    }
}

impl From<Chord> for KeyBindings {
    fn from(chord: Chord) -> Self {
        Self {
            sequences: vec![KeySequence::single(chord)],
        }
    }
}

impl IntoIterator for KeyBindings {
    type Item = KeySequence;
    type IntoIter = std::vec::IntoIter<KeySequence>;

    fn into_iter(self) -> Self::IntoIter {
        self.sequences.into_iter()
    }
}

impl<'a> IntoIterator for &'a KeyBindings {
    type Item = &'a KeySequence;
    type IntoIter = std::slice::Iter<'a, KeySequence>;

    fn into_iter(self) -> Self::IntoIter {
        self.sequences.iter()
    }
}

/// Returns `true` when `chord` would type a printable character into a focused text field: no
/// shortcut modifier (`Primary`, `Ctrl`, `Alt`, `Super`, or `Hyper`; `Shift` alone still counts)
/// and a non-control character key (`ChordKey::Char(_)`).
///
/// Named non-character keys (`Tab`, `Escape`, `Enter`, `Backspace`, `Delete`, navigation keys
/// such as `Left`/`Right`/`Up`/`Down`, `F1`–`F24`, media keys) return `false`.
///
/// Note on stricter desktop text-field guards: callers that also want bare or `Shift`-only
/// editing/navigation keys (`Enter`, `Backspace`, `Delete`, arrows, etc.) suppressed while a text
/// field has focus—excluding everything without a shortcut modifier except `Tab`—can pass a
/// custom closure such as `|c| types_character(c) || (!has_mod(c) && c.key() != ChordKey::Tab)` to
/// [`Keymap::match_strokes_filtered`](super::Keymap::match_strokes_filtered). Subsequent strokes
/// inside an already-pending chord (such as `c` in `ctrl+k c`) are never filtered by
/// `suppress_first`. Zero-allocation.
#[inline]
pub fn types_character(chord: Chord) -> bool {
    let has_shortcut_mod = chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper);
    !has_shortcut_mod && matches!(chord.key(), ChordKey::Char(c) if !c.is_control())
}

/// Folds an ASCII C0 control character (`U+0001..=U+001A`) delivered while Control is held (for
/// example `⌃R` arriving as `Key::Text("\u{12}")` or `Key::Command('\u{12}')`) back to its
/// lowercase Latin letter (`'a'..='z'`) on the host [`KeyPlatform`].
///
/// Named keys (`Key::Backspace`, `Key::Tab`, `Key::Enter`) are never folded even when Control is
/// held. Returns `None` when Control is not held, when `ev.key` is not a single character in
/// `U+0001..=U+001A`, or for `NUL` (`U+0000`) / `ESC` (`U+001B`). Zero-allocation.
#[inline]
pub fn fold_ctrl_char(ev: &KeyEvent) -> Option<char> {
    fold_ctrl_char_on(ev, KeyPlatform::current())
}

/// Platform-parameterized variant of [`fold_ctrl_char`].
///
/// On [`KeyPlatform::Mac`], only Control (`mods.ctrl`) qualifies because Command (`⌘`) alone does
/// not emit C0 control characters. On Windows and Linux, Control (`mods.ctrl` or primary
/// `mods.cmd` resolved to Control) qualifies. Checks the `U+0001..=U+001A` character range before
/// computing held modifiers so normal keys return `None` immediately. Zero-allocation.
pub fn fold_ctrl_char_on(ev: &KeyEvent, platform: KeyPlatform) -> Option<char> {
    let ch = match &ev.key {
        Key::Command(c) => *c,
        Key::Text(t) => {
            let mut chars = t.chars();
            let c = chars.next()?;
            if chars.next().is_some() {
                return None;
            }
            c
        }
        _ => return None,
    };
    if !('\u{1}'..='\u{1a}').contains(&ch) {
        return None;
    }
    let ctrl_bit = if platform == KeyPlatform::Mac {
        CTRL
    } else {
        PRIMARY
    };
    (held(ev.mods, platform) & ctrl_bit != 0).then(|| char::from(b'a' + (ch as u8) - 1))
}
