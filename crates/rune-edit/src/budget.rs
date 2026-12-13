//! Configurable text-length budgets ([`InputBudget`], [`LengthUnit`], [`BudgetScope`]) for
//! single- and multi-caret edits on [`TextEdit`].

use unicode_segmentation::UnicodeSegmentation;

use super::TextEdit;

/// How [`InputBudget`] measures text length.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LengthUnit {
    /// Unicode scalar values (`str::chars().count()`), matching `El::max_len` and PDF `MaxLen`.
    #[default]
    Chars,
    /// UTF-16 code units (`str::encode_utf16().count()`), matching HTML `maxlength` and JS
    /// `String.length` (non-BMP characters such as emoji use surrogate pairs and count as 2).
    Utf16,
}

impl LengthUnit {
    /// Length of `s` in this unit.
    #[inline]
    pub fn measure(self, s: &str) -> usize {
        match self {
            Self::Chars => s.chars().count(),
            Self::Utf16 => s.encode_utf16().count(),
        }
    }

    /// Length of a single Unicode scalar in this unit (`1` for [`Self::Chars`]; `1` or `2` for
    /// [`Self::Utf16`]).
    #[inline]
    pub const fn char_len(self, c: char) -> usize {
        match self {
            Self::Chars => 1,
            Self::Utf16 => c.len_utf16(),
        }
    }
}

/// Which edits an [`InputBudget`] enforces its limit on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BudgetScope {
    /// Enforce on all edits: keyboard input, paste, IME commit, and programmatic
    /// [`TextEdit::insert`], [`TextEdit::insert_pill`], and [`TextEdit::replace_with_pill`].
    #[default]
    AllEdits,
    /// Enforce only on user-initiated edits (keyboard typing, Enter/Tab insertion, paste, and IME
    /// commit). Programmatic [`TextEdit::insert`], [`TextEdit::insert_pill`],
    /// [`TextEdit::replace_with_pill`], and active `Ime::Preedit` stay unrestricted.
    UserInputOnly,
}

/// Maximum text length budget for a [`TextEdit`] (via [`TextEdit::set_input_budget`],
/// [`TextEdit::with_input_budget`], or `El::input_budget`).
///
/// [`InputBudget::chars`] counts Unicode scalar values across all edits (matching `El::max_len`).
/// [`InputBudget::utf16_user`] matches browser HTML `maxlength` / JS `String.length`: UTF-16 code
/// units enforced on user typing, paste, and IME commits while leaving programmatic
/// [`TextEdit::insert`] and active `Ime::Preedit` unrestricted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InputBudget {
    max: usize,
    unit: LengthUnit,
    scope: BudgetScope,
}

impl InputBudget {
    /// Budget with explicit `max`, `unit`, and `scope`.
    #[inline]
    pub const fn new(max: usize, unit: LengthUnit, scope: BudgetScope) -> Self {
        Self { max, unit, scope }
    }

    /// At most `max` Unicode scalar values across all edits (matching `El::max_len`).
    #[inline]
    pub const fn chars(max: usize) -> Self {
        Self { max, unit: LengthUnit::Chars, scope: BudgetScope::AllEdits }
    }

    /// At most `max` UTF-16 code units across all edits.
    #[inline]
    pub const fn utf16(max: usize) -> Self {
        Self { max, unit: LengthUnit::Utf16, scope: BudgetScope::AllEdits }
    }

    /// At most `max` UTF-16 code units for user input only (typing, paste, IME commit), leaving
    /// programmatic [`TextEdit::insert`] and active `Ime::Preedit` unrestricted.
    #[inline]
    pub const fn utf16_user(max: usize) -> Self {
        Self { max, unit: LengthUnit::Utf16, scope: BudgetScope::UserInputOnly }
    }

    /// Return a copy of this budget using `unit`.
    #[inline]
    pub const fn with_unit(mut self, unit: LengthUnit) -> Self {
        self.unit = unit;
        self
    }

    /// Return a copy of this budget using `scope`.
    #[inline]
    pub const fn with_scope(mut self, scope: BudgetScope) -> Self {
        self.scope = scope;
        self
    }

