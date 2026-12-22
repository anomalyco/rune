//! In-place text shaping (`TextEdit::amend_text`): rewrite `self.text` after an edit without
//! discarding undo history, breaking a typing run, cancelling an active IME composition, or
//! losing caret/selection and mark positions.

use super::*;
use crate::display_map::{TransformShift, push_transform_shift};
use crate::history::{Change, Run, diff, push_change, shared};

/// Maps byte offset `pos` in `old` across the differing span `pre..pre + old_mid` ->
/// `pre..pre + new_mid` in `new`: unchanged at or before `pre`, shifted by `new_mid - old_mid` at
/// or after `pre + old_mid`, and at the same character count from `pre` strictly inside the span.
fn map_offset(old: &str, new: &str, pre: usize, old_mid: usize, new_mid: usize, pos: usize) -> usize {
    let pos = old.floor_char_boundary(pos);
    let old_end = pre + old_mid;
    if pos <= pre {
        pos
    } else if pos >= old_end {
        pos - old_mid + new_mid
    } else {
        let chars = old[pre..pos].chars().count();
        let slice = &new[pre..pre + new_mid];
        slice.char_indices().nth(chars).map_or(pre + new_mid, |(i, _)| pre + i)
    }
}

const MAX_DRAG_AMEND_STEPS: usize = 16;

