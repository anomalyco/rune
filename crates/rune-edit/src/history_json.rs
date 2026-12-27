//! JSON serialization and validation for [`TextEdit`] undo/redo history (`history_json`,
//! `restore_history_json`, `restore_history_json_str`). Version 2 stores each step's text diff
//! and metadata; version 1 stored full document snapshots and is still accepted on restore.

use rune_core::zeroize::Zeroize;
use rune_json::{Node, ParseOptions, Tape, Value, json};

use super::*;
use crate::history::{
    Change, HISTORY_STEPS, History, Hunk, Meta, Snapshot, shared, shift_offset, update_delta,
    wipe_mark_range, wipe_unique_marks,
};

const HISTORY_FORMAT: u64 = 2;
/// Upper bound on total JSON values accepted by [`TextEdit::restore_history_json_str`].
///
/// Leaves room for a full `HISTORY_BYTES` (1 MiB) styled history of dense `["b", level]` tuples
/// plus per-step overhead while bounding untrusted payloads.
const MAX_HISTORY_JSON_VALUES: usize = 1 << 20;
/// Upper bound on cumulative bytes copied or moved while replaying steps in `chain_holds`,
/// preventing `O(doc_len * steps)` CPU exhaustion from tiny edits on large documents.
const MAX_HISTORY_REPLAY_BYTES: usize = 64 << 20;

/// Upper bound on `rune_json::Tape` `u64` words emitted for `json_len` bytes with at most
/// `max_values` values (even on a failing parse): `[` / `{` emit 2 words per byte, `]` / `}` emit
/// 1, numbers emit 2 for `>= 1` byte, strings (values or keys) emit 1 inline or 3 wide words for
/// `>= 2` bytes (`<= 1.5` words/byte), and literals emit 1 for `>= 4` bytes. Capping by
/// `max_values * 6 + 3` (at most 3 words per value plus 3 per preceding object key, plus one
/// trailing key on error) bounds allocation on whitespace-padded inputs.
fn tape_word_capacity(json_len: usize, max_values: usize) -> usize {
    json_len
        .saturating_mul(2)
        .min(max_values.saturating_mul(6).saturating_add(3))
}

fn wipe_tape_buffers(words: &mut Vec<u64>, arena: &mut String) {
    words.zeroize();
    wipe(arena);
}

/// Drops a parsed [`Tape`] after volatile-zeroizing both its live and spare numeric/tagged tape
/// words and escaped-string arena.
struct ZeroizingTape(Tape);

impl ZeroizingTape {
    fn wipe_now(&mut self) {
        let (mut words, mut arena) = self.0.clear_and_take_buffers();
        wipe_tape_buffers(&mut words, &mut arena);
    }
}

impl Drop for ZeroizingTape {
    fn drop(&mut self) {
        self.wipe_now();
    }
}

/// Types whose uniquely owned metadata mark strings (`Link`, `Pill`, `Color`) can be
/// volatile-zeroized before discard.
trait Wipe {
    fn wipe(&mut self);
}

impl Wipe for MarkRange {
    fn wipe(&mut self) {
        wipe_mark_range(self);
    }
}

impl Wipe for Meta {
    fn wipe(&mut self) {
        wipe_unique_marks(&mut self.marks);
    }
}

impl Wipe for Snapshot {
    fn wipe(&mut self) {
        wipe_unique_marks(&mut self.marks);
    }
}

impl Wipe for Change {
    fn wipe(&mut self) {
        self.wipe_unique_marks();
    }
}

impl Wipe for Step {
    fn wipe(&mut self) {
        self.0.wipe();
    }
}

impl<T: Wipe> Wipe for Vec<T> {
    fn wipe(&mut self) {
        for item in self {
            item.wipe();
        }
    }
}

/// Wipes its inner value on drop unless disarmed with [`Self::into_inner`].
struct WipeGuard<T: Wipe>(Option<T>);

