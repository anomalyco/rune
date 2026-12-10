//! Key model, string numeric editing helpers, and keyboard translation for [`super::NumberPad`].

use rune::{Key, KeyEvent, Mods};

/// A single key on a [`super::NumberPad`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PadKey {
    /// Decimal digit `0..=9`. Values above `9` are rejected by numeric entry helpers and ignored
    /// by keypad layout builders.
    Digit(u8),
    /// Locale decimal separator key (`.` by default).
    Decimal,
    /// Leading negative sign toggle (`-`).
    Sign,
    /// Delete the last entered digit or separator (`⌫`).
    Backspace,
    /// Clear the entire draft (from a dedicated Clear key or a Backspace long press).
    Clear,
    /// Optional confirm / submit / custom action key (e.g. `"Done"`).
    Action,
}

impl PadKey {
    /// Returns `Some(PadKey::Digit(d))` when `d <= 9`, or `None` otherwise.
    #[inline]
    pub const fn digit(d: u8) -> Option<Self> {
        if d <= 9 { Some(Self::Digit(d)) } else { None }
    }

    /// Returns the numeric digit `0..=9` if this is a valid [`Self::Digit`].
    #[inline]
    pub const fn as_digit(self) -> Option<u8> {
        match self {
            Self::Digit(d) if d <= 9 => Some(d),
            _ => None,
        }
    }

    /// Static visible label for a valid digit key (`"0"`..`"9"`).
    #[inline]
    pub const fn digit_str(self) -> Option<&'static str> {
        match self {
            Self::Digit(0) => Some("0"),
            Self::Digit(1) => Some("1"),
            Self::Digit(2) => Some("2"),
            Self::Digit(3) => Some("3"),
            Self::Digit(4) => Some("4"),
            Self::Digit(5) => Some("5"),
            Self::Digit(6) => Some("6"),
            Self::Digit(7) => Some("7"),
            Self::Digit(8) => Some("8"),
            Self::Digit(9) => Some("9"),
            _ => None,
        }
    }

    /// Stable element key suffix appended to the keypad's prefix (`"{prefix}-{suffix}"`).
    #[inline]
    pub const fn key_suffix(self) -> &'static str {
        match self {
            Self::Digit(0) => "0",
            Self::Digit(1) => "1",
            Self::Digit(2) => "2",
            Self::Digit(3) => "3",
            Self::Digit(4) => "4",
            Self::Digit(5) => "5",
            Self::Digit(6) => "6",
            Self::Digit(7) => "7",
            Self::Digit(8) => "8",
            Self::Digit(9) => "9",
            Self::Digit(_) => "digit",
            Self::Decimal => "decimal",
            Self::Sign => "sign",
            Self::Backspace => "backspace",
            Self::Clear => "clear",
            Self::Action => "action",
        }
    }

    /// Optional telephone-keypad letter subtitle (ITU-T E.161) under digits `2..=9`.
    #[inline]
    pub const fn letters(self) -> Option<&'static str> {
        match self {
            Self::Digit(2) => Some("ABC"),
            Self::Digit(3) => Some("DEF"),
            Self::Digit(4) => Some("GHI"),
            Self::Digit(5) => Some("JKL"),
            Self::Digit(6) => Some("MNO"),
            Self::Digit(7) => Some("PQRS"),
            Self::Digit(8) => Some("TUV"),
            Self::Digit(9) => Some("WXYZ"),
            _ => None,
        }
    }

    /// Default English AccessKit label for this key.
    #[inline]
    pub const fn default_label(self) -> &'static str {
        match self {
            Self::Digit(0) => "0",
            Self::Digit(1) => "1",
            Self::Digit(2) => "2",
            Self::Digit(3) => "3",
            Self::Digit(4) => "4",
            Self::Digit(5) => "5",
            Self::Digit(6) => "6",
            Self::Digit(7) => "7",
            Self::Digit(8) => "8",
            Self::Digit(9) => "9",
            Self::Digit(_) => "Digit",
            Self::Decimal => "Decimal point",
            Self::Sign => "Negative sign",
            Self::Backspace => "Delete",
            Self::Clear => "Clear",
            Self::Action => "Done",
        }
    }
}