#[cfg(test)]
std::thread_local! {
    static MATCHES_LIVE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
fn count_matches_live<R>(f: impl FnOnce() -> R) -> (R, usize) {
    MATCHES_LIVE_CALLS.with(|calls| calls.set(0));
    let out = f();
    (out, MATCHES_LIVE_CALLS.with(std::cell::Cell::get))
}

/// How an `AmendStep` maps a byte offset strictly inside `(pre, pre + old_mid)` to match
/// `map_offset` without retaining plaintext.
#[derive(Clone)]
enum AmendSpan {
    /// Both replaced slices are ASCII (or the edit is a pure insertion/deletion on a non-secure
    /// field), so character offsets equal relative byte offsets without heap allocation.
    Ascii,
    /// Per-character UTF-8 byte lengths (`1..=4`) for the old and new replaced slices when at
    /// least one side is non-ASCII. Never stores character bytes.
    Utf8 { old: Vec<u8>, new: Vec<u8> },
    /// Secure field: stores no per-character lengths and fails closed (`None`) for offsets
    /// strictly inside `(pre, pre + old_mid)`.
    Opaque,
}

#[derive(Clone)]
struct AmendStep {
    base_rev: u64,
    pre: usize,
    old_mid: usize,
    new_mid: usize,
    span: AmendSpan,
}

impl AmendStep {
    fn new(
        base_rev: u64,
        old: &str,
        new: &str,
        pre: usize,
        old_mid: usize,
        new_mid: usize,
        secure: bool,
    ) -> Self {
        let span = if secure {
            AmendSpan::Opaque
        } else if old_mid == 0 || new_mid == 0 {
            AmendSpan::Ascii
        } else {
            let old_slice = &old[pre..pre + old_mid];
            let new_slice = &new[pre..pre + new_mid];
            if old_slice.is_ascii() && new_slice.is_ascii() {
                AmendSpan::Ascii
            } else {
                AmendSpan::Utf8 {
                    old: old_slice.chars().map(|c| c.len_utf8() as u8).collect(),
                    new: new_slice.chars().map(|c| c.len_utf8() as u8).collect(),
                }
            }
        };
        Self { base_rev, pre, old_mid, new_mid, span }
    }

    fn map_pos(&self, pos: usize) -> Option<usize> {
        if pos <= self.pre {
            return Some(pos);
        }
        if pos >= self.pre + self.old_mid {
            return Some((pos - self.old_mid).saturating_add(self.new_mid));
        }
        let rel = pos - self.pre;
        match &self.span {
            AmendSpan::Ascii => Some(self.pre + rel.min(self.new_mid)),
            AmendSpan::Utf8 { old, new } => {
                let mut byte = 0usize;
                let mut chars = 0usize;
                for &len in old {
                    let next = byte + usize::from(len);
                    if next > rel {
                        break;
                    }
                    byte = next;
                    chars += 1;
                }
                let out: usize = new.iter().take(chars).map(|&len| usize::from(len)).sum();
                Some(self.pre + out)
            }
            AmendSpan::Opaque => None,
        }
    }
}

#[derive(Clone)]
struct DragAnchor {
    id: u64,
    origin: (usize, usize),
    additive_base: Option<Vec<SavedCaret>>,
    rev: u64,
    text_len: usize,
    /// Non-secure FxHash of `text`; always `None` when `secure` so plaintext fingerprints are
    /// never retained on secret fields.
    text_hash: Option<u64>,
    /// Incremental spans for uncommitted `amend_text` calls; stores byte lengths (and, on
    /// non-secure non-ASCII replacements, per-character UTF-8 byte lengths) — never plaintext.
    steps: Vec<AmendStep>,
    steps_overflow: bool,
}

impl DragAnchor {
    #[inline]
    fn text_hash(text: &str, secure: bool) -> Option<u64> {
        (!secure).then(|| secure::fx_hash_bytes(text.as_bytes()))
    }

    #[inline]
    fn matches_live(&self, text: &str, secure: bool, rev: u64) -> bool {
        #[cfg(test)]
        MATCHES_LIVE_CALLS.with(|calls| calls.set(calls.get() + 1));
        self.rev == rev
            && self.text_len == text.len()
            && if secure {
                self.text_hash.is_none()
            } else {
                self.text_hash == Some(secure::fx_hash_bytes(text.as_bytes()))
            }
    }

    fn remap(
        &mut self,
        old: &str,
        new: &str,
        pre: usize,
        old_mid: usize,
        new_mid: usize,
        secure: bool,
        rev: u64,
        next_hash: Option<u64>,
    ) {
        self.origin.0 = map_offset(old, new, pre, old_mid, new_mid, self.origin.0);
        self.origin.1 = map_offset(old, new, pre, old_mid, new_mid, self.origin.1);
        if let Some(base) = &mut self.additive_base {
            for c in base {
                c.anchor = map_offset(old, new, pre, old_mid, new_mid, c.anchor);
                c.focus = map_offset(old, new, pre, old_mid, new_mid, c.focus);
                c.column = Column::Free;
                c.affinity = Affinity::Downstream;
            }
        }
        if !self.steps_overflow {
            if rev == self.rev || self.steps.len() >= MAX_DRAG_AMEND_STEPS {
                self.steps.clear();
                self.steps_overflow = true;
            } else {
                self.steps.push(AmendStep::new(self.rev, old, new, pre, old_mid, new_mid, secure));
            }
        }
        self.rev = rev;
        self.text_len = new.len();
        self.text_hash = if secure { None } else { next_hash.or_else(|| Self::text_hash(new, false)) };
    }
}

/// Optional boxed active drag anchor kept inline as one pointer on [`TextEdit`].
/// Preserved across [`Clone`] for functional `edit.clone()` + `amend_text` updates and excluded
/// from logical equality, hashing, and view snapshots.
#[derive(Clone, Default)]
pub(crate) struct DragAnchorSlot(Option<Box<DragAnchor>>);

impl DragAnchorSlot {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }
}

