//! Undo and redo for a [`TextEdit`]: each step the text it changed and the selection, marks and
//! blocks either side ([`Change`]), typing runs coalesced as Chromium's editor does ([`Run`],
//! [`step`]), undo groups, and a history bounded in steps and bytes that always keeps its newest
//! step, however large (a paste of a whole file can always be undone).

use std::collections::{HashSet, VecDeque};
use std::sync::OnceLock;

use rune_core::wipe::wipe_bytes;

use super::*;
use crate::display_map::{TransformShift, join_transform_shifts, normalize_transform_shifts};

mod edit;

pub(super) const HISTORY_STEPS: usize = 128;
pub(super) const HISTORY_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Snapshot {
    pub(super) text: Arc<Wiped>,
    anchor: usize,
    focus: usize,
    secondary: SharedSlice<(usize, usize)>,
    pub(super) marks: SharedSlice<MarkRange>,
    pub(super) blocks: SparseBlocks,
    pub(super) soft_breaks: SharedSlice<u32>,
}

#[cfg(feature = "json")]
impl Snapshot {
    pub(super) fn from_text_and_meta(text: Arc<Wiped>, meta: Meta) -> Self {
        Self {
            text,
            anchor: meta.anchor,
            focus: meta.focus,
            secondary: meta.secondary,
            marks: meta.marks,
            blocks: meta.blocks,
            soft_breaks: meta.soft_breaks,
        }
    }
}

/// Whether a [`TextEdit::undo_group`] is open, and what its one step undoes to. Never cloned
/// or compared, so cloning or comparing a [`TextEdit`] mid-group stays clean.
#[derive(Default)]
pub(super) enum Group {
    #[default]
    Closed,
    /// Open on a field that records: the document as the group began and its raw text shifts.
    Open(Snapshot, Vec<TransformShift>),
    /// Open on a secure field, which records nothing.
    Unrecorded,
}

impl Group {
    pub(super) fn is_open(&self) -> bool { !matches!(self, Group::Closed) }
}
impl Clone for Group {
    fn clone(&self) -> Self { Group::Closed }
}
impl PartialEq for Group {
    fn eq(&self, _: &Self) -> bool { true }
}

/// Non-content-derived edit state. Never retain a fingerprint of a secret.
#[derive(Clone, Copy, Default)]
pub(super) struct EditedTag(pub(super) bool);

impl PartialEq for EditedTag {
    fn eq(&self, _: &Self) -> bool { true }
}

const RANGED_INLINE_CAP: usize = 16;

/// Removed byte slice captured by [`TextEdit::ranged`]: stores up to 16 UTF-8 bytes inline
/// (zero heap allocations for single-char edits and backspaces) and volatile-zeroizes on drop.
pub(super) enum RangedBytes {
    Inline { len: u8, buf: [u8; RANGED_INLINE_CAP] },
    Heap(Wiped),
}

impl RangedBytes {
    #[inline]
    pub(super) fn from_str(s: &str) -> Self {
        if s.len() <= RANGED_INLINE_CAP {
            let mut buf = [0u8; RANGED_INLINE_CAP];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            Self::Inline { len: s.len() as u8, buf }
        } else {
            Self::Heap(Wiped(s.to_owned()))
        }
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        match self {
            Self::Inline { len, buf } => {
                std::str::from_utf8(&buf[..usize::from(*len)]).expect("RangedBytes holds valid UTF-8")
            }
            Self::Heap(w) => w.as_str(),
        }
    }
}

impl std::ops::Deref for RangedBytes {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl Drop for RangedBytes {
    fn drop(&mut self) {
        if let Self::Inline { len, buf } = self {
            wipe_bytes(buf);
            *len = 0;
        }
    }
}

/// What an edit that replaces some bytes starts from (`TextEdit::ranged`): those bytes, where
/// they were, the text's length and metadata (`None` when joining `history.undo.back()` in place),
/// and what the history said of it.
pub(super) struct Ranged {
    meta: Option<Meta>,
    at: usize,
    removed: RangedBytes,
    len: usize,
    prior: Prior,
}

/// What the history says of the document an edit starts from: whether it leads there (else it's
/// dropped), whether its newest step ends there (so typing may join it), whether that document
/// is empty, and whether its selection was a caret.
#[derive(Clone, Copy)]
pub(super) struct Prior {
    leads: bool,
    joins: bool,
    empty: bool,
    collapsed: bool,
}

/// What a document holds besides its text, either side of a [`Change`]. Slices are shared via
/// immutable [`Arc`] so unchanged attributes copy zero bytes and zero atomic ops when empty.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Meta {
    pub(super) anchor: usize,
    pub(super) focus: usize,
    pub(super) secondary: SharedSlice<(usize, usize)>,
    pub(super) marks: SharedSlice<MarkRange>,
    pub(super) blocks: SparseBlocks,
    pub(super) soft_breaks: SharedSlice<u32>,
}