impl<T: Wipe> WipeGuard<T> {
    fn new(value: T) -> Self {
        Self(Some(value))
    }

    fn into_inner(mut self) -> T {
        self.0.take().expect("WipeGuard already taken")
    }
}

impl<T: Wipe> std::ops::Deref for WipeGuard<T> {
    type Target = T;

    fn deref(&self) -> &T {
        self.0.as_ref().expect("WipeGuard already taken")
    }
}

impl<T: Wipe> std::ops::DerefMut for WipeGuard<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.0.as_mut().expect("WipeGuard already taken")
    }
}

impl<T: Wipe> Drop for WipeGuard<T> {
    fn drop(&mut self) {
        if let Some(value) = &mut self.0 {
            value.wipe();
        }
    }
}

/// Minimal read-only view shared by borrowed [`Value`] and zero-copy tape [`Node`] cursors.
#[derive(Clone, Copy)]
enum HistNode<'a> {
    Val(&'a Value),
    Tape(Node<'a>),
}

impl<'a> HistNode<'a> {
    #[inline]
    fn is_object(self) -> bool {
        match self {
            Self::Val(v) => Value::is_object(v),
            Self::Tape(n) => Node::is_object(n),
        }
    }

    #[inline]
    fn is_null(self) -> bool {
        match self {
            Self::Val(v) => Value::is_null(v),
            Self::Tape(n) => Node::is_null(n),
        }
    }

    #[inline]
    fn as_u64(self) -> Option<u64> {
        match self {
            Self::Val(v) => Value::as_u64(v),
            Self::Tape(n) => Node::as_u64(n),
        }
    }

    #[inline]
    fn as_str(self) -> Option<&'a str> {
        match self {
            Self::Val(v) => Value::as_str(v),
            Self::Tape(n) => Node::as_str(n),
        }
    }

    #[inline]
    fn get(self, key: &str) -> Option<Self> {
        match self {
            Self::Val(v) => Value::get(v, key).map(Self::Val),
            Self::Tape(n) => Node::get(n, key).map(Self::Tape),
        }
    }

    #[inline]
    fn index(self, i: usize) -> Option<Self> {
        match self {
            Self::Val(v) => Value::index(v, i).map(Self::Val),
            Self::Tape(n) => Node::index(n, i).map(Self::Tape),
        }
    }

    #[inline]
    fn array_len(self) -> Option<usize> {
        match self {
            Self::Val(v) => Value::as_array(v).map(<[Value]>::len),
            Self::Tape(n) => Node::is_array(n).then(|| Node::len(n)),
        }
    }

    #[inline]
    fn map_array<T>(self, mut f: impl FnMut(Self) -> Option<T>) -> Option<Vec<T>> {
        match self {
            Self::Val(v) => Value::as_array(v)?.iter().map(|item| f(Self::Val(item))).collect(),
            Self::Tape(n) => Node::iter_array(n)?.map(|item| f(Self::Tape(item))).collect(),
        }
    }
}

/// A stored step and the block-line counts of its before and after sides (`None` when unstated).
type Step = (Change, [Option<usize>; 2]);
/// A restored document and its undo and redo steps.
type Parsed = (
    Zeroizing<String>,
    WipeGuard<Vec<Step>>,
    WipeGuard<Vec<Step>>,
);

