//! Compact Hunspell affix condition matcher (`.`, literal characters, `[abc]`, `[^abc]`).
//!
//! Per Hunspell's specification, `-` inside `[...]` is treated as a literal character rather than
//! a character range. Pure-ASCII character classes pack into inline 128-bit `[u64; 2]` bitmasks
//! without appending to `ConditionPool::classes`, and matching steps over UTF-8 byte cursors
//! directly, decoding a full `char` only for bytes `>= 0x80`.

use alloc::vec::Vec;

use crate::aff::AffixRule;
use crate::error::HunspellError;
use crate::error::MAX_CLASS_CHARS;
use crate::error::MAX_CONDITION_OPS;
use crate::error::MAX_CONDITION_POOL;

/// Sets the bit for an ASCII byte (`byte < 0x80`) in a 128-bit mask.
#[inline]
const fn set_ascii(mask: &mut [u64; 2], byte: u8) {
    debug_assert!(byte < 0x80);
    mask[(byte >> 6) as usize] |= 1u64 << (byte & 63);
}

/// Returns `true` if the ASCII byte (`byte < 0x80`) is set in `mask`.
#[inline]
const fn ascii_contains(mask: [u64; 2], byte: u8) -> bool {
    debug_assert!(byte < 0x80);
    (mask[(byte >> 6) as usize] >> (byte & 63)) & 1 != 0
}

/// Clears every bit present in `drop` from `mask`.
#[inline]
const fn clear_ascii(mask: [u64; 2], drop: [u64; 2]) -> [u64; 2] {
    [mask[0] & !drop[0], mask[1] & !drop[1]]
}

/// Encodes a pure-ASCII class, mapping an emptied negated class to [`CondOp::Any`].
#[inline]
const fn ascii_class_op(ascii: [u64; 2], negated: bool) -> CondOp {
    match (negated, ascii[0] == 0 && ascii[1] == 0) {
        (true, true) => CondOp::Any,
        (true, false) => CondOp::AsciiNegClass(ascii),
        (false, _) => CondOp::AsciiClass(ascii),
    }
}

/// Character class containing at least one non-ASCII scalar value (`ascii` holds ASCII members;
/// `ConditionPool::classes[offset..offset + len]` holds non-ASCII members).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UnicodeClass {
    ascii: [u64; 2],
    offset: u32,
    len: u16,
    negated: bool,
}

/// Single compiled atom of a Hunspell affix condition (`<= 24` bytes via out-of-line Unicode
/// class metadata in `ConditionPool::unicode_classes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CondOp {
    /// Wildcard `.` matching any single Unicode scalar value.
    Any,
    /// Literal Unicode scalar value.
    Char(char),
    /// Positive pure-ASCII character class stored as a 128-bit mask over bytes `0..=127`.
    AsciiClass([u64; 2]),
    /// Negated pure-ASCII character class (matches every non-ASCII scalar unconditionally).
    AsciiNegClass([u64; 2]),
    /// Positive or negated class with at least one non-ASCII member.
    UnicodeClass(u32),
}

impl CondOp {
    #[inline]
    fn matches_ascii(self, byte: u8, unicode: &[UnicodeClass]) -> bool {
        debug_assert!(byte < 0x80);
        match self {
            Self::Any => true,
            Self::Char(expected) => char::from(byte) == expected,
            Self::AsciiClass(mask) => ascii_contains(mask, byte),
            Self::AsciiNegClass(mask) => !ascii_contains(mask, byte),
            Self::UnicodeClass(idx) => {
                let class = unicode[idx as usize];
                ascii_contains(class.ascii, byte) != class.negated
            }
        }
    }

    #[inline]
    fn matches_non_ascii(self, ch: char, unicode: &[UnicodeClass], classes: &[char]) -> bool {
        debug_assert!(!ch.is_ascii());
        match self {
            Self::Any | Self::AsciiNegClass(_) => true,
            Self::AsciiClass(_) => false,
            Self::Char(expected) => ch == expected,
            Self::UnicodeClass(idx) => {
                let class = unicode[idx as usize];
                let start = class.offset as usize;
                let end = start + usize::from(class.len);
                classes[start..end].contains(&ch) != class.negated
            }
        }
    }
}

/// Handle referencing a compiled condition slice in [`ConditionPool`].
///
/// `len == 0` denotes the unconditional `.` pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Condition {
    offset: u32,
    len: u16,
}

impl Condition {
    /// Unconditional condition matching every stem.
    pub(crate) const ANY: Self = Self { offset: 0, len: 0 };

    /// Returns `true` if this condition matches every stem unconditionally.
    #[inline]
    pub(crate) const fn is_any(self) -> bool {
        self.len == 0
    }
}