impl Meta {
    fn of(s: &Snapshot) -> Meta {
        Meta {
            anchor: s.anchor,
            focus: s.focus,
            secondary: s.secondary.clone(),
            marks: s.marks.clone(),
            blocks: s.blocks.clone(),
            soft_breaks: s.soft_breaks.clone(),
        }
    }

    fn same_attrs(&self, edit: &TextEdit) -> bool {
        self.marks == edit.marks
            && self.blocks == *edit.blocks
            && self.soft_breaks == edit.soft_breaks
    }

    fn matches_edit(&self, edit: &TextEdit) -> bool {
        self.anchor == edit.anchor
            && self.focus == edit.focus
            && self.secondary.len() == edit.secondary.len()
            && self
                .secondary
                .iter()
                .zip(edit.secondary.iter())
                .all(|(&(a, f), c)| a == c.anchor && f == c.focus)
            && self.same_attrs(edit)
    }

    /// Refresh from live edit fields. Returns `true` if any shared metadata slice changed.
    fn update_from(
        &mut self,
        anchor: usize,
        focus: usize,
        secondary: &[SecondaryCaret],
        marks: &SharedSlice<MarkRange>,
        blocks: &BlockStore,
        soft_breaks: &SharedSlice<u32>,
    ) -> bool {
        (self.anchor, self.focus) = (anchor, focus);
        let mut changed = false;
        if !self.secondary.is_empty() || !secondary.is_empty() {
            self.secondary = SharedSlice::from_vec(secondary.iter().map(|c| (c.anchor, c.focus)).collect());
            changed = true;
        }
        if !self.marks.ptr_eq(marks) { self.marks = marks.clone(); changed = true; }
        if !self.blocks.ptr_eq(blocks) { self.blocks = blocks.snapshot_sparse(); changed = true; }
        if !self.soft_breaks.ptr_eq(soft_breaks) { self.soft_breaks = soft_breaks.clone(); changed = true; }
        changed
    }

    fn bytes(&self) -> usize {
        self.secondary.bytes() + self.marks.bytes() + self.blocks.bytes() + self.soft_breaks.bytes()
    }

    fn unshared_bytes(&self, other: &Self) -> usize {
        (if self.secondary.ptr_eq(&other.secondary) { 0 } else { self.secondary.bytes() })
            + (if self.marks.ptr_eq(&other.marks) { 0 } else { self.marks.bytes() })
            + (if self.blocks.ptr_eq(&other.blocks) { 0 } else { self.blocks.bytes() })
            + (if self.soft_breaks.ptr_eq(&other.soft_breaks) { 0 } else { self.soft_breaks.bytes() })
    }

    fn slice_ptrs(&self) -> [(Option<usize>, usize); 4] {
        [
            (self.secondary.data_ptr(), self.secondary.bytes()),
            (self.marks.data_ptr(), self.marks.bytes()),
            (self.blocks.data_ptr(), self.blocks.bytes()),
            (self.soft_breaks.data_ptr(), self.soft_breaks.bytes()),
        ]
    }
}

/// One undo step: text bytes `at..at + removed.len()` of the document before it became
/// `inserted`, and what the document held besides its text before and after. Its texts and
/// attribute slices are shared: a field cloned for a view and edited after copies none of them.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Change {
    pub(super) at: usize,
    pub(super) removed: Arc<Wiped>,
    pub(super) inserted: Arc<Wiped>,
    /// The text's length before and after, to tell a document the app replaced from this one.
    pub(super) lens: [usize; 2],
    pub(super) before: Meta,
    pub(super) after: Meta,
    /// Forward raw edits when they differ from the single diff span `(at, removed, inserted)`.
    pub(super) shifts: Vec<TransformShift>,
}

impl Change {
    fn text_bytes(&self) -> usize {
        self.removed.len()
            + self.inserted.len()
            + self.shifts.len() * std::mem::size_of::<TransformShift>()
    }

    pub(super) fn bytes(&self) -> usize {
        self.text_bytes() + self.before.bytes() + self.after.unshared_bytes(&self.before)
    }

