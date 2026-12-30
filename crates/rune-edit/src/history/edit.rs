//! The [`TextEdit`] side of undo and redo: snapshots and ranged captures an edit records from,
//! undo groups, and undo, redo and clearing the history.

use super::*;
use crate::display_map::{TransformShift, normalize_transform_shifts, push_transform_shift};

#[cfg(test)]
std::thread_local! {
    static SNAPSHOT_NOW_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_snapshot_calls() {
    SNAPSHOT_NOW_CALLS.with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn snapshot_calls() -> usize {
    SNAPSHOT_NOW_CALLS.with(std::cell::Cell::get)
}

impl TextEdit {
    /// Maximum number of undo steps retained in the edit history.
    pub const MAX_HISTORY_STEPS: usize = HISTORY_STEPS;

    /// Drop the undo and redo stacks, keeping text, marks, blocks, soft breaks and the selection
    /// (after loading a sent message back into a composer to edit it, say).
    pub fn clear_history(&mut self) {
        self.history = history::empty_history();
        if self.group.is_open() {
            self.sync_invariants();
            self.group = self.group_from_here();
        }
    }

    /// An undo group opened on the document as it is now.
    pub(crate) fn group_from_here(&self) -> Group {
        if self.secure { Group::Unrecorded } else { Group::Open(self.snapshot_now(), Vec::new()) }
    }

    pub(crate) fn record_group_shift(&mut self, at: usize, del: usize, ins: usize) {
        if let Group::Open(_, ops) = &mut self.group {
            push_transform_shift(ops, TransformShift { at, del, ins });
        }
    }

    /// Edits record undo steps: not on a secure field, and not inside an undo group, whose
    /// edits become one step when it closes.
    pub(crate) fn recording(&self) -> bool {
        !self.secure && !self.group.is_open()
    }

    /// End a typing group on a pointer selection or focus change.
    pub fn break_history_group(&mut self) {
        if self.history.run != Run::Closed { Arc::make_mut(&mut self.history).run = Run::Closed; }
    }

    pub(crate) fn snapshot_now(&self) -> Snapshot {
        #[cfg(test)]
        SNAPSHOT_NOW_CALLS.with(|c| c.set(c.get() + 1));
        Snapshot {
            text: Arc::new(Wiped(self.text.clone())),
            anchor: self.anchor,
            focus: self.focus,
            secondary: SharedSlice::from_vec(self.secondary_pairs()),
            marks: self.marks.clone(),
            blocks: self.blocks.snapshot_sparse(),
            soft_breaks: self.soft_breaks.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn snapshot(&self) -> Option<Snapshot> {
        self.recording().then(|| self.snapshot_now())
    }

    #[inline]
    fn all_carets_collapsed(&self) -> bool {
        self.anchor == self.focus && self.secondary.iter().all(|c| c.anchor == c.focus)
    }

    /// Apply `change` (in reverse for undo, forward for redo) and restore its metadata.
    fn restore(&mut self, change: &Change, reverse: bool) {
        let meta = if reverse { &change.before } else { &change.after };
        self.clear_drag_anchor();
        if change.extra.is_empty() {
            let (from, with) = if reverse {
                (change.inserted.as_str(), change.removed.as_str())
            } else {
                (change.removed.as_str(), change.inserted.as_str())
            };
            let (at, len) = (change.at, from.len());
            if &self.text[at..at + len] != with {
                let (prev_hash, new_hash) = crate::replace::fx_hash_splice_pair(
                    self.text.as_bytes(),
                    at,
                    at + len,
                    with.as_bytes(),
                );
                if let Some(new_len) = (self.text.len() - len).checked_add(with.len()) {
                    self.reserve_for_text_len(new_len);
                }
                self.text.replace_range(at..at + len, with);
                self.content_rev.bump_splice(prev_hash, new_hash, at, len, with.len(), self.text.len());
                self.mark_edited();
            }
            self.shift_display_transforms_for_restore((at, len, with.len()), &change.shifts, reverse);
        } else {
            let new_text = change.apply_to(&self.text, reverse, !self.secure);
            if !self.edited_tag.0 && new_text != self.text {
                self.mark_edited();
            }
            crate::wipe(&mut self.text);
            self.text = new_text;
            self.content_rev.bump();
            if change.shifts.is_empty()
                && (!self.concealed.is_empty() || !self.replacements.is_empty())
            {
                let shifts = change.hunk_shifts();
                self.shift_display_transforms_for_restore((0, 0, 0), &shifts, reverse);
            } else {
                self.shift_display_transforms_for_restore((0, 0, 0), &change.shifts, reverse);
            }
        }
        self.anchor = meta.anchor;
        self.focus = meta.focus;
        // Refill in place so undo/redo keeps the caret buffer's capacity.
        self.secondary.clear();
        self.secondary.extend(meta.secondary.iter().map(|&(a, f)| SecondaryCaret::new(a, f)));
        self.marks = meta.marks.clone();
        self.blocks.restore_sparse(meta.blocks.clone());
        self.soft_breaks = meta.soft_breaks.clone();
        self.typing = Typing::Inherited;
        self.cancel_composition();
        self.sync_invariants();
    }

    pub(crate) fn record_change_with_shifts(&mut self, before: Option<Snapshot>, kind: EditKind, shifts: &[TransformShift]) {
        let Some(before) = before.filter(|_| self.recording()) else {
            return;
        };
        if before.text.as_str() == self.text
            && before.marks == self.marks
            && before.blocks == *self.blocks
            && before.soft_breaks == self.soft_breaks
        {
            return;
        }
        let after = self.meta_now();
        let change = Change::from_diff(&before.text, &self.text, Meta::of(&before), after, shifts);
        let all_collapsed = before.anchor == before.focus && before.secondary.iter().all(|&(a, f)| a == f);
        let prior = self.prior(&before.text, all_collapsed);
        push_change(&mut self.history, self.rich, change, prior, kind, &self.text);
    }

    /// Capture only non-text document metadata for an edit that leaves `self.text` untouched (or
    /// moves the old `String` buffer out instead of cloning it).
    pub(crate) fn snapshot_meta(&self) -> Option<MetaSnapshot> {
        self.recording().then(|| MetaSnapshot {
            meta: self.meta_now(),
            len: self.text.len(),
            prior: self.prior(&self.text, self.all_carets_collapsed()),
        })
    }

    /// Record a discrete metadata-only undo step (`marks`, `blocks`, or `soft_breaks`) without
    /// cloning, comparing, diffing, or wiping `self.text`.
    pub(crate) fn record_meta_change(&mut self, before: Option<MetaSnapshot>) {
        let Some(b) = before.filter(|_| self.recording()) else {
            return;
        };
        debug_assert_eq!(self.text.len(), b.len, "record_meta_change requires untouched text");
        if b.meta.same_attrs(self) {
            return;
        }
        let change = Change {
            at: 0,
            removed: empty_wiped(),
            inserted: empty_wiped(),
            extra: Vec::new(),
            lens: [b.len, self.text.len()],
            before: b.meta,
            after: self.meta_now(),
            shifts: Vec::new(),
        };
        push_change(&mut self.history, self.rich, change, b.prior, EditKind::Other, &self.text);
    }

    /// Record an undo step by diffing an already-owned `old` text buffer against `self.text`
    /// without cloning `old` into a [`Snapshot`].
    pub(crate) fn record_diff_change(
        &mut self,
        before: Option<MetaSnapshot>,
        old: &str,
        kind: EditKind,
        shifts: &[TransformShift],
    ) {
        let Some(b) = before.filter(|_| self.recording()) else {
            return;
        };
        if old == self.text && b.meta.same_attrs(self) {
            return;
        }
        let change = Change::from_diff(old, &self.text, b.meta, self.meta_now(), shifts);
        push_change(&mut self.history, self.rich, change, b.prior, kind, &self.text);
    }

    /// Capture sorted, non-overlapping replacements `(a, b, ins)` in before-document byte
    /// coordinates as strictly disjoint, UTF-8-trimmed hunks without copying untouched gaps.
    pub(crate) fn ranged_multi<'a>(
        &self,
        ops: impl IntoIterator<Item = (usize, usize, &'a str)>,
    ) -> Option<RangedMulti> {
        if !self.recording() {
            return None;
        }
        let iter = ops.into_iter();
        let mut hunks = Vec::with_capacity(iter.size_hint().0);
        for (a, b, ins) in iter {
            hunks::push_trimmed_hunk(&mut hunks, a, &self.text[a..b], ins);
        }
        Some(RangedMulti {
            meta: self.meta_now(),
            hunks,
            len: self.text.len(),
            prior: self.prior(&self.text, self.all_carets_collapsed()),
        })
    }

    /// Record the disjoint-hunk undo step captured by [`Self::ranged_multi`].
    pub(crate) fn record_ranged_multi(
        &mut self,
        before: Option<RangedMulti>,
        kind: EditKind,
        raw_shifts: &[TransformShift],
    ) {
        let Some(r) = before.filter(|_| self.recording()) else {
            return;
        };
        if r.hunks.is_empty() && r.meta.same_attrs(self) {
            return;
        }
        let mut change = Change::from_hunks(
            r.hunks,
            [r.len, self.text.len()],
            r.meta,
            Meta::default(),
            Vec::new(),
        );
        if !change.extra.is_empty() && change.is_identity_against_after(&self.text) {
            change.clear_hunks();
        }
        let text_unchanged =
            change.extra.is_empty() && change.removed.is_empty() && change.inserted.is_empty();
        if text_unchanged && change.before.same_attrs(self) {
            return;
        }
        if !raw_shifts.is_empty() && !change.shifts_match_hunks(raw_shifts) {
            change.shifts = raw_shifts.to_vec();
        }
        change.after = self.meta_now();
        push_change(&mut self.history, self.rich, change, r.prior, kind, &self.text);
    }

    /// What an edit replacing text bytes `a..b` starts from, for its undo step: those bytes and
    /// what the document holds besides, not the whole text. Skips capturing `before` metadata
    /// when `kind` will coalesce into the open undo step.
    pub(crate) fn ranged(&self, a: usize, b: usize, kind: EditKind) -> Option<Ranged> {
        if !self.recording() {
            return None;
        }
        let collapsed = self.anchor == self.focus;
        let prior = self.prior(&self.text, collapsed);
        let join_in_place = will_join(self.history.run, kind)
            && collapsed
            && prior.joins
            && self.history.redo.is_empty()
            && self.history.undo.back().is_some_and(|c| c.after.matches_edit(self));
        Some(Ranged {
            meta: (!join_in_place).then(|| self.meta_now()),
            at: a,
            removed: RangedBytes::from_str(&self.text[a..b]),
            len: self.text.len(),
            prior,
        })
    }

    /// The undo step of an edit that replaced `before`'s bytes with `inserted`.
    pub(crate) fn record_ranged(&mut self, before: Option<Ranged>, inserted: &str, kind: EditKind) {
        self.record_ranged_with_shifts(before, inserted, kind, &[]);
    }

    /// Like [`record_ranged`](Self::record_ranged), carrying raw forward display-transform shifts.
    pub(crate) fn record_ranged_with_shifts(
        &mut self,
        before: Option<Ranged>,
        inserted: &str,
        kind: EditKind,
        raw_shifts: &[TransformShift],
    ) {
        let Some(r) = before.filter(|_| self.recording()) else {
            return;
        };
        let (p, removed_len, inserted_len) = diff(r.removed.as_str(), inserted);
        let (next_at, rem, ins) = (r.at + p, &r.removed[p..p + removed_len], &inserted[p..p + inserted_len]);
        let shifts = normalize_transform_shifts(raw_shifts, next_at, removed_len, inserted_len);
        let Some(before_meta) = r.meta else {
            // Fast coalescing path: `history.undo.back()` already holds `before` as its `after`.
            if r.removed.as_str() == inserted
                && self.history.undo.back().is_some_and(|c| c.after.same_attrs(self))
            {
                return;
            }
            let h = Arc::make_mut(&mut self.history);
            let record = step(&mut h.run, kind, self.rich && r.prior.empty);
            debug_assert_eq!(record, Record::Join);
            let Some(last) = h.undo.back_mut() else {
                return;
            };
            let old = last.bytes();
            let pure_delta = if last.extra.is_empty() && shifts.is_empty() && last.shifts.is_empty() && rem.is_empty()
                && next_at == last.at + last.inserted.len()
            {
                append_wiped(&mut last.inserted, ins);
                last.lens[1] = self.text.len();
                Some(ins.len())
            } else if last.extra.is_empty() && shifts.is_empty() && last.shifts.is_empty() && ins.is_empty()
                && last.inserted.is_empty() && next_at == last.at
            {
                append_wiped(&mut last.removed, rem);
                last.lens[1] = self.text.len();
                Some(rem.len())
            } else {
                let text = &self.text;
                let (at, removed, gone) = (r.at, r.removed.as_str(), inserted.len());
                let mid = |s: usize, e: usize| {
                    let mut out = String::with_capacity(e - s);
                    out.push_str(&text[s.min(at)..e.min(at)]);
                    out.push_str(&removed[s.clamp(at, at + removed.len()) - at..e.clamp(at, at + removed.len()) - at]);
                    let (s, e) = (s.max(at + removed.len()), e.max(at + removed.len()));
                    out.push_str(&text[s - removed.len() + gone..e - removed.len() + gone]);
                    out
                };
                last.join_parts(next_at, rem, ins, self.text.len(), &shifts, mid);
                None
            };
            let attrs_changed = last.after.update_from(
                self.anchor, self.focus, &self.secondary, &self.marks, &self.blocks, &self.soft_breaks,
            );
            match (pure_delta, attrs_changed) {
                (Some(delta), false) => h.add_bytes(delta),
                _ => { let new = last.bytes(); h.sub_bytes(old); h.add_bytes(new); }
            }
            h.trim();
            return;
        };
        if r.removed.as_str() == inserted && before_meta.same_attrs(self) {
            return;
        }
        let change = Change {
            at: next_at,
            removed: shared(rem),
            inserted: shared(ins),
            extra: Vec::new(),
            lens: [r.len, self.text.len()],
            before: before_meta,
            after: self.meta_now(),
            shifts,
        };
        push_change(&mut self.history, self.rich, change, r.prior, kind, &self.text);
    }

    pub(crate) fn meta_now(&self) -> Meta {
        Meta {
            anchor: self.anchor,
            focus: self.focus,
            secondary: SharedSlice::from_vec(self.secondary_pairs()),
            marks: self.marks.clone(),
            blocks: self.blocks.snapshot_sparse(),
            soft_breaks: self.soft_breaks.clone(),
        }
    }

    /// What the history says of the document `text` an edit starts from, before it records.
    pub(crate) fn prior(&self, text: &str, collapsed: bool) -> Prior {
        let h = &self.history;
        Prior {
            // Public model text may have been replaced by the app: a history that doesn't lead
            // to the document this edit started from is dropped.
            leads: match (h.redo.last(), h.undo.back()) {
                (Some(c), _) => c.leads_to(text, false),
                (None, Some(c)) => c.leads_to(text, true),
                (None, None) => true,
            },
            joins: h.undo.back().is_some_and(|c| c.leads_to(text, true)),
            empty: text.is_empty(),
            collapsed,
        }
    }

    /// Run `f`, whose edits become one undo step: one undo reverts all of them and one redo
    /// restores them, with the selection from before the first and after the last. Groups
    /// nest and flatten into the outermost. A group that changes nothing records no step, and
    /// `undo` and `redo` do nothing inside one. Typing after the group starts a new step.
    ///
    /// Picking a mention is one step, trailing space included:
    ///
    /// ```
    /// # use rune_edit::TextEdit;
    /// let mut e = TextEdit::default();
    /// e.insert("hi @ag");
    /// e.undo_group(|e| {
    ///     e.replace_with_pill(3..6, "agent:1", "@agent");
    ///     e.insert(" ");
    /// });
    /// assert_eq!(e.text, "hi @agent ");
    /// e.undo();
    /// assert_eq!(e.text, "hi @ag");
    /// ```
    pub fn undo_group<R>(&mut self, f: impl FnOnce(&mut TextEdit) -> R) -> R {
        if self.group.is_open() {
            return f(self);
        }
        self.sync_invariants();
        self.break_history_group();
        self.group = self.group_from_here();
        struct Reset<'a>(&'a mut TextEdit);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.group = Group::Closed;
            }
        }
        let g = Reset(self);
        let r = f(g.0);
        let (before, shifts) = match std::mem::take(&mut g.0.group) {
            Group::Open(baseline, ops) => (Some(baseline), ops),
            Group::Closed | Group::Unrecorded => (None, Vec::new()),
        };
        drop(g);
        self.sync_invariants();
        self.break_history_group();
        self.record_change_with_shifts(before, EditKind::Other, &shifts);
        r
    }

    /// Undo one typing group or discrete edit. Active IME composition is cancelled first.
    pub fn undo(&mut self) {
        if !self.recording() { return; }
        self.break_history_group();
        if self.preedit().is_some() { self.cancel_composition(); return; }
        let h = Arc::make_mut(&mut self.history);
        let Some(change) = h.undo.pop_back() else { return };
        // Public model text may have been replaced by the app. Never restore stale history.
        if !change.leads_to(&self.text, true) { let prev = h.group_id; *h = History::default(); h.group_id = prev; return; }
        self.restore(&change, true);
        Arc::make_mut(&mut self.history).redo.push(change);
    }

    pub fn redo(&mut self) {
        if !self.recording() { return; }
        self.break_history_group();
        if self.preedit().is_some() { self.cancel_composition(); return; }
        let h = Arc::make_mut(&mut self.history);
        let Some(change) = h.redo.pop() else { return };
        if !change.leads_to(&self.text, false) { let prev = h.group_id; *h = History::default(); h.group_id = prev; return; }
        self.restore(&change, false);
        Arc::make_mut(&mut self.history).undo.push_back(change);
    }

    /// Maximum number of undo steps this edit's history retains.
    pub const fn history_capacity(&self) -> usize {
        Self::MAX_HISTORY_STEPS
    }

    /// How many steps undo and redo hold. A change says the history moved, for an app that
    /// stores it ([`TextEdit::history_json`]) only when it has.
    pub fn history_len(&self) -> (usize, usize) {
        (self.history.undo.len(), self.history.redo.len())
    }

    /// Monotonic ID of the most recently pushed undo step (`0` when no step has been pushed).
    ///
    /// Advances by `1` whenever an edit opens a new undo step, stays unchanged when an edit
    /// coalesces into the open step, and keeps advancing after [`Self::MAX_HISTORY_STEPS`] or
    /// byte-limit trimming keeps [`Self::history_len`] flat. Resets to `0` on
    /// [`Self::clear_history`].
    pub fn history_group_id(&self) -> u64 {
        self.history.group_id
    }
}

#[cfg(test)]
#[path = "edit_tests.rs"]
mod edit_tests;