impl PartialEq for DragAnchorSlot {
    #[inline]
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for DragAnchorSlot {}

impl TextEdit {
    /// Replace `self.text` as part of the edit just made, for shaping or filtering user input
    /// inside `on_input_change` (such as locale-aware upper-casing or stripping disallowed
    /// characters). No-op when `text == self.text`.
    ///
    /// Unlike [`Self::replace_text`], this keeps undo history, active IME composition, and the
    /// pristine state:
    /// - **Undo.** When the newest undo step leads to the current text and nothing has been undone
    ///   since, that step is rebuilt from where it started straight to `text`, keeping any open
    ///   typing run alive so the next keystroke still coalesces. If `text` equals the document
    ///   before that step (for instance, a filter refusing a keystroke), the step is removed and
    ///   the run closes. Otherwise the amend is recorded as its own undo step.
    /// - **Carets and marks.** Primary and secondary carets and inline marks are remapped across
    ///   the differing span: unchanged before it, shifted by the byte-length delta after it, and
    ///   kept at the same character offset from its start inside it (so expansions such as Turkish
    ///   `i` → `İ` keep the caret after the same character).
    /// - **Secure fields.** Wipes the old buffer and records no undo history.
    ///
    /// ```
    /// # use rune_edit::{Key, KeyEvent, Mods, TextEdit};
    /// let mut e = TextEdit::new("");
    /// for s in ["a", "b", "c"] {
    ///     e.key(&KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }, None);
    ///     let up = e.text.to_uppercase();
    ///     e.amend_text(up);
    /// }
    /// assert_eq!((e.text.as_str(), e.focus, e.history_len()), ("ABC", 3, (1, 0)));
    /// e.undo();
    /// assert_eq!(e.text, "");
    /// ```
    #[inline]
    pub fn amend_text(&mut self, text: impl Into<String>) {
        self.amend_text_inner(text.into());
    }