    /// The step from `before` to `after`.
    #[cfg(feature = "json")]
    pub(super) fn between(before: &Snapshot, after: &Snapshot) -> Change {
        Change::to_text(before, &after.text, Meta::of(after), &[])
    }

    /// The step from `before` to text `b` with `after` besides.
    fn to_text(before: &Snapshot, b: &str, after: Meta, raw_shifts: &[TransformShift]) -> Change {
        let a = before.text.as_str();
        let (at, removed, inserted) = diff(a, b);
        let shifts = normalize_transform_shifts(raw_shifts, at, removed, inserted);
        Change {
            at,
            removed: shared(&a[at..at + removed]),
            inserted: shared(&b[at..at + inserted]),
            lens: [a.len(), b.len()],
            before: Meta::of(before),
            after,
            shifts,
        }
    }

    /// Whether `text` is this step's document after it (`after`) or before it: its length, and
    /// the bytes the step wrote there.
    pub(super) fn leads_to(&self, text: &str, after: bool) -> bool {
        let (len, there) = if after { (self.lens[1], &self.inserted) } else { (self.lens[0], &self.removed) };
        text.len() == len
            && self.at.checked_add(there.len()).is_some_and(|end| text.get(self.at..end) == Some(there.as_str()))
    }

    fn window_span(&self, next_at: usize, next_removed_len: usize) -> (usize, usize) {
        let end = |at: usize, len: usize| at.saturating_add(len);
        (self.at.min(next_at), end(self.at, self.inserted.len()).max(end(next_at, next_removed_len)))
    }

    /// The bytes of the document between this step and `next` that joining them reads: those
    /// either step touched, and any between.
    pub(super) fn window(&self, next: &Change) -> (usize, usize) {
        self.window_span(next.at, next.removed.len())
    }

    fn join_parts(
        &mut self,
        mid: &str,
        next_at: usize,
        next_rem: &str,
        next_ins: &str,
        next_len: usize,
        next_shifts: &[TransformShift],
    ) {
        join_transform_shifts(
            &mut self.shifts,
            TransformShift { at: self.at, del: self.removed.len(), ins: self.inserted.len() },
            next_shifts,
            TransformShift { at: next_at, del: next_rem.len(), ins: next_ins.len() },
        );
        let (s, e) = self.window_span(next_at, next_rem.len());
        let at = |i: usize| i - s;
        let tail_ins = at(self.at + self.inserted.len());
        let mut removed = String::with_capacity(at(self.at) + self.removed.len() + (mid.len() - tail_ins));
        removed.push_str(&mid[..at(self.at)]);
        removed.push_str(&self.removed);
        removed.push_str(&mid[tail_ins..]);
        let tail_rem = at((next_at + next_rem.len()).min(e));
        let mut inserted = String::with_capacity(at(next_at) + next_ins.len() + (mid.len() - tail_rem));
        inserted.push_str(&mid[..at(next_at)]);
        inserted.push_str(next_ins);
        inserted.push_str(&mid[tail_rem..]);
        self.at = s;
        self.removed = if removed.is_empty() { empty_wiped() } else { Arc::new(Wiped(removed)) };
        self.inserted = if inserted.is_empty() { empty_wiped() } else { Arc::new(Wiped(inserted)) };
        self.lens[1] = next_len;
    }

    /// `next`, from this step's document after, folded into this step: one step from this one's
    /// before to `next`'s after. `mid` is that document's bytes in `self.window(&next)`.
    pub(super) fn join(&mut self, mid: &str, next: Change) {
        self.join_parts(mid, next.at, &next.removed, &next.inserted, next.lens[1], &next.shifts);
        self.after = next.after;
    }
}

pub(super) fn empty_history() -> Arc<History> {
    static EMPTY: OnceLock<Arc<History>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(History::default())))
}

fn empty_wiped() -> Arc<Wiped> {
    static EMPTY: OnceLock<Arc<Wiped>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::new(Wiped(String::new()))))
}

pub(super) fn shared(s: &str) -> Arc<Wiped> {
    if s.is_empty() { empty_wiped() } else { Arc::new(Wiped(s.to_owned())) }
}

fn append_wiped(dst: &mut Arc<Wiped>, suffix: &str) {
    if suffix.is_empty() {
        return;
    }
    if let Some(w) = Arc::get_mut(dst) {
        w.0.push_str(suffix);
    } else {
        let mut s = String::with_capacity(dst.len() + suffix.len());
        s.push_str(dst);
        s.push_str(suffix);
        *dst = Arc::new(Wiped(s));
    }
}

