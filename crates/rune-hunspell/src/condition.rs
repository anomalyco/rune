//! Compact Hunspell affix condition matcher (`.`, literal characters, `[abc]`, `[^abc]`).
//!
//! Per Hunspell's specification, `-` inside `[...]` is treated as a literal character rather than
//! a character range.

use alloc::vec::Vec;

use crate::aff::AffixRule;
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

    /// Removes `ignore` characters from compiled conditions on `rules` in place: drops literal
    /// matches, prunes class members (mapping emptied negated classes to `.` and emptied positive
    /// classes to a never-matching empty class), and normalizes 0-op conditions to
    /// [`Condition::ANY`].
    ///
    /// Every non-`ANY` condition from [`Self::parse`] owns a disjoint slice of `self.ops` and
    /// `self.classes`, so compacting each rule in place never aliases another rule.
    pub(crate) fn strip_ignores(&mut self, rules: &mut [AffixRule], ignore: &[char]) {
        if ignore.is_empty() {
            return;
        }
        for rule in rules {
            if rule.cond.is_any() {
                continue;
            }
            let start = rule.cond.offset as usize;
            let end = start + usize::from(rule.cond.len);
            let mut write = start;
            for read in start..end {
                let next = match self.ops[read] {
                    CondOp::Any => CondOp::Any,
                    CondOp::Char(ch) if ignore.contains(&ch) => continue,
                    CondOp::Char(ch) => CondOp::Char(ch),
                    CondOp::Class { offset, len, negated } => {
                        let c_start = offset as usize;
                        let c_end = c_start + usize::from(len);
                        let mut c_write = c_start;
                        for c_read in c_start..c_end {
                            let member = self.classes[c_read];
                            if !ignore.contains(&member) {
                                self.classes[c_write] = member;
                                c_write += 1;
                            }
                        }
                        match ((c_write - c_start) as u16, negated) {
                            (0, true) => CondOp::Any,
                            (0, false) => CondOp::Class { offset: 0, len: 0, negated: false },
                            (new_len, _) => CondOp::Class { offset, len: new_len, negated },
                        }
                    }
                };
                self.ops[write] = next;
                write += 1;
            }
            let new_len = (write - start) as u16;
            rule.cond = if new_len == 0 {
                Condition::ANY
            } else {
                Condition { offset: rule.cond.offset, len: new_len }
            };
        }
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