/// Result of applying a [`PadKey`] to a typed keypad entry buffer such as
/// [`super::DatePadBuffer`], [`super::TimePadBuffer`], or [`super::DateTimePadBuffer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PadEntryOutcome<T> {
    /// Draft changed; carries the assembled valid value if complete, or `None` if still partial.
    Changed(Option<T>),
    /// The final slot was filled and produced a valid value `T`.
    Completed(T),
    /// The buffer was cleared from a non-empty state.
    Cleared,
    /// The key was disallowed in the current position or by configured bounds.
    Rejected,
    /// [`PadKey::Action`] was pressed (buffer unchanged).
    Submitted,
    /// The key had no effect (for example Backspace or Clear on an already-empty buffer).
    Noop,
}

/// Result of applying a [`PadKey`] to a `String` draft via [`apply_pad_key_to_string`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringEditOutcome {
    /// Draft text changed and has not reached `max_len`.
    Changed,
    /// Draft text changed and just reached `max_len`.
    Completed,
    /// Draft text was cleared from a non-empty state.
    Cleared,
    /// Key was disallowed (duplicate decimal, disabled feature, or `max_len` reached).
    Rejected,
    /// [`PadKey::Action`] was pressed (draft unchanged).
    Submitted,
    /// Key had no effect (for example Backspace or Clear on an empty draft).
    Noop,
}

/// Editing rules for [`apply_pad_key_to_string`] and [`super::NumberPad::bind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NumericEntryConfig {
    /// Optional maximum character count (counting Unicode scalar values).
    pub max_len: Option<usize>,
    /// Whether [`PadKey::Decimal`] inserts [`Self::decimal_separator`].
    pub allow_decimal: bool,
    /// Decimal separator token (`"."` when empty).
    pub decimal_separator: String,
    /// When `true`, pressing [`PadKey::Decimal`] on an empty draft (or `"-"`) prepends `"0"`.
    pub leading_zero_on_decimal: bool,
    /// Whether [`PadKey::Sign`] toggles a leading `'-'`.
    pub allow_negative: bool,
}

impl Default for NumericEntryConfig {
    fn default() -> Self {
        Self {
            max_len: None,
            allow_decimal: false,
            decimal_separator: ".".to_owned(),
            leading_zero_on_decimal: false,
            allow_negative: false,
        }
    }
}

impl NumericEntryConfig {
    /// Returns the active decimal separator, falling back to `"."` when blank.
    #[inline]
    pub fn effective_separator(&self) -> &str {
        if self.decimal_separator.is_empty() { "." } else { &self.decimal_separator }
    }
}

#[inline]
fn char_len(s: &str) -> usize {
    if s.is_ascii() { s.len() } else { s.chars().count() }
}