impl TextEdit {
    /// The undo and redo history as JSON, for an app to keep past a restart and give back with
    /// [`TextEdit::restore_history_json`]: the document's text as it is, and the newest steps,
    /// at most `max_steps` of them and about `max_bytes` of changes between them (each step the
    /// text it replaced and the selection, marks and blocks either side). The newest undo step
    /// is always there, however large. `None` for a secure field, which records nothing, and for
    /// an empty history.
    pub fn history_json(&self, max_steps: usize, max_bytes: usize) -> Option<Value> {
        let h = &*self.history;
        if self.secure || (h.undo.is_empty() && h.redo.is_empty()) {
            return None;
        }
        let mut all = h.undo.iter().chain(h.redo.iter());
        let any_styled = all.any(|c| !c.before.blocks.is_empty() || !c.after.blocks.is_empty());
        // Line count across `c`'s hunks, tracked only when some step has blocks.
        let doc_lines = if any_styled { 1 + count_newlines(self.text.as_bytes()) } else { 0 };
        let shift = |lines: usize, c: &Change, back: bool| {
            if any_styled { shift_lines(lines, c, back) } else { 0 }
        };
        let (mut steps, mut bytes) = (0usize, 0usize);
        let mut fits = |c: &Change, before_l: usize, after_l: usize| {
            steps += 1;
            bytes = bytes.saturating_add(change_json_bytes(c, before_l, after_l));
            steps <= max_steps && bytes <= max_bytes
        };
        // The newest undo step first: it's the way back from what was done last.
        let mut undo_lines = doc_lines;
        let newest = h.undo.back().map(|c| {
            let before_l = shift(undo_lines, c, true);
            fits(c, before_l, undo_lines);
            let step = change_json(c, before_l, undo_lines);
            undo_lines = before_l;
            step
        });
        let mut redo_lines = doc_lines;
        let mut redo = Vec::with_capacity(h.redo.len());
        for c in h.redo.iter().rev() {
            let after_l = shift(redo_lines, c, false);
            if !fits(c, redo_lines, after_l) {
                break;
            }
            redo.push(change_json(c, redo_lines, after_l));
            redo_lines = after_l;
        }
        let older = h.undo.len().saturating_sub(1);
        let mut undo = Vec::with_capacity(older + usize::from(newest.is_some()));
        for c in h.undo.iter().take(older).rev() {
            let before_l = shift(undo_lines, c, true);
            if !fits(c, before_l, undo_lines) {
                break;
            }
            undo.push(change_json(c, before_l, undo_lines));
            undo_lines = before_l;
        }
        undo.reverse();
        undo.extend(newest);
        redo.reverse();
        Some(json!({ "v": HISTORY_FORMAT, "d": self.text.as_str(), "undo": undo, "redo": redo }))
    }

    /// Takes back a history [`TextEdit::history_json`] wrote, when it leads to this document.
    /// A history stored a few keystrokes before the document was (an app stores it less often
    /// than the text) gets one more step, from the document it was stored with to this one, so
    /// the first undo goes back to where the stored history stood. Anything that doesn't fit (a
    /// step whose text or offsets aren't in its document) is left out and the field keeps no
    /// history. Reads version 1 too. Returns whether it was taken.
    pub fn restore_history_json(&mut self, v: &Value) -> bool {
        self.restore_history_node(HistNode::Val(v))
    }

    fn restore_history_node(&mut self, v: HistNode<'_>) -> bool {
        if self.secure || self.group.is_open() {
            return false;
        }
        let parsed = match v.get("v").and_then(HistNode::as_u64) {
            Some(2) => read_v2(v),
            Some(1) => read_v1(v),
            _ => return false,
        };
        let Some((mut doc, undo_parsed, redo_parsed)) = parsed else {
            return false;
        };
        if !chain_holds(&doc, &undo_parsed, &redo_parsed) {
            return false;
        }
        let mut undo = WipeGuard::new(
            undo_parsed
                .into_inner()
                .into_iter()
                .map(|p| p.0)
                .collect::<Vec<Change>>(),
        );
        let mut redo = WipeGuard::new(
            redo_parsed
                .into_inner()
                .into_iter()
                .map(|p| p.0)
                .collect::<Vec<Change>>(),
        );
        self.sync_invariants();
        let now = self.snapshot_now();
        let same = |m: &Meta| {
            *doc == now.text.as_str()
                && m.marks == now.marks
                && m.blocks == now.blocks
                && m.soft_breaks == now.soft_breaks
        };
        let after = undo.last().map(|c| &c.after);
        if !after.or(redo.last().map(|c| &c.before)).is_some_and(same) {
            let Some(last) = after.cloned() else {
                return false;
            };
            if *doc == now.text.as_str() {
                drop(last);
                return false;
            }
            Wipe::wipe(&mut *redo);
            redo.clear();
            // `doc` is not read again: move its buffer instead of copying the document. `Wiped`
            // wipes it on drop as `Zeroizing` would have.
            let stored = Snapshot::from_text_and_meta(Arc::new(Wiped(std::mem::take(&mut *doc))), last);
            undo.push(Change::between(&stored, &now));
        }
        let mut h = History::default();
        (h.undo, h.redo) = (undo.into_inner().into(), redo.into_inner());
        h.bytes = h.undo.iter().chain(h.redo.iter()).map(Change::bytes).sum();
        h.trim();
        h.group_id = h.undo.len() as u64;
        self.history = Arc::new(h);
        true
    }