    /// Return a copy of this budget enforced on user input only ([`BudgetScope::UserInputOnly`]).
    #[inline]
    pub const fn user_input_only(mut self) -> Self {
        self.scope = BudgetScope::UserInputOnly;
        self
    }

    /// The maximum length in [`Self::unit`] units.
    #[inline]
    pub const fn max(self) -> usize {
        self.max
    }

    /// The length counting unit.
    #[inline]
    pub const fn unit(self) -> LengthUnit {
        self.unit
    }

    /// Which edits enforce this budget.
    #[inline]
    pub const fn scope(self) -> BudgetScope {
        self.scope
    }

    /// Measure `s` in this budget's counting unit.
    #[inline]
    pub fn measure(self, s: &str) -> usize {
        self.unit.measure(s)
    }

    #[inline]
    pub(crate) const fn applies_to(self, origin: EditOrigin) -> bool {
        match self.scope {
            BudgetScope::AllEdits => true,
            BudgetScope::UserInputOnly => matches!(origin, EditOrigin::User),
        }
    }
}

/// Whether an edit came from the user (keyboard, paste, IME commit) or programmatic API code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditOrigin {
    User,
    Programmatic,
}

/// Longest extended-grapheme-cluster prefix of `s` whose length in `unit` is at most `room`.
/// Never splits UTF-8 sequences, surrogate pairs, combining marks, flags, or ZWJ emoji clusters.
pub(crate) fn fit_prefix(s: &str, room: usize, unit: LengthUnit) -> &str {
    if room == 0 || s.is_empty() {
        return "";
    }
    // Every valid UTF-8 scalar satisfies both `1 <= len_utf8` and `len_utf16 <= len_utf8`.
    if s.len() <= room || unit.measure(s) <= room {
        return s;
    }
    let mut used = 0usize;
    let end = s
        .grapheme_indices(true)
        .take_while(|(_, g)| {
            used = used.saturating_add(unit.measure(g));
            used <= room
        })
        .last()
        .map_or(0, |(i, g)| i + g.len());
    &s[..end]
}

impl TextEdit {
    /// Set or clear the text-length budget enforced on this field.
    ///
    /// Text already longer than `budget.max()` (or set via [`Self::replace_text`] /
    /// [`Self::replace_text_recorded`]) is kept as-is and only prevented from growing further.
    pub fn set_input_budget(&mut self, budget: Option<InputBudget>) {
        self.input_budget = budget;
    }

    /// Builder variant of [`Self::set_input_budget`].
    pub fn with_input_budget(mut self, budget: InputBudget) -> Self {
        self.input_budget = Some(budget);
        self
    }

    /// The field's active [`InputBudget`], if any.
    pub fn input_budget(&self) -> Option<InputBudget> {
        self.input_budget
    }

    /// Mirrors the field's `El::max_len`: the most Unicode scalar values the text may hold across
    /// all edits. `None` clears the budget. See [`Self::set_input_budget`] for UTF-16 counting or
    /// user-input-only enforcement.
    #[doc(hidden)]
    pub fn set_max_len(&mut self, max: Option<usize>) {
        self.input_budget = max.map(InputBudget::chars);
    }

    /// The maximum length of the active [`InputBudget`], if any.
    pub fn max_len(&self) -> Option<usize> {
        self.input_budget.map(InputBudget::max)
    }

    #[inline]
    pub(crate) fn active_budget(&self, origin: EditOrigin) -> Option<InputBudget> {
        self.input_budget.filter(|b| b.applies_to(origin))
    }