/// Flat storage for all compiled affix conditions belonging to one dictionary.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConditionPool {
    ops: Vec<CondOp>,
    unicode_classes: Vec<UnicodeClass>,
    classes: Vec<char>,
}

impl ConditionPool {
    /// Creates an empty condition pool.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Parses and appends `raw`, returning a compact [`Condition`] handle.
    pub(crate) fn parse(&mut self, raw: &str, line: usize) -> Result<Condition, HunspellError> {
        if raw.is_empty() || raw == "." { return Ok(Condition::ANY); }
        let start_op = self.ops.len();
        let mut chars = raw.chars().peekable();
        let mut op_count = 0usize;

        while let Some(ch) = chars.next() {
            op_count += 1;
            if op_count > MAX_CONDITION_OPS || self.ops.len() >= MAX_CONDITION_POOL {
                return Err(HunspellError::LimitExceeded);
            }
            let op = match ch {
                '.' => CondOp::Any,
                '[' => {
                    let negated = chars.next_if_eq(&'^').is_some();
                    let class_start = self.classes.len();
                    let mut ascii = [0u64; 2];
                    let mut closed = false;
                    let mut class_len = 0usize;
                    for member in chars.by_ref() {
                        if member == ']' {
                            closed = true;
                            break;
                        }
                        class_len += 1;
                        if class_len > MAX_CLASS_CHARS {
                            return Err(HunspellError::LimitExceeded);
                        }
                        if member.is_ascii() {
                            set_ascii(&mut ascii, member as u8);
                        } else {
                            if self.classes.len() >= MAX_CONDITION_POOL {
                                return Err(HunspellError::LimitExceeded);
                            }
                            self.classes.push(member);
                        }
                    }
                    if !closed || class_len == 0 {
                        return Err(HunspellError::InvalidCondition { line });
                    }
                    let non_ascii_len = self.classes.len() - class_start;
                    if non_ascii_len == 0 {
                        ascii_class_op(ascii, negated)
                    } else {
                        let offset = u32::try_from(class_start).map_err(|_| HunspellError::LimitExceeded)?;
                        let len = u16::try_from(non_ascii_len).map_err(|_| HunspellError::LimitExceeded)?;
                        let idx = u32::try_from(self.unicode_classes.len()).map_err(|_| HunspellError::LimitExceeded)?;
                        self.unicode_classes.push(UnicodeClass { ascii, offset, len, negated });
                        CondOp::UnicodeClass(idx)
                    }
                }
                literal => CondOp::Char(literal),
            };
            self.ops.push(op);
        }

        let offset = u32::try_from(start_op).map_err(|_| HunspellError::LimitExceeded)?;
        let len = u16::try_from(op_count).map_err(|_| HunspellError::LimitExceeded)?;
        Ok(Condition { offset, len })
    }

    /// Removes `ignore` characters from compiled conditions on `rules` in place: drops literal
    /// matches, prunes class members (mapping emptied negated classes to `.` and emptied positive
    /// classes to a never-matching empty class), and normalizes 0-op conditions to
    /// [`Condition::ANY`].
    ///
    /// Every non-`ANY` condition from [`Self::parse`] owns a disjoint slice of `self.ops`,
    /// `self.unicode_classes`, and `self.classes`, so compacting each rule in place never aliases
    /// another rule.
    pub(crate) fn strip_ignores(&mut self, rules: &mut [AffixRule], ignore: &[char]) {
        if ignore.is_empty() { return; }
        let mut ignore_ascii = [0u64; 2];
        let mut has_non_ascii_ignore = false;
        for &ch in ignore {
            if ch.is_ascii() {
                set_ascii(&mut ignore_ascii, ch as u8);
            } else {
                has_non_ascii_ignore = true;
            }
        }
        for rule in rules {
            if rule.cond.is_any() { continue; }
            let start = rule.cond.offset as usize;
            let end = start + usize::from(rule.cond.len);
            let mut write = start;
            for read in start..end {
                let next = match self.ops[read] {
                    CondOp::Any => CondOp::Any,
                    CondOp::Char(ch) if ignore.contains(&ch) => continue,
                    CondOp::Char(ch) => CondOp::Char(ch),
                    CondOp::AsciiClass(mask) => CondOp::AsciiClass(clear_ascii(mask, ignore_ascii)),
                    CondOp::AsciiNegClass(mask) => {
                        ascii_class_op(clear_ascii(mask, ignore_ascii), true)
                    }
                    CondOp::UnicodeClass(idx) => {
                        let class = &mut self.unicode_classes[idx as usize];
                        let ascii = clear_ascii(class.ascii, ignore_ascii);
                        let c_start = class.offset as usize;
                        let c_end = c_start + usize::from(class.len);
                        let new_len = if has_non_ascii_ignore {
                            let mut c_write = c_start;
                            for c_read in c_start..c_end {
                                let member = self.classes[c_read];
                                if !ignore.contains(&member) {
                                    self.classes[c_write] = member;
                                    c_write += 1;
                                }
                            }
                            (c_write - c_start) as u16
                        } else {
                            class.len
                        };
                        class.ascii = ascii;
                        class.len = new_len;
                        if new_len == 0 { ascii_class_op(ascii, class.negated) } else { CondOp::UnicodeClass(idx) }
                    }
                };
                self.ops[write] = next;
                write += 1;
            }
            let new_len = (write - start) as u16;
            rule.cond = if new_len == 0 { Condition::ANY } else { Condition { offset: rule.cond.offset, len: new_len } };
        }
    }