    /// Parses `json` into a bounded [`rune_json::Tape`] (volatile-zeroizing its tape words and
    /// escaped-string arena on drop) and restores it with [`TextEdit::restore_history_json`]'s
    /// validation.
    /// Returns `false` without altering the field's history when `json` is not valid JSON,
    /// exceeds the parse limit, or is rejected by restore validation.
    pub fn restore_history_json_str(&mut self, json: &str) -> bool {
        if self.secure || self.group.is_open() {
            return false;
        }
        // Pre-size both `words` and `arena` to their worst-case bounds so parsing never grows via
        // `realloc` (which could leave an un-zeroized prior allocation behind), and retain partial
        // lengths on error so `wipe_now` scrubs live entries and full spare capacity before
        // returning without truncating via `Tape::clear` first.
        let words_cap = tape_word_capacity(json.len(), MAX_HISTORY_JSON_VALUES);
        let arena_cap = if json.as_bytes().contains(&b'\\') {
            json.len()
        } else {
            0
        };
        let mut tape = ZeroizingTape(Tape::with_capacity(words_cap, arena_cap));
        let options = ParseOptions::new().max_values(MAX_HISTORY_JSON_VALUES);
        let ok = tape
            .0
            .parse_with_retain_on_error(json, options)
            .is_ok_and(|root| self.restore_history_node(HistNode::Tape(root)));
        tape.wipe_now();
        ok
    }
}

/// Maps every item of the JSON array `v`; `None` when `v` isn't an array or an item doesn't map.
fn each<'a, T>(v: HistNode<'a>, f: impl FnMut(HistNode<'a>) -> Option<T>) -> Option<Vec<T>> {
    v.map_array(f)
}

/// A JSON number as a `usize` offset or length.
fn index(v: HistNode<'_>) -> Option<usize> {
    v.as_u64().and_then(|n| usize::try_from(n).ok())
}

/// Version 2: the document as written, and each step's change.
fn read_v2(v: HistNode<'_>) -> Option<Parsed> {
    let undo_node = v.get("undo")?;
    let redo_node = v.get("redo")?;
    if undo_node.array_len()? > HISTORY_STEPS || redo_node.array_len()? > HISTORY_STEPS {
        return None;
    }
    let doc_str = v.get("d")?.as_str()?;
    if doc_str.len() > MAX_HISTORY_REPLAY_BYTES {
        return None;
    }
    let doc = Zeroizing::new(doc_str.to_owned());
    let read = |node: HistNode<'_>| {
        let steps = each(node, change_from)?;
        Some(WipeGuard::new(
            steps.into_iter().map(WipeGuard::into_inner).collect(),
        ))
    };
    let undo = read(undo_node)?;
    let redo = read(redo_node)?;
    Some((doc, undo, redo))
}