    /// Longest grapheme-aligned prefix of `s` that fits in place of `a..b` under `budget`.
    /// A composition shows in full while composed; only its commit is cut. Text already longer
    /// than `budget.max()` is not shrunk, only prevented from growing.
    pub(crate) fn fit_with<'s>(&self, budget: InputBudget, a: usize, b: usize, s: &'s str) -> &'s str {
        if s.is_empty() || a.saturating_add(self.text.len() - b).saturating_add(s.len()) <= budget.max {
            return s;
        }
        let kept = budget.unit.measure(&self.text[..a]) + budget.unit.measure(&self.text[b..]);
        let room = budget.max.saturating_sub(kept);
        fit_prefix(s, room, budget.unit)
    }

    /// Whether all of `s` fits in place of byte range `a..b` under `budget` without truncation.
    pub(crate) fn fits_all(&self, budget: InputBudget, a: usize, b: usize, s: &str) -> bool {
        if s.is_empty() || a.saturating_add(self.text.len() - b).saturating_add(s.len()) <= budget.max {
            return true;
        }
        let kept = budget.unit.measure(&self.text[..a]) + budget.unit.measure(&self.text[b..]);
        kept.saturating_add(budget.unit.measure(s)) <= budget.max
    }

    /// Truncates sorted, non-overlapping multi-caret replacements in document order against a
    /// shared remaining `budget`.
    ///
    /// Returns `None` on full rejection (at least one edit tried to insert, none fit, and there
    /// were no intentional pure deletions), signaling the caller to leave text, selections, and
    /// undo history untouched. Otherwise returns a per-edit `apply` mask (`false` preserves an
    /// unspent selection whose insertion was truncated to empty).
    pub(crate) fn fit_multi(
        &self,
        budget: InputBudget,
        merged: &mut [(bool, (usize, usize), String)],
    ) -> Option<Vec<bool>> {
        let mut orig_inserts = 0usize;
        let mut orig_deletes = 0usize;
        let mut removed_bytes = 0usize;
        let mut ins_bytes = 0usize;
        for &(_, (a, b), ref s) in merged.iter() {
            removed_bytes += b - a;
            ins_bytes = ins_bytes.saturating_add(s.len());
            if s.is_empty() {
                if a < b {
                    orig_deletes += 1;
                }
            } else {
                orig_inserts += 1;
            }
        }
        // Pure deletions are always allowed, even when existing text exceeds the budget.
        if orig_inserts == 0 {
            return Some(vec![true; merged.len()]);
        }
        // Byte fast path: both Unicode scalar count and UTF-16 code-unit count are `<= len()`.
        let kept_bytes = self.text.len() - removed_bytes;
        if kept_bytes.saturating_add(ins_bytes) <= budget.max {
            return Some(vec![true; merged.len()]);
        }

        let mut kept = 0usize;
        let mut cursor = 0usize;
        for &(_, (a, b), _) in merged.iter() {
            kept += budget.unit.measure(&self.text[cursor..a]);
            cursor = b;
        }
        kept += budget.unit.measure(&self.text[cursor..]);

        let mut remaining = budget.max.saturating_sub(kept);
        let mut orig_non_empty = Vec::with_capacity(merged.len());
        let mut kept_inserts = 0usize;
        for (_, _, s) in merged.iter_mut() {
            let was_non_empty = !s.is_empty();
            orig_non_empty.push(was_non_empty);
            if was_non_empty {
                let fit_len = fit_prefix(s, remaining, budget.unit).len();
                s.truncate(fit_len);
                if fit_len > 0 {
                    remaining -= budget.unit.measure(s);
                    kept_inserts += 1;
                }
            }
        }

        if kept_inserts == 0 && orig_deletes == 0 {
            return None;
        }

        // Preserve any caret's selection whose insertion was truncated to empty when its freed
        // budget was not consumed by another caret.
        let mut apply = vec![true; merged.len()];
        for (i, &(_, (a, b), ref s)) in merged.iter().enumerate() {
            if orig_non_empty[i] && s.is_empty() {
                if kept_inserts == 0 {
                    apply[i] = false;
                } else {
                    let sel_len = if a < b { budget.unit.measure(&self.text[a..b]) } else { 0 };
                    if sel_len <= remaining {
                        remaining -= sel_len;
                        apply[i] = false;
                    }
                }
            }
        }
        if apply.iter().all(|&a| !a) {
            return None;
        }
        Some(apply)
    }
}

#[cfg(test)]
#[path = "budget_tests.rs"]
mod tests;