    fn amend_text_inner(&mut self, mut next: String) {
        let unchanged = next == self.text;
        if (self.secure || unchanged)
            && self
                .drag_anchor
                .0
                .as_deref()
                .is_some_and(|g| !g.matches_live(&self.text, self.secure, self.content_rev.get()))
        {
            self.drag_anchor.clear();
        }
        if unchanged {
            if self.secure {
                wipe(&mut next);
            }
            return;
        }
        self.sync_invariants();
        let (pre, old_mid, new_mid) = diff(&self.text, &next);
        let old_end = pre + old_mid;

        if self.secure {
            self.anchor = map_offset(&self.text, &next, pre, old_mid, new_mid, self.anchor);
            self.focus = map_offset(&self.text, &next, pre, old_mid, new_mid, self.focus);
            let mut old = std::mem::replace(&mut self.text, next);
            self.content_rev.bump();
            if let Some(g) = self.drag_anchor.0.as_deref_mut() {
                g.remap(&old, &self.text, pre, old_mid, new_mid, true, self.content_rev.get(), None);
            }
            wipe(&mut old);
            self.column = Column::Free;
            self.affinity = Affinity::Downstream;
            self.sync_invariants();
            return;
        }

        let verified_hashes = if let Some((rev, text_len, text_hash)) =
            self.drag_anchor.0.as_deref().map(|g| (g.rev, g.text_len, g.text_hash))
        {
            let pair = if rev == self.content_rev.get() && text_len == self.text.len() {
                text_hash.and_then(|expected_old| {
                    let (old_hash, new_hash) = replace::fx_hash_splice_pair(
                        self.text.as_bytes(),
                        pre,
                        old_end,
                        &next.as_bytes()[pre..pre + new_mid],
                    );
                    (old_hash == expected_old).then_some((old_hash, new_hash))
                })
            } else {
                None
            };
            if pair.is_none() {
                self.drag_anchor.clear();
            }
            pair
        } else {
            None
        };

        let all_collapsed =
            self.anchor == self.focus && self.secondary.iter().all(|c| c.anchor == c.focus);
        let recorded = self.recording().then(|| (self.meta_now(), self.prior(&self.text, all_collapsed)));

        let old = std::mem::replace(&mut self.text, next);
        if let Some((old_hash, new_hash)) = verified_hashes {
            self.content_rev.bump_amend(old_hash, new_hash, pre, old_mid, new_mid, self.text.len());
        } else {
            self.content_rev.bump();
        }

        // Remap primary and secondary carets.
        self.anchor = map_offset(&old, &self.text, pre, old_mid, new_mid, self.anchor);
        self.focus = map_offset(&old, &self.text, pre, old_mid, new_mid, self.focus);
        for c in &mut self.secondary {
            c.anchor = map_offset(&old, &self.text, pre, old_mid, new_mid, c.anchor);
            c.focus = map_offset(&old, &self.text, pre, old_mid, new_mid, c.focus);
            c.column = Column::Free;
            c.affinity = Affinity::Downstream;
        }
        if let Some(g) = self.drag_anchor.0.as_deref_mut() {
            g.remap(
                &old,
                &self.text,
                pre,
                old_mid,
                new_mid,
                false,
                self.content_rev.get(),
                verified_hashes.map(|(_, new_hash)| new_hash),
            );
        }

        // Remap inline marks; drop any pill whose own bytes were modified.
        if !self.marks.is_empty()
            && !self
                .marks
                .iter()
                .all(|m| m.end <= pre || (old_mid == new_mid && m.start >= old_end))
        {
            let mut updated = Vec::with_capacity(self.marks.len());
            for m in self.marks.iter() {
                if m.end <= pre {
                    updated.push(m.clone());
                } else if m.start >= old_end {
                    updated.push(MarkRange {
                        start: m.start - old_mid + new_mid,
                        end: m.end - old_mid + new_mid,
                        mark: m.mark.clone(),
                    });
                } else if m.mark.is_pill() {
                    // Bytes inside the pill changed: leave its text as plain text.
                } else {
                    let start = map_offset(&old, &self.text, pre, old_mid, new_mid, m.start);
                    let end = map_offset(&old, &self.text, pre, old_mid, new_mid, m.end);
                    if start < end {
                        updated.push(MarkRange { start, end, mark: m.mark.clone() });
                    }
                }
            }
            self.marks.replace_if_changed(updated);
        }

        // Splice per-line blocks and soft breaks when the amended span adds or removes newlines.
        let removed_lines = count_newlines(&old.as_bytes()[pre..old_end]);
        let added_lines = count_newlines(&self.text.as_bytes()[pre..pre + new_mid]);
        if removed_lines > 0 || added_lines > 0 {
            if !self.blocks.is_empty() || !self.soft_breaks.is_empty() {
                let line_a = count_newlines(&old.as_bytes()[..pre]);
                let line_b = line_a + removed_lines;
                let line_a_start = old[..pre].rfind('\n').map_or(0, |i| i + 1);
                let line_b_start = old[..old_end].rfind('\n').map_or(0, |i| i + 1);
                let takes_line_b = line_a < line_b
                    && pre == line_a_start
                    && old_end == line_b_start
                    && old.as_bytes().get(line_a_start) == Some(&b'\n');
                let merged_block = if takes_line_b {
                    self.blocks.get(line_b)
                } else {
                    self.blocks.get(line_a)
                };
                let next_line_blk = match merged_block {
                    Block::Code => Block::Code,
                    _ => Block::Paragraph,
                };
                self.blocks.splice_lines(line_a, line_b, merged_block, added_lines, next_line_blk);
                if !self.soft_breaks.is_empty() {
                    let merged_soft = if takes_line_b {
                        self.soft_breaks.binary_search(&(line_b as u32)).is_ok() && line_a > 0
                    } else {
                        self.soft_breaks.binary_search(&(line_a as u32)).is_ok()
                    };
                    let mut next_soft = Vec::with_capacity(self.soft_breaks.len());
                    for &sb in &self.soft_breaks {
                        let idx = sb as usize;
                        if idx < line_a {
                            next_soft.push(sb);
                        } else if idx > line_b {
                            let shifted = idx - removed_lines + added_lines;
                            if shifted > 0 {
                                next_soft.push(shifted as u32);
                            }
                        }
                    }
                    if merged_soft && line_a > 0 {
                        next_soft.push(line_a as u32);
                    }
                    self.soft_breaks.replace_if_changed(next_soft);
                }
            } else {
                self.blocks.invalidate_cache();
            }
        }

        self.shift_display_transforms_for_replace(pre, old_end, new_mid);
        self.record_group_shift(pre, old_mid, new_mid);
        self.column = Column::Free;
        self.affinity = Affinity::Downstream;
        self.sync_invariants();

        if let Some((before_meta, prior)) = recorded {
            let after_meta = self.meta_now();
            let amend = Change {
                at: pre,
                removed: shared(&old[pre..old_end]),
                inserted: shared(&self.text[pre..pre + new_mid]),
                extra: Vec::new(),
                lens: [old.len(), self.text.len()],
                before: before_meta,
                after: after_meta,
                shifts: Vec::new(),
            };
            if self.history.redo.is_empty()
                && self.history.undo.back().is_some_and(|last| last.leads_to(&old, true))
            {
                let h = Arc::make_mut(&mut self.history);
                if let Some(last) = h.undo.back_mut() {
                    let old_bytes = last.bytes();
                    if last.shifts.is_empty()
                        && (!last.extra.is_empty()
                            || last.is_disjoint_from(amend.at, amend.removed.len()))
                    {
                        for shift in last.hunk_shifts() {
                            push_transform_shift(&mut last.shifts, shift);
                        }
                    }
                    last.join_with(amend, |s, e| &old[s..e]);
                    if !last.extra.is_empty() && last.is_identity_against_after(&self.text) {
                        last.clear_hunks();
                    }
                    let unchanged = last.removed.is_empty()
                        && last.inserted.is_empty()
                        && last.extra.is_empty()
                        && last.before.marks == last.after.marks
                        && last.before.blocks == last.after.blocks
                        && last.before.soft_breaks == last.after.soft_breaks;
                    let new_bytes = if unchanged { 0 } else { last.bytes() };
                    h.sub_bytes(old_bytes);
                    if unchanged {
                        h.undo.pop_back();
                        h.run = Run::Closed;
                    } else {
                        h.add_bytes(new_bytes);
                        h.trim();
                    }
                }
            } else {
                push_change(
                    &mut self.history,
                    self.rich,
                    amend,
                    prior,
                    EditKind::Other,
                    &self.text,
                );
            }
        }
    }
}

impl TextEdit {
    /// Replace the whole draft as a single discrete undoable step (for example recalling a
    /// previous prompt with `Up`/`Down`), preserving prior undo history so
    /// [`Self::undo`] / [`Self::redo`] restores the pre-recall draft and its selection.
    ///
    /// Unlike [`Self::replace_text`], this keeps undo history (closing any open typing run so the
    /// replacement does not coalesce with preceding or following keystrokes, and participating in
    /// any open [`Self::undo_group`]). Unlike [`Self::amend_text`], this pushes its own undo step
    /// instead of folding into the previous edit, cancels any active IME composition, clears
    /// inline marks, soft breaks, and extra carets, resets blocks to plain paragraphs, and moves
    /// the caret to the end of `text`. Programmatic replacement is not truncated by
    /// [`Self::input_budget`] or `El::max_len`.
    ///
    /// When `text` already equals `self.text` and the document has no inline marks, soft breaks,
    /// or non-paragraph blocks, no undo step is added and the redo stack stays intact (active
    /// composition is still cancelled, any open typing run closes, and the caret moves to the
    /// end). On [`secure`](Self::secure) fields this delegates to [`Self::replace_text`], wiping
    /// the old buffer and recording no history.
    ///
    /// ```
    /// # use rune_edit::{Key, KeyEvent, Mods, TextEdit};
    /// let mut e = TextEdit::new("");
    /// for s in ["h", "i"] {
    ///     e.key(&KeyEvent { key: Key::Text(s.into()), mods: Mods::default() }, None);
    /// }
    /// e.replace_text_recorded("previous command");
    /// assert_eq!(e.text, "previous command");
    /// e.undo();
    /// assert_eq!(e.text, "hi");
    /// e.redo();
    /// assert_eq!(e.text, "previous command");
    /// ```
    #[inline]
    pub fn replace_text_recorded(&mut self, text: impl Into<String>) {
        self.replace_text_recorded_inner(text.into());
    }