/// Version 1: each step the document before and after it; the document as written is the
/// newest undo step's after (or the next redo step's before).
fn read_v1(v: HistNode<'_>) -> Option<Parsed> {
    let undo_node = v.get("undo")?;
    let redo_node = v.get("redo")?;
    if undo_node.array_len()? > HISTORY_STEPS || redo_node.array_len()? > HISTORY_STEPS {
        return None;
    }
    let pair = |c: HistNode<'_>| Some((snapshot_from(c.get("b")?)?, snapshot_from(c.get("a")?)?));
    let undo = each(undo_node, pair)?;
    let redo = each(redo_node, pair)?;
    let (after, before) = (undo.last().map(|c| &c.1), redo.last().map(|c| &c.0));
    let doc = Zeroizing::new(after.or(before)?.text.as_str().to_owned());
    let wrap =
        |(b, a): &(WipeGuard<Snapshot>, WipeGuard<Snapshot>)| (Change::between(b, a), [None; 2]);
    let undo_steps = WipeGuard::new(undo.iter().map(wrap).collect());
    let redo_steps = WipeGuard::new(redo.iter().map(wrap).collect());
    // Disarm temporary snapshot guards now that `undo_steps` / `redo_steps` own clones of the same
    // `Arc<[MarkRange]>` slices; dropping `undo`/`redo` restores strong count 1 so later rejection
    // wipes every uniquely owned mark string.
    for (b, a) in undo.into_iter().chain(redo) {
        let _ = (b.into_inner(), a.into_inner());
    }
    Some((doc, undo_steps, redo_steps))
}

/// Updates a document's line count across `c`'s hunks without rescanning the full document.
fn shift_lines(lines: usize, c: &Change, back: bool) -> usize {
    let (mut add, mut sub) = (0usize, 0usize);
    for hunk in c.hunks() {
        let (a, s) =
            if back { (hunk.removed, hunk.inserted) } else { (hunk.inserted, hunk.removed) };
        add = add.saturating_add(count_newlines(a.as_bytes()));
        sub = sub.saturating_add(count_newlines(s.as_bytes()));
    }
    lines.saturating_sub(sub).saturating_add(add)
}

/// Whether `undo` leads back from `doc` step by step, and `redo` forward, every offset on a
/// character boundary of the document it's in, within [`MAX_HISTORY_REPLAY_BYTES`] of replay work.
fn chain_holds(doc: &str, undo: &[Step], redo: &[Step]) -> bool {
    if undo.len() > HISTORY_STEPS || redo.len() > HISTORY_STEPS {
        return false;
    }
    let mut work = doc.len();
    if work > MAX_HISTORY_REPLAY_BYTES {
        return false;
    }
    let doc_lines = 1 + count_newlines(doc.as_bytes());
    let mut text = Zeroizing::new(String::with_capacity(doc.len()));
    let walks = [(undo, true), (redo, false)];
    walks.into_iter().all(|(steps, back)| {
        if steps.is_empty() {
            return true;
        }
        work = work.saturating_add(doc.len());
        if work > MAX_HISTORY_REPLAY_BYTES {
            return false;
        }
        wipe(&mut text);
        if text.capacity() < doc.len() {
            *text = String::with_capacity(doc.len());
        }
        text.push_str(doc);
        let mut lines = doc_lines;
        // Index 0 is a step's before side and 1 its after side; undo walks from 1 to 0.
        let (from, to) = (usize::from(back), usize::from(!back));
        steps.iter().rev().all(|(c, k)| {
            let metas = [&c.before, &c.after];
            if !c.leads_to(&text, back) || !meta_holds(metas[from], k[from], &text, lines) {
                return false;
            }
            if c.extra.is_empty() {
                let texts = [c.removed.as_str(), c.inserted.as_str()];
                let end = c.at + texts[from].len();
                let Some(next_len) = (text.len() - texts[from].len()).checked_add(texts[to].len())
                else {
                    return false;
                };
                let step_work = if next_len <= text.capacity() {
                    let moved = if texts[from].len() == texts[to].len() {
                        0
                    } else {
                        text.len() - end
                    };
                    moved.saturating_add(texts[to].len())
                } else {
                    next_len
                };
                work = work.saturating_add(step_work);
                if work > MAX_HISTORY_REPLAY_BYTES {
                    return false;
                }
                if next_len <= text.capacity() {
                    text.replace_range(c.at..end, texts[to]);
                } else {
                    let cap = text.capacity().saturating_mul(2).max(next_len);
                    let mut next = String::with_capacity(cap);
                    {
                        let cur = text.as_str();
                        next.push_str(&cur[..c.at]);
                        next.push_str(texts[to]);
                        next.push_str(&cur[end..]);
                    }
                    wipe(&mut text);
                    *text = next;
                }
            } else {
                work = work.saturating_add(c.lens[to]);
                if work > MAX_HISTORY_REPLAY_BYTES {
                    return false;
                }
                let next_text = c.apply_to(&text, back, false);
                wipe(&mut text);
                *text = next_text;
            }
            lines = shift_lines(lines, c, back);
            text.len() == c.lens[to] && meta_holds(metas[to], k[to], &text, lines)
        })
    })
}

