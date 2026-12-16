//! Compact Hunspell affix condition matcher (`.`, literal characters, `[abc]`, `[^abc]`).
//!
//! Per Hunspell's specification, `-` inside `[...]` is treated as a literal character rather than
//! a character range.

use alloc::vec::Vec;

use crate::error::HunspellError;
use crate::error::MAX_CLASS_CHARS;
use crate::error::MAX_CONDITION_OPS;
use crate::error::MAX_CONDITION_POOL;

/// Single compiled atom of a Hunspell affix condition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CondOp {
    /// Wildcard `.` matching any single Unicode scalar value.
    Any,
    /// Literal Unicode scalar value.
    Char(char),
    /// Positive (`negated == false`) or negated (`negated == true`) character class referencing
    /// `ConditionPool::classes[offset..offset + len]`.
    Class {
        offset: u32,
        len: u16,
        negated: bool,
    },
}

impl CondOp {
    #[inline]
    fn matches(self, ch: char, classes: &[char]) -> bool {
        match self {
            Self::Any => true,
            Self::Char(expected) => ch == expected,
            Self::Class {
                offset,
                len,
                negated,
            } => {
                let start = offset as usize;
                let end = start + usize::from(len);
                let found = classes[start..end].contains(&ch);
                found != negated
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
    classes: Vec<char>,
}

impl ConditionPool {
    /// Creates an empty condition pool.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Parses and appends `raw`, returning a compact [`Condition`] handle.
    pub(crate) fn parse(&mut self, raw: &str, line: usize) -> Result<Condition, HunspellError> {
        if raw.is_empty() || raw == "." {
            return Ok(Condition::ANY);
        }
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
                    let negated = if chars.peek() == Some(&'^') {
                        chars.next();
                        true
                    } else {
                        false
                    };
                    let class_start = self.classes.len();
                    let mut closed = false;
                    let mut class_len = 0usize;
                    for member in chars.by_ref() {
                        if member == ']' {
                            closed = true;
                            break;
                        }
                        class_len += 1;
                        if class_len > MAX_CLASS_CHARS || self.classes.len() >= MAX_CONDITION_POOL {
                            return Err(HunspellError::LimitExceeded);
                        }
                        self.classes.push(member);
                    }
                    if !closed || class_len == 0 {
                        return Err(HunspellError::InvalidCondition { line });
                    }
                    let offset =
                        u32::try_from(class_start).map_err(|_| HunspellError::LimitExceeded)?;
                    let len = u16::try_from(class_len).map_err(|_| HunspellError::LimitExceeded)?;
                    CondOp::Class {
                        offset,
                        len,
                        negated,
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

    /// Matches `cond` against the front of `strip + rest` without allocating a combined string
    /// (used for 1-fold `PFX` rules).
    #[inline]
    pub(crate) fn matches_prefix_parts(&self, cond: Condition, strip: &str, rest: &str) -> bool {
        if cond.is_any() {
            return true;
        }
        let ops = self.slice(cond);
        let mut chars = strip.chars().chain(rest.chars());
        for &op in ops {
            let Some(ch) = chars.next() else {
                return false;
            };
            if !op.matches(ch, &self.classes) {
                return false;
            }
        }
        true
    }

    /// Matches `cond` against the front of `stem` (used for `PFX` rules).
    #[inline]
    pub(crate) fn matches_prefix(&self, cond: Condition, stem: &str) -> bool {
        if cond.is_any() {
            return true;
        }
        let ops = self.slice(cond);
        let mut chars = stem.chars();
        for &op in ops {
            let Some(ch) = chars.next() else {
                return false;
            };
            if !op.matches(ch, &self.classes) {
                return false;
            }
        }
        true
    }

    /// Matches `cond` against the back of `rest + strip` without allocating a combined string
    /// (used for `SFX` rules).
    #[inline]
    pub(crate) fn matches_suffix_parts(&self, cond: Condition, rest: &str, strip: &str) -> bool {
        if cond.is_any() {
            return true;
        }
        let ops = self.slice(cond);
        let mut chars = strip.chars().rev().chain(rest.chars().rev());
        for &op in ops.iter().rev() {
            let Some(ch) = chars.next() else {
                return false;
            };
            if !op.matches(ch, &self.classes) {
                return false;
            }
        }
        true
    }

    /// Trims excess vector capacity after loading finishes.
    pub(crate) fn shrink_to_fit(&mut self) {
        self.ops.shrink_to_fit();
        self.classes.shrink_to_fit();
    }

    #[inline]
    fn slice(&self, cond: Condition) -> &[CondOp] {
        let start = cond.offset as usize;
        let end = start + usize::from(cond.len);
        &self.ops[start..end]
    }
}