/// An edit's undo step into history: joined to the open step when typing may join it, else a
/// step of its own; the oldest steps go to keep the history in its bounds, never the newest.
pub(super) fn push_change(history: &mut Arc<History>, rich: bool, change: Change, prior: Prior, kind: EditKind, mid: impl FnOnce(usize, usize) -> String) {
    // A rich contenteditable creates its first text node here; a plain field just types.
    let into_empty = rich && prior.empty;
    let h = Arc::make_mut(history);
    if !prior.leads {
        *h = History::default();
    }
    let redo_bytes: usize = h.redo.iter().map(Change::bytes).sum();
    h.sub_bytes(redo_bytes);
    h.redo.clear();
    let record = step(&mut h.run, kind, into_empty);
    if record == Record::Join
        && prior.collapsed
        && prior.joins
        && let Some(last) = h.undo.back_mut().filter(|c| c.after == change.before)
    {
        let (s, e) = last.window(&change);
        let old = last.bytes();
        last.join(&mid(s, e), change);
        let new = last.bytes();
        h.sub_bytes(old);
        h.add_bytes(new);
    } else {
        h.add_bytes(change.bytes());
        h.undo.push_back(change);
    }
    h.trim();
}

/// Where `a` and `b` differ: the byte both share up to (a character boundary), and how many
/// bytes of each follow before what they share at the end.
pub(super) fn diff(a: &str, b: &str) -> (usize, usize, usize) {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let mut pre = rune_text::common_start(x, y);
    while !a.is_char_boundary(pre) || !b.is_char_boundary(pre) {
        pre -= 1;
    }
    let mut suf = rune_text::common_end(&x[pre..], &y[pre..]);
    while !a.is_char_boundary(x.len() - suf) || !b.is_char_boundary(y.len() - suf) {
        suf -= 1;
    }
    (pre, x.len() - pre - suf, y.len() - pre - suf)
}

// Rendering clones TextEdit. Share immutable history so a view never copies the undo stack.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct History {
    pub(super) undo: VecDeque<Change>,
    pub(super) redo: Vec<Change>,
    /// Sum of `Change::bytes()` across `undo` and `redo` (fast upper bound over shared slices).
    pub(super) bytes: usize,
    /// Upper watermark on `bytes` guaranteeing `unique_bytes() <= HISTORY_BYTES` without rescanning.
    pub(super) trim_after_bytes: usize,
    pub(super) run: Run,
}

impl PartialEq for History {
    fn eq(&self, other: &Self) -> bool {
        self.undo == other.undo && self.redo == other.redo && self.run == other.run
    }
}

impl History {
    #[inline]
    pub(super) fn add_bytes(&mut self, n: usize) { self.bytes += n; }

    #[inline]
    pub(super) fn sub_bytes(&mut self, n: usize) {
        self.bytes -= n;
        self.trim_after_bytes = self.trim_after_bytes.saturating_sub(n);
    }

    /// Evict oldest undo steps beyond `HISTORY_STEPS` or `HISTORY_BYTES` of unique memory in a
    /// single newest-to-oldest pass, always keeping the newest step.
    pub(super) fn trim(&mut self) {
        while self.undo.len() > HISTORY_STEPS {
            if let Some(evicted) = self.undo.pop_front() { self.sub_bytes(evicted.bytes()); }
        }
        if self.undo.len() <= 1 || self.bytes <= HISTORY_BYTES || self.bytes <= self.trim_after_bytes {
            return;
        }
        let (mut seen, mut total, mut drop_count) = (HashSet::new(), 0usize, 0usize);
        for c in &self.redo {
            total = total.saturating_add(c.text_bytes());
            for (ptr, b) in c.before.slice_ptrs().into_iter().chain(c.after.slice_ptrs()) {
                if let Some(p) = ptr && seen.insert(p) { total = total.saturating_add(b); }
            }
        }
        for (i, c) in self.undo.iter().enumerate().rev() {
            let (mut extra, mut trial, mut tlen) = (c.text_bytes(), [0usize; 8], 0usize);
            for (ptr, b) in c.before.slice_ptrs().into_iter().chain(c.after.slice_ptrs()) {
                if let Some(p) = ptr && !seen.contains(&p) && !trial[..tlen].contains(&p) {
                    trial[tlen] = p;
                    tlen += 1;
                    extra = extra.saturating_add(b);
                }
            }
            if i + 1 < self.undo.len() && total.saturating_add(extra) > HISTORY_BYTES {
                drop_count = i + 1;
                break;
            }
            for &p in &trial[..tlen] { seen.insert(p); }
            total = total.saturating_add(extra);
        }
        for _ in 0..drop_count {
            if let Some(evicted) = self.undo.pop_front() { self.bytes -= evicted.bytes(); }
        }
        self.trim_after_bytes = self.bytes.saturating_add(HISTORY_BYTES.saturating_sub(total));
    }