/// Whether `m`'s offsets are on character boundaries of `text`, its blocks one a line (or
/// none) and its soft breaks inside it.
fn meta_holds(m: &Meta, k_len: Option<usize>, text: &str, lines: usize) -> bool {
    let at = |n: usize| text.is_char_boundary(n);
    let range = |r: &MarkRange| at(r.start) && at(r.end) && r.start < r.end;
    at(m.anchor)
        && at(m.focus)
        && m.secondary.iter().all(|&(a, f)| at(a) && at(f))
        && m.marks.iter().all(range)
        && k_len.is_none_or(|n| n == lines)
        && m.blocks.fits_lines(lines)
        && m.soft_breaks.iter().all(|&n| n > 0 && (n as usize) < lines)
}

/// Serialized byte budget estimate for one JSON history step.
/// JSON does not share `Arc` buffers across `before`/`after` and expands non-empty `SparseBlocks`
/// into dense per-line `"k"` arrays (`"p",` is at least 4 bytes per line).
fn change_json_bytes(c: &Change, before_lines: usize, after_lines: usize) -> usize {
    let meta_cost = |m: &Meta, lines: usize| {
        let blocks = lines.saturating_mul(4) * usize::from(!m.blocks.is_empty());
        let parts = [m.secondary.bytes(), m.marks.bytes(), m.soft_breaks.bytes()];
        parts.into_iter().fold(blocks, usize::saturating_add)
    };
    let text = c.hunks().fold(c.extra.len().saturating_mul(8), |acc, h| {
        acc.saturating_add(h.removed.len()).saturating_add(h.inserted.len())
    });
    let before = text.saturating_add(meta_cost(&c.before, before_lines));
    before.saturating_add(meta_cost(&c.after, after_lines))
}

fn change_json(c: &Change, before_lines: usize, after_lines: usize) -> Value {
    if c.extra.is_empty() {
        json!({
            "at": c.at, "r": c.removed.as_str(), "i": c.inserted.as_str(), "bl": c.lens[0], "al": c.lens[1],
            "b": meta_json(&c.before, before_lines), "a": meta_json(&c.after, after_lines),
        })
    } else {
        let hunks: Vec<_> = c.hunks().map(|h| json!([h.at, h.removed, h.inserted])).collect();
        json!({
            "h": hunks, "bl": c.lens[0], "al": c.lens[1],
            "b": meta_json(&c.before, before_lines), "a": meta_json(&c.after, after_lines),
        })
    }
}