    /// Records the active pointer-drag anchor and optional additive caret baseline so
    /// [`Self::amend_text`] remaps them alongside the model's carets.
    #[doc(hidden)]
    pub fn set_drag_anchor(
        &mut self,
        id: u64,
        origin: (usize, usize),
        additive_base: Option<Vec<SavedCaret>>,
    ) {
        if id == 0 {
            self.drag_anchor.clear();
            return;
        }
        self.drag_anchor.0 = Some(Box::new(DragAnchor {
            id,
            origin,
            additive_base: if self.secure { None } else { additive_base },
            rev: self.content_rev.get(),
            text_len: self.text.len(),
            text_hash: DragAnchor::text_hash(&self.text, self.secure),
            steps: Vec::new(),
            steps_overflow: false,
        }));
    }

    /// Clears any active pointer-drag anchor recorded on this model.
    #[doc(hidden)]
    pub fn clear_drag_anchor(&mut self) {
        self.drag_anchor.clear();
    }

    /// Returns `true` when this model holds a live drag anchor matching `id` and the current
    /// document text, revision, and security mode; clears any stale anchor and returns `false`
    /// otherwise.
    #[doc(hidden)]
    pub fn has_drag_anchor(&mut self, id: u64) -> bool {
        let valid = id != 0
            && self.drag_anchor.0.as_deref().is_some_and(|g| {
                g.id == id && g.matches_live(&self.text, self.secure, self.content_rev.get())
            });
        if !valid {
            self.drag_anchor.clear();
        }
        valid
    }