    #[cfg(test)]
    pub(super) fn unique_bytes(&self) -> usize {
        let (mut seen, mut total) = (HashSet::new(), 0usize);
        for c in self.undo.iter().chain(self.redo.iter()) {
            total += c.text_bytes();
            for (ptr, b) in c.before.slice_ptrs().into_iter().chain(c.after.slice_ptrs()) {
                if let Some(p) = ptr && seen.insert(p) { total += b; }
            }
        }
        total
    }
}

/// The undo step the last edit leaves open for the next to join, as a browser's editor keeps
/// its typing command open. A caret move, a pointer selection, a focus change, undo, redo and
/// any edit but typing close it. Pauses and word boundaries don't: Chromium's textarea and
/// contenteditable undo a whole typing run in one step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Run {
    #[default]
    Closed,
    /// Typed text or line breaks: more join; a deletion starts a new step.
    Inserting,
    /// Backspace or Delete: more deletions and typed text join.
    Deleting,
}

/// What an edit is, for joining it to the open undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditKind {
    /// Typed text without a line break.
    Text,
    /// A typed line break (Return, Shift+Return).
    LineBreak,
    /// Backspace or Delete over a character or a selection.
    Delete,
    /// A word or line deleted at once (Ctrl+Backspace, Ctrl+K): always a new step, which
    /// further deletions and typing join.
    DeleteRun,
    /// Paste, an IME commit, a pill, formatting: a step of its own.
    Other,
}

/// Where an edit's change goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Record {
    /// Into the open step.
    Join,
    /// Into a new step.
    Push,
}

#[inline]
fn will_join(run: Run, kind: EditKind) -> bool {
    matches!(
        (run, kind),
        (Run::Deleting, EditKind::Delete)
            | (Run::Inserting | Run::Deleting, EditKind::Text | EditKind::LineBreak)
    )
}

/// Steps the open run with an edit of `kind`; `into_empty` when typed text lands in a field
/// that held nothing. The first character typed into an empty field is a step of its own, as
/// in OpenCode's composer (a contenteditable whose first input closes Chromium's typing step),
/// so undoing a typed message leaves that character, then empties the field.
pub(super) fn step(run: &mut Run, kind: EditKind, into_empty: bool) -> Record {
    let (record, next) = match (*run, kind) {
        (_, EditKind::Other) => (Record::Push, Run::Closed),
        (_, EditKind::DeleteRun) | (Run::Closed | Run::Inserting, EditKind::Delete) => (Record::Push, Run::Deleting),
        (Run::Deleting, EditKind::Delete) => (Record::Join, Run::Deleting),
        (Run::Closed, EditKind::Text | EditKind::LineBreak) => (Record::Push, Run::Inserting),
        (Run::Inserting | Run::Deleting, EditKind::Text | EditKind::LineBreak) => (Record::Join, Run::Inserting),
    };
    *run = if kind == EditKind::Text && into_empty { Run::Closed } else { next };
    record
}

#[cfg(test)]
#[path = "history_tests.rs"]
mod tests;

#[cfg(test)]
mod ranged_bytes_tests {
    use super::*;

    #[test]
    fn ranged_bytes_inline_up_to_16_and_heap_above_16() {
        assert!(
            std::mem::size_of::<RangedBytes>() <= 32,
            "RangedBytes stays compact on the stack"
        );
        for s in ["", "a", "é", "漢", "👍", "0123456789abcdef"] {
            let rb = RangedBytes::from_str(s);
            assert!(matches!(rb, RangedBytes::Inline { .. }), "len {} must stay inline", s.len());
            assert_eq!(rb.as_str(), s);
            assert_eq!(&*rb, s);
        }
        let long = "0123456789abcdefg";
        let rb = RangedBytes::from_str(long);
        assert!(matches!(rb, RangedBytes::Heap(_)));
        assert_eq!(rb.as_str(), long);
        assert_eq!(&*rb, long);
    }
}