fn change_from(v: HistNode<'_>) -> Option<WipeGuard<Step>> {
    if !v.is_object() {
        return None;
    }
    let (before, before_k_len) = meta_from(v.get("b")?)?;
    let (after, after_k_len) = meta_from(v.get("a")?)?;
    let lens = [index(v.get("bl")?)?, index(v.get("al")?)?];
    let (at, removed, inserted, extra) = if let Some(raw_hunks) = v.get("h") {
        if v.get("at").is_some() || v.get("r").is_some() || v.get("i").is_some() {
            return None;
        }
        let mut prev_end: Option<usize> = None;
        let mut delta = 0isize;
        let parsed = each(raw_hunks, |item| {
            if item.array_len() != Some(3) {
                return None;
            }
            let at = index(item.index(0)?)?;
            let rem = item.index(1)?.as_str()?;
            let ins = item.index(2)?.as_str()?;
            if rem == ins {
                return None;
            }
            if let Some(prev) = prev_end
                && at <= prev
            {
                return None;
            }
            let a_end = at.checked_add(rem.len())?;
            if a_end > lens[0] {
                return None;
            }
            let b_at = shift_offset(at, delta)?;
            let b_end = b_at.checked_add(ins.len())?;
            if b_end > lens[1] {
                return None;
            }
            delta = update_delta(delta, ins.len(), rem.len())?;
            prev_end = Some(a_end);
            Some(Hunk {
                at,
                removed: shared(rem),
                inserted: shared(ins),
            })
        })?;
        if parsed.is_empty() || shift_offset(lens[0], delta) != Some(lens[1]) {
            return None;
        }
        let mut iter = parsed.into_iter();
        let first = iter.next()?;
        (first.at, first.removed, first.inserted, iter.collect())
    } else {
        let at = index(v.get("at")?)?;
        let rem = v.get("r")?.as_str()?;
        let ins = v.get("i")?.as_str()?;
        if at.checked_add(rem.len())? > lens[0]
            || at.checked_add(ins.len())? > lens[1]
            || lens[0].checked_sub(rem.len())?.checked_add(ins.len())? != lens[1]
        {
            return None;
        }
        (at, shared(rem), shared(ins), Vec::new())
    };
    let change = Change {
        at,
        removed,
        inserted,
        extra,
        lens,
        before: before.into_inner(),
        after: after.into_inner(),
        shifts: Vec::new(),
    };
    Some(WipeGuard::new((change, [before_k_len, after_k_len])))
}

fn block_json(b: Block) -> Value {
    match b {
        Block::Paragraph => json!("p"),
        Block::Quote => json!("q"),
        Block::Code => json!("c"),
        Block::Rule => json!("r"),
        Block::Bullet(l) => json!(["b", l]),
        Block::Numbered(l) => json!(["n", l]),
        Block::Heading(l) => json!(["h", l]),
    }
}

fn mark_json(r: &MarkRange) -> Value {
    let kind = match &r.mark {
        Mark::Bold => json!("b"),
        Mark::Italic => json!("i"),
        Mark::Underline => json!("u"),
        Mark::Strike => json!("s"),
        Mark::Code => json!("c"),
        Mark::Link(url) => json!(["l", url]),
        Mark::Pill(id) => json!(["p", id]),
        Mark::Color(hex) => json!(["fg", hex]),
    };
    json!([r.start, r.end, kind])
}

fn meta_json(m: &Meta, lines: usize) -> Value {
    let marks: Vec<_> = m.marks.iter().map(mark_json).collect();
    let dense = (!m.blocks.is_empty()).then(|| m.blocks.to_dense(lines));
    let blocks: Vec<_> = dense.into_iter().flatten().map(block_json).collect();
    let s = m.soft_breaks.as_slice();
    let mut out = json!({ "a": m.anchor, "f": m.focus, "m": marks, "k": blocks, "s": s });
    if !m.secondary.is_empty() {
        out["sc"] = Value::Array(m.secondary.iter().map(|&(a, f)| json!([a, f])).collect());
    }
    out
}