    fn take_live_drag_anchor(&mut self, id: u64) -> Option<Box<DragAnchor>> {
        let g = self.drag_anchor.0.take()?;
        if id != 0 && g.id == id && g.matches_live(&self.text, self.secure, self.content_rev.get())
        {
            Some(g)
        } else {
            None
        }
    }

    fn apply_drag_anchor(
        &mut self,
        g: &DragAnchor,
        at: (usize, usize),
        affinity: Affinity,
        node_is_secure: bool,
    ) {
        let (anchor, focus) = if at.0 < g.origin.0 {
            (g.origin.1, at.0)
        } else {
            (g.origin.0, at.1.max(g.origin.1))
        };
        if !node_is_secure
            && !self.secure
            && let Some(base) = g.additive_base.as_deref()
        {
            self.set_primary_with_saved_carets(anchor, focus, affinity, base);
        } else {
            self.set_selection(anchor, focus);
        }
    }

    /// Extends the selection from the active drag anchor matching `id` to unit range `at`,
    /// restoring any additive caret baseline without cloning it.
    #[doc(hidden)]
    pub fn extend_drag_anchor(
        &mut self,
        id: u64,
        at: (usize, usize),
        affinity: Affinity,
        node_is_secure: bool,
    ) {
        let Some(g) = self.take_live_drag_anchor(id) else {
            return;
        };
        self.apply_drag_anchor(&g, at, affinity, node_is_secure);
        self.drag_anchor.0 = Some(g);
    }

    /// Validates the active drag anchor matching `id` once, drops caught-up amend steps when
    /// `drawn_rev` matches, resolves the target unit range and affinity against an immutable
    /// borrow of `self`, and extends the selection when `resolve` returns `Some`.
    ///
    /// Keeps the anchor and returns `true` for a valid gesture (including when `resolve` returns
    /// `None`); clears any stale anchor and returns `false` otherwise.
    #[doc(hidden)]
    pub fn step_drag_anchor(
        &mut self,
        id: u64,
        drawn_rev: u64,
        node_is_secure: bool,
        resolve: impl FnOnce(&Self) -> Option<((usize, usize), Affinity)>,
    ) -> bool {
        let Some(mut g) = self.take_live_drag_anchor(id) else {
            return false;
        };
        if g.rev == drawn_rev {
            g.steps.clear();
            g.steps_overflow = false;
        }
        if let Some((at, affinity)) = resolve(self) {
            self.apply_drag_anchor(&g, at, affinity, node_is_secure);
        }
        self.drag_anchor.0 = Some(g);
        true
    }