/// Applies `key` to `buf` according to `cfg`, deduplicating decimals and honouring `max_len`.
pub fn apply_pad_key_to_string(
    buf: &mut String,
    key: PadKey,
    cfg: &NumericEntryConfig,
) -> StringEditOutcome {
    match key {
        PadKey::Digit(d) => {
            if d > 9 {
                return StringEditOutcome::Rejected;
            }
            if let Some(max_len) = cfg.max_len {
                let len = char_len(buf);
                if len >= max_len {
                    return StringEditOutcome::Rejected;
                }
                buf.push((b'0' + d) as char);
                if len + 1 == max_len { StringEditOutcome::Completed } else { StringEditOutcome::Changed }
            } else {
                buf.push((b'0' + d) as char);
                StringEditOutcome::Changed
            }
        }
        PadKey::Decimal => {
            if !cfg.allow_decimal {
                return StringEditOutcome::Rejected;
            }
            let sep = cfg.effective_separator();
            if buf.contains(sep) {
                return StringEditOutcome::Rejected;
            }
            let need_zero = cfg.leading_zero_on_decimal && (buf.is_empty() || buf == "-");
            let completed = if let Some(max_len) = cfg.max_len {
                let add_len = char_len(sep).saturating_add(usize::from(need_zero));
                let cur_len = char_len(buf);
                let next_len = cur_len.saturating_add(add_len);
                if next_len > max_len {
                    return StringEditOutcome::Rejected;
                }
                next_len == max_len
            } else {
                false
            };
            if need_zero {
                buf.push('0');
            }
            buf.push_str(sep);
            if completed { StringEditOutcome::Completed } else { StringEditOutcome::Changed }
        }
        PadKey::Sign => {
            if !cfg.allow_negative {
                return StringEditOutcome::Rejected;
            }
            if buf.starts_with('-') {
                buf.remove(0);
                return StringEditOutcome::Changed;
            }
            if cfg.max_len.is_some_and(|m| char_len(buf) >= m) {
                return StringEditOutcome::Rejected;
            }
            buf.insert(0, '-');
            StringEditOutcome::Changed
        }
        PadKey::Backspace => {
            if buf.is_empty() {
                return StringEditOutcome::Noop;
            }
            let sep = cfg.effective_separator();
            if cfg.allow_decimal && buf.ends_with(sep) {
                let next_len = buf.len() - sep.len();
                buf.truncate(next_len);
                StringEditOutcome::Changed
            } else if buf.pop().is_some() {
                StringEditOutcome::Changed
            } else {
                StringEditOutcome::Noop
            }
        }
        PadKey::Clear => {
            if buf.is_empty() {
                StringEditOutcome::Noop
            } else {
                buf.clear();
                StringEditOutcome::Cleared
            }
        }
        PadKey::Action => StringEditOutcome::Submitted,
    }
}

/// Converts a [`PadKey`] into a synthetic [`KeyEvent`] for focus-routed delivery via
/// [`rune::Tx::send_key`].
///
/// [`PadKey::Clear`] returns `None` because no single portable key clears an arbitrary focused
/// control without ambiguity (`Delete` clears only one segment in segmented date/time fields).
pub fn pad_key_to_key_event(key: PadKey, decimal_separator: &str) -> Option<KeyEvent> {
    let sep = if decimal_separator.is_empty() { "." } else { decimal_separator };
    let key = match key {
        PadKey::Digit(d) if d <= 9 => {
            Key::Text(["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"][usize::from(d)].to_owned())
        }
        PadKey::Digit(_) => return None,
        PadKey::Decimal => Key::Text(sep.to_owned()),
        PadKey::Sign => Key::Text("-".to_owned()),
        PadKey::Backspace => Key::Backspace,
        PadKey::Clear => return None,
        PadKey::Action => Key::Enter,
    };
    Some(KeyEvent { key, mods: Mods::default() })
}

/// Maps a hardware [`KeyEvent`] directed at a focused [`super::NumberPad`] to its corresponding
/// [`PadKey`], ignoring modified shortcuts (`cmd`, `ctrl`, `alt`, `logo`).
pub fn key_event_to_pad_key(ev: &KeyEvent, decimal_separator: &str) -> Option<PadKey> {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.alt || ev.mods.logo {
        return None;
    }
    let sep = if decimal_separator.is_empty() { "." } else { decimal_separator };
    match &ev.key {
        Key::Text(t) => {
            if t.len() == 1 && t.as_bytes()[0].is_ascii_digit() {
                return Some(PadKey::Digit(t.as_bytes()[0] - b'0'));
            }
            if t == sep {
                return Some(PadKey::Decimal);
            }
            if t == "-" {
                return Some(PadKey::Sign);
            }
            None
        }
        Key::Backspace => Some(PadKey::Backspace),
        Key::Delete | Key::Escape => Some(PadKey::Clear),
        Key::Enter => Some(PadKey::Action),
        _ => None,
    }
}