/// A stored document's selection, marks, blocks and soft breaks, as numbers: `meta_holds`
/// checks them against the text they're for.
fn meta_from(v: HistNode<'_>) -> Option<(WipeGuard<Meta>, Option<usize>)> {
    let guarded_marks = each(v.get("m")?, |m| {
        let (start, end) = (index(m.index(0)?)?, index(m.index(1)?)?);
        let kind = m.index(2)?;
        let mark = match (
            kind.as_str(),
            kind.index(0).and_then(HistNode::as_str),
            kind.index(1).and_then(HistNode::as_str),
        ) {
            (Some("b"), ..) => Mark::Bold,
            (Some("i"), ..) => Mark::Italic,
            (Some("u"), ..) => Mark::Underline,
            (Some("s"), ..) => Mark::Strike,
            (Some("c"), ..) => Mark::Code,
            (_, Some("l"), Some(url)) if crate::html::is_safe_href(url) => {
                Mark::Link(url.to_owned())
            }
            (_, Some("p"), Some(id)) => Mark::Pill(id.to_owned()),
            (_, Some("fg"), Some(hex)) => Mark::Color(crate::html::normalize_hex(hex)?),
            _ => return None,
        };
        Some(WipeGuard::new(MarkRange { start, end, mark }))
    })?;
    let k = v.get("k")?;
    let k_len = k.array_len().filter(|&n| n > 0);
    let list = |l: u64| u8::try_from(l).unwrap_or(u8::MAX).min(MAX_LIST_LEVEL);
    let blocks_dense = each(k, |b| {
        match (
            b.as_str(),
            b.index(0).and_then(HistNode::as_str),
            b.index(1).and_then(HistNode::as_u64),
        ) {
            (Some("p"), ..) => Some(Block::Paragraph),
            (Some("q"), ..) => Some(Block::Quote),
            (Some("c"), ..) => Some(Block::Code),
            (Some("r"), ..) => Some(Block::Rule),
            (_, Some("b"), Some(l)) => Some(Block::Bullet(list(l))),
            (_, Some("n"), Some(l)) => Some(Block::Numbered(list(l))),
            (_, Some("h"), Some(l)) => Some(Block::Heading(
                u8::try_from(l)
                    .unwrap_or(u8::MAX)
                    .clamp(1, MAX_HEADING_LEVEL),
            )),
            _ => None,
        }
    })?;
    let soft_breaks = each(v.get("s")?, |n| {
        n.as_u64().and_then(|n| u32::try_from(n).ok())
    })?;
    let secondary = match v.get("sc") {
        None => Vec::new(),
        Some(sc) if sc.is_null() => Vec::new(),
        Some(sc) => each(sc, |pair| {
            Some((index(pair.index(0)?)?, index(pair.index(1)?)?))
        })?,
    };
    let anchor = index(v.get("a")?)?;
    let focus = index(v.get("f")?)?;
    let marks: Vec<MarkRange> = guarded_marks
        .into_iter()
        .map(WipeGuard::into_inner)
        .collect();
    let meta = WipeGuard::new(Meta {
        anchor,
        focus,
        secondary: SharedSlice::from_vec(secondary),
        marks: SharedSlice::from_vec(marks),
        blocks: SparseBlocks::from_dense(&blocks_dense),
        soft_breaks: SharedSlice::from_vec(soft_breaks),
    });
    Some((meta, k_len))
}

/// A version-1 snapshot, when every offset in it is on a character boundary of its text.
fn snapshot_from(v: HistNode<'_>) -> Option<WipeGuard<Snapshot>> {
    let text = Wiped(v.get("t")?.as_str()?.to_owned());
    let (m, k_len) = meta_from(v)?;
    let lines = 1 + count_newlines(text.as_bytes());
    meta_holds(&m, k_len, &text, lines)
        .then(|| WipeGuard::new(Snapshot::from_text_and_meta(Arc::new(text), m.into_inner())))
}

#[cfg(test)]
mod tests;