    /// Drops recorded amend steps once the committed view snapshot catches up to `drawn_rev`.
    #[doc(hidden)]
    pub fn prune_drag_amend_steps(&mut self, id: u64, drawn_rev: u64) {
        if id != 0
            && let Some(g) = self.drag_anchor.0.as_deref_mut()
            && g.id == id
            && g.rev == drawn_rev
            && g.matches_live(&self.text, self.secure, self.content_rev.get())
        {
            g.steps.clear();
            g.steps_overflow = false;
        }
    }

    /// Maps a byte range `(a, b)` recorded at `drawn_rev` onto `self.text` by folding the active
    /// drag anchor's incremental `amend_text` spans. Returns `None` when the anchor is missing or
    /// mismatched, the step buffer overflowed, `drawn_rev` is not recorded, or an offset falls
    /// strictly inside a replaced span on a secure field.
    #[doc(hidden)]
    pub fn map_amend_range_from(
        &self,
        id: u64,
        drawn_rev: u64,
        (a, b): (usize, usize),
    ) -> Option<(usize, usize)> {
        let g = self.drag_anchor.0.as_deref()?;
        if id == 0 || g.id != id || !g.matches_live(&self.text, self.secure, self.content_rev.get())
        {
            return None;
        }
        let clamp = |pos: usize| self.text.floor_char_boundary(pos.min(self.text.len()));
        if drawn_rev == g.rev {
            return Some((clamp(a), clamp(b)));
        }
        if g.steps_overflow {
            return None;
        }
        let start = g.steps.iter().position(|step| step.base_rev == drawn_rev)?;
        let map = |pos: usize| {
            let mapped = g.steps[start..].iter().try_fold(pos, |p, step| step.map_pos(p))?;
            Some(clamp(mapped))
        };
        Some((map(a)?, map(b)?))
    }

    fn replace_text_recorded_inner(&mut self, next: String) {
        if self.secure {
            self.replace_text(next);
            return;
        }
        self.clear_drag_anchor();
        self.sync_invariants();
        self.break_history_group();
        let already_plain =
            self.marks.is_empty() && self.soft_breaks.is_empty() && self.blocks.is_empty();
        if next == self.text && already_plain {
            self.anchor = self.text.len();
            self.focus = self.anchor;
            self.secondary.clear();
            self.typing = Typing::Inherited;
            self.column = Column::Free;
            self.affinity = Affinity::Downstream;
            self.cancel_composition();
            return;
        }
        let before = self.snapshot_meta();
        let old_len = self.text.len();
        let new_len = next.len();
        let old = Wiped(std::mem::replace(&mut self.text, next));
        self.content_rev.bump();
        self.anchor = new_len;
        self.focus = new_len;
        self.secondary.clear();
        self.marks.clear();
        self.blocks.clear();
        self.soft_breaks.clear();
        self.shift_display_transforms_for_replace(0, old_len, new_len);
        self.record_group_shift(0, old_len, new_len);
        self.typing = Typing::Inherited;
        self.column = Column::Free;
        self.affinity = Affinity::Downstream;
        self.cancel_composition();
        self.sync_invariants();
        self.mark_edited();
        let shift = [TransformShift { at: 0, del: old_len, ins: new_len }];
        let shifts = if old_len == 0 && new_len == 0 { &[][..] } else { &shift[..] };
        self.record_diff_change(before, old.as_str(), EditKind::Other, shifts);
    }
}

#[cfg(test)]
#[path = "amend_tests.rs"]
mod tests;