    /// Matches `cond` against the front of `strip + rest` without allocating a combined string
    /// (used for 1-fold `PFX` rules).
    #[inline]
    pub(crate) fn matches_prefix_parts(&self, cond: Condition, strip: &str, rest: &str) -> bool {
        if cond.is_any() { return true; }
        let ops = self.slice(cond);
        if strip.is_empty() {
            return rest.len() >= ops.len() && self.match_forward_part(ops, rest) == Some(ops.len());
        }
        if strip.len().saturating_add(rest.len()) < ops.len() { return false; }
        let Some(consumed) = self.match_forward_part(ops, strip) else { return false; };
        let remaining = &ops[consumed..];
        remaining.is_empty()
            || (rest.len() >= remaining.len()
                && self.match_forward_part(remaining, rest) == Some(remaining.len()))
    }

    /// Matches `cond` against the front of `stem` (used for `PFX` rules).
    #[inline]
    pub(crate) fn matches_prefix(&self, cond: Condition, stem: &str) -> bool {
        if cond.is_any() { return true; }
        let ops = self.slice(cond);
        stem.len() >= ops.len() && self.match_forward_part(ops, stem) == Some(ops.len())
    }

    /// Matches `cond` against the back of `rest + strip` without allocating a combined string
    /// (used for `SFX` rules).
    #[inline]
    pub(crate) fn matches_suffix_parts(&self, cond: Condition, rest: &str, strip: &str) -> bool {
        if cond.is_any() { return true; }
        let ops = self.slice(cond);
        if strip.is_empty() {
            return rest.len() >= ops.len()
                && self.match_backward_part(ops, rest) == Some(ops.len());
        }
        if rest.len().saturating_add(strip.len()) < ops.len() { return false; }
        let Some(consumed) = self.match_backward_part(ops, strip) else { return false; };
        let remaining = &ops[..ops.len() - consumed];
        remaining.is_empty()
            || (rest.len() >= remaining.len()
                && self.match_backward_part(remaining, rest) == Some(remaining.len()))
    }

    /// Trims excess vector capacity after loading finishes.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.ops.shrink_to_fit();
        self.unicode_classes.shrink_to_fit();
        self.classes.shrink_to_fit();
    }

    #[inline]
    fn match_forward_part(&self, ops: &[CondOp], text: &str) -> Option<usize> {
        let bytes = text.as_bytes();
        let mut byte_idx = 0usize;
        for (op_idx, &op) in ops.iter().enumerate() {
            let Some(&byte) = bytes.get(byte_idx) else { return Some(op_idx); };
            let matched = if byte.is_ascii() {
                byte_idx += 1;
                op.matches_ascii(byte, &self.unicode_classes)
            } else {
                let ch = text[byte_idx..].chars().next()?;
                byte_idx += ch.len_utf8();
                op.matches_non_ascii(ch, &self.unicode_classes, &self.classes)
            };
            if !matched { return None; }
        }
        Some(ops.len())
    }

    #[inline]
    fn match_backward_part(&self, ops: &[CondOp], text: &str) -> Option<usize> {
        let bytes = text.as_bytes();
        let mut byte_idx = bytes.len();
        for (op_idx, &op) in ops.iter().rev().enumerate() {
            if byte_idx == 0 { return Some(op_idx); }
            let byte = bytes[byte_idx - 1];
            let matched = if byte.is_ascii() {
                byte_idx -= 1;
                op.matches_ascii(byte, &self.unicode_classes)
            } else {
                let ch = text[..byte_idx].chars().next_back()?;
                byte_idx -= ch.len_utf8();
                op.matches_non_ascii(ch, &self.unicode_classes, &self.classes)
            };
            if !matched { return None; }
        }
        Some(ops.len())
    }

    #[inline]
    fn slice(&self, cond: Condition) -> &[CondOp] {
        let start = cond.offset as usize;
        let end = start + usize::from(cond.len);
        &self.ops[start..end]
    }
}

#[cfg(test)]
#[path = "condition_fast_tests.rs"]
mod fast_tests;
