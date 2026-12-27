//! JSON serialization and validation for [`TextEdit`] undo/redo history (`history_json`,
//! `restore_history_json`, `restore_history_json_str`). Version 2 stores each step's text diff
//! and metadata; version 1 stored full document snapshots and is still accepted on restore.

use rune_core::zeroize::Zeroize;
use rune_json::{Node, ParseOptions, Tape, Value, json};

use super::*;
use crate::history::{
    Change, History, Hunk, Meta, Snapshot, shared, shift_offset, update_delta, wipe_mark_range,
    wipe_unique_marks,
};

const HISTORY_FORMAT: u64 = 2;
/// Upper bound on total JSON values accepted by [`TextEdit::restore_history_json_str`].
///
/// Leaves room for a full `HISTORY_BYTES` (1 MiB) styled history of dense `["b", level]` tuples
/// plus per-step overhead while bounding untrusted payloads.
const MAX_HISTORY_JSON_VALUES: usize = 1 << 20;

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
        let n = |s: &str| count_newlines(s.as_bytes());
        let doc_lines = if any_styled { 1 + n(self.text.as_str()) } else { 0 };
        let shift = |lines: usize, c: &Change, back: bool| {
            if !any_styled {
                return 0;
            }
            let (mut add, mut sub) = (0usize, 0usize);
            for hunk in c.hunks() {
                let (a, s) =
                    if back { (hunk.removed, hunk.inserted) } else { (hunk.inserted, hunk.removed) };
                add = add.saturating_add(n(a));
                sub = sub.saturating_add(n(s));
            }
            lines.saturating_add(add).saturating_sub(sub)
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
    let doc = Zeroizing::new(v.get("d")?.as_str()?.to_owned());
    let read = |key: &str| {
        let steps = each(v.get(key)?, change_from)?;
        Some(WipeGuard::new(
            steps.into_iter().map(WipeGuard::into_inner).collect(),
        ))
    };
    let undo = read("undo")?;
    let redo = read("redo")?;
    Some((doc, undo, redo))
}

/// Version 1: each step the document before and after it; the document as written is the
/// newest undo step's after (or the next redo step's before).
fn read_v1(v: HistNode<'_>) -> Option<Parsed> {
    let pair = |c: HistNode<'_>| Some((snapshot_from(c.get("b")?)?, snapshot_from(c.get("a")?)?));
    let undo = each(v.get("undo")?, pair)?;
    let redo = each(v.get("redo")?, pair)?;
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

/// Whether `undo` leads back from `doc` step by step, and `redo` forward, every offset on a
/// character boundary of the document it's in.
fn chain_holds(doc: &str, undo: &[Step], redo: &[Step]) -> bool {
    let mut text = Zeroizing::new(String::with_capacity(doc.len()));
    let walks = [(undo, true), (redo, false)];
    walks.into_iter().all(|(steps, back)| {
        wipe(&mut text);
        if text.capacity() < doc.len() {
            *text = String::with_capacity(doc.len());
        }
        text.push_str(doc);
        // Index 0 is a step's before side and 1 its after side; undo walks from 1 to 0.
        let (from, to) = (usize::from(back), usize::from(!back));
        steps.iter().rev().all(|(c, k)| {
            let metas = [&c.before, &c.after];
            if !c.leads_to(&text, back) || !meta_holds(metas[from], k[from], &text) {
                return false;
            }
            if c.extra.is_empty() {
                let texts = [c.removed.as_str(), c.inserted.as_str()];
                let end = c.at + texts[from].len();
                let Some(next_len) = (text.len() - texts[from].len()).checked_add(texts[to].len())
                else {
                    return false;
                };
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
                let next_text = c.apply_to(&text, back, false);
                wipe(&mut text);
                *text = next_text;
            }
            text.len() == c.lens[to] && meta_holds(metas[to], k[to], &text)
        })
    })
}

/// Whether `m`'s offsets are on character boundaries of `text`, its blocks one a line (or
/// none) and its soft breaks inside it.
fn meta_holds(m: &Meta, k_len: Option<usize>, text: &str) -> bool {
    let at = |n: usize| text.is_char_boundary(n);
    let range = |r: &MarkRange| at(r.start) && at(r.end) && r.start < r.end;
    let lines = 1 + count_newlines(text.as_bytes());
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
            (_, Some("l"), Some(url)) => Mark::Link(url.to_owned()),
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
    meta_holds(&m, k_len, &text)
        .then(|| WipeGuard::new(Snapshot::from_text_and_meta(Arc::new(text), m.into_inner())))
}

#[cfg(test)]
mod tests {
    use super::MAX_HISTORY_JSON_VALUES;
    use crate::{Block, MAX_HEADING_LEVEL, MAX_LIST_LEVEL, TextEdit};

    #[test]
    fn restore_history_json_str_round_trips_and_rejects_invalid_json() {
        let mut source = TextEdit::new("hello");
        source.set_caret(source.text.len());
        source.insert(" world");
        let json = source
            .history_json(8, 1 << 20)
            .expect("history json")
            .to_string();

        let mut restored = TextEdit::new("hello world");
        assert!(!restored.restore_history_json_str(""));
        assert!(!restored.restore_history_json_str("{not json"));
        assert!(!restored.restore_history_json_str("{}"));
        assert_eq!(restored.history_len(), (0, 0));

        assert!(restored.restore_history_json_str(&json));
        assert_eq!(restored.history_len(), (1, 0));

        assert!(!restored.restore_history_json_str("{bad"));
        assert_eq!(restored.history_len(), (1, 0));

        restored.undo();
        assert_eq!(restored.text, "hello");
        restored.redo();
        assert_eq!(restored.text, "hello world");
    }

    #[test]
    fn restore_history_json_clamps_wide_list_and_heading_levels_without_wrapping() {
        let blocks = vec![
            Block::Bullet(MAX_LIST_LEVEL),
            Block::Numbered(MAX_LIST_LEVEL),
            Block::Heading(MAX_HEADING_LEVEL),
            Block::Heading(MAX_HEADING_LEVEL),
            Block::Heading(1),
        ];
        let mut src = TextEdit::from_parts("a\nb\nc\nd\ne", vec![], blocks.clone());
        src.set_caret(src.text.len());
        src.insert("!");
        let mut v = src.history_json(8, 1 << 20).expect("history json");
        let raw = rune_json::json!([
            ["b", 256u64],
            ["n", 257u64],
            ["h", 256u64],
            ["h", u64::MAX],
            ["h", 0u64],
        ]);
        v["undo"][0]["b"]["k"] = raw.clone();
        v["undo"][0]["a"]["k"] = raw;

        let mut from_val = TextEdit::from_parts("a\nb\nc\nd\ne!", vec![], blocks.clone());
        assert!(from_val.restore_history_json(&v));
        from_val.undo();
        assert_eq!(from_val.blocks(), blocks.as_slice());

        let serialized = v.to_string();
        let mut from_str = TextEdit::from_parts("a\nb\nc\nd\ne!", vec![], blocks.clone());
        assert!(from_str.restore_history_json_str(&serialized));
        from_str.undo();
        assert_eq!(from_str.blocks(), blocks.as_slice());
    }

    #[test]
    fn restore_history_json_str_handles_escapes_growth_v1_and_multi_hunk() {
        let initial = "alpha\n\"beta\"\\gamma ".repeat(32);
        let mut source = TextEdit::new(initial.clone());
        source.set_selection(0, source.text.len());
        source.insert("z");
        source.break_history_group();
        source.set_caret(1);
        source.insert("!");
        source.undo();
        let json = source
            .history_json(8, 1 << 20)
            .expect("history json")
            .to_string();

        let mut restored = TextEdit::new("z");
        assert!(restored.restore_history_json_str(&json));
        restored.undo();
        assert_eq!(restored.text, initial);
        restored.redo();
        restored.redo();
        assert_eq!(restored.text, "z!");

        // Secure fields and malformed escaped payloads reject without mutating history.
        let mut secure = TextEdit::new("z").secure();
        assert!(!secure.restore_history_json_str(&json));
        assert_eq!(secure.history_len(), (0, 0));

        let mut target = TextEdit::new("z");
        assert!(target.restore_history_json_str(&json));
        assert!(!target.restore_history_json_str(r#"{"v":2,"d":"secret\ntail"#));
        assert_eq!(target.history_len(), (1, 1));

        // Version 1 snapshot history restores via tape cursor.
        let v1 = r#"{"v":1,"undo":[{"b":{"t":"hi","a":2,"f":2,"m":[],"k":[],"s":[]},"a":{"t":"hi!","a":3,"f":3,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
        let mut from_v1 = TextEdit::new("hi!");
        assert!(from_v1.restore_history_json_str(v1));
        from_v1.undo();
        assert_eq!(from_v1.text, "hi");

        // Multi-hunk undo that shrinks below `doc.len()` before the redo walk starts.
        let multi = r#"{"v":2,"d":"1111X2222","undo":[{"h":[[0,"a","1111"],[2,"b","2222"]],"bl":3,"al":9,"b":{"a":0,"f":0,"m":[],"k":[],"s":[]},"a":{"a":0,"f":0,"m":[],"k":[],"s":[]}}],"redo":[{"at":9,"r":"","i":"!","bl":9,"al":10,"b":{"a":0,"f":0,"m":[],"k":[],"s":[]},"a":{"a":10,"f":10,"m":[],"k":[],"s":[]}}]}"#;
        let mut from_multi = TextEdit::new("1111X2222");
        assert!(from_multi.restore_history_json_str(multi));
        from_multi.undo();
        assert_eq!(from_multi.text, "aXb");
        from_multi.redo();
        from_multi.redo();
        assert_eq!(from_multi.text, "1111X2222!");
    }

    #[test]
    fn restore_history_json_str_rejects_excessive_values() {
        let mut source = TextEdit::new("hello");
        source.set_caret(source.text.len());
        source.insert(" world");
        let json = source
            .history_json(8, 1 << 20)
            .expect("history json")
            .to_string();
        let prefix = json.strip_suffix('}').expect("history json object");

        let small = format!("{prefix},\"pad\":[0]}}");
        let mut ok = TextEdit::new("hello world");
        assert!(ok.restore_history_json_str(&small));

        let mut huge = String::with_capacity(prefix.len() + 12 + MAX_HISTORY_JSON_VALUES * 2);
        huge.push_str(prefix);
        huge.push_str(",\"pad\":[");
        for i in 0..MAX_HISTORY_JSON_VALUES {
            if i > 0 {
                huge.push(',');
            }
            huge.push('0');
        }
        huge.push_str("]}");

        let mut rejected = TextEdit::new("hello world");
        assert!(!rejected.restore_history_json_str(&huge));
        assert_eq!(rejected.history_len(), (0, 0));
    }

    #[test]
    #[allow(unsafe_code)]
    fn wipe_tape_buffers_zeroes_words_and_arena_full_capacity() {
        let mut tape = rune_json::Tape::with_capacity(32, 128);
        let root = tape
            .parse(r#"{"n":123456789012345,"k":"secret\nvalue"}"#)
            .expect("valid json");
        assert_eq!(
            root.get("n").and_then(rune_json::Node::as_u64),
            Some(123_456_789_012_345)
        );
        let (mut words, mut arena) = tape.clear_and_take_buffers();
        assert!(words.contains(&123_456_789_012_345));
        assert!(arena.contains("secret\nvalue"));
        let (w_ptr, w_cap) = (words.as_ptr(), words.capacity());
        let (a_ptr, a_cap) = (arena.as_ptr(), arena.capacity());
        super::wipe_tape_buffers(&mut words, &mut arena);
        assert!(words.is_empty());
        assert_eq!((words.as_ptr(), words.capacity()), (w_ptr, w_cap));
        assert!(arena.is_empty());
        assert_eq!((arena.as_ptr(), arena.capacity()), (a_ptr, a_cap));
        // SAFETY: `wipe_tape_buffers` wrote zeros across all `w_cap` words of `words` and kept
        // the allocation live at `w_ptr`.
        let raw_words = unsafe { std::slice::from_raw_parts(w_ptr, w_cap) };
        // SAFETY: `wipe_tape_buffers` wrote zeros across all `a_cap` bytes of `arena` and kept
        // the allocation live at `a_ptr`.
        let raw_arena = unsafe { std::slice::from_raw_parts(a_ptr, a_cap) };
        assert!(raw_words.iter().all(|&w| w == 0));
        assert!(raw_arena.iter().all(|&b| b == 0));

        // Failed parses clear lengths to 0; wiping must still scrub full capacity.
        let mut failing = rune_json::Tape::with_capacity(32, 128);
        assert!(
            failing
                .parse(r#"{"n":987654321098765,"k":"secret\n"#)
                .is_err()
        );
        let (mut fw, mut fa) = failing.clear_and_take_buffers();
        assert!(fw.is_empty());
        assert!(fa.is_empty());
        let (fw_ptr, fw_cap) = (fw.as_ptr(), fw.capacity());
        let (fa_ptr, fa_cap) = (fa.as_ptr(), fa.capacity());
        assert!(fw_cap >= 32 && fa_cap >= 128);
        super::wipe_tape_buffers(&mut fw, &mut fa);
        // SAFETY: `wipe_tape_buffers` initialized all `fw_cap` words of `fw` to 0 at `fw_ptr`.
        let raw_fw = unsafe { std::slice::from_raw_parts(fw_ptr, fw_cap) };
        // SAFETY: `wipe_tape_buffers` initialized all `fa_cap` bytes of `fa` to 0 at `fa_ptr`.
        let raw_fa = unsafe { std::slice::from_raw_parts(fa_ptr, fa_cap) };
        assert!(raw_fw.iter().all(|&w| w == 0));
        assert!(raw_fa.iter().all(|&b| b == 0));

        // Pre-sized tape does not reallocate and retains partial lengths on error until wiped.
        let bad = r#"{"n":987654321098765,"k":"secret\n"#;
        let wcap = super::tape_word_capacity(bad.len(), MAX_HISTORY_JSON_VALUES);
        let mut retained = rune_json::Tape::with_capacity(wcap, bad.len());
        let (init_wcap, init_acap) = (retained.word_capacity(), retained.arena_capacity());
        let opts = rune_json::ParseOptions::new().max_values(MAX_HISTORY_JSON_VALUES);
        assert!(retained.parse_with_retain_on_error(bad, opts).is_err());
        assert_eq!(retained.word_capacity(), init_wcap);
        assert_eq!(retained.arena_capacity(), init_acap);
        assert!(!retained.is_empty());
        let (mut rw, mut ra) = retained.clear_and_take_buffers();
        assert!(!rw.is_empty());
        super::wipe_tape_buffers(&mut rw, &mut ra);
        let (rw_ptr, rw_cap) = (rw.as_ptr(), rw.capacity());
        let (ra_ptr, ra_cap) = (ra.as_ptr(), ra.capacity());
        // SAFETY: `wipe_tape_buffers` wrote zeros across all `rw_cap` words of `rw` at `rw_ptr`.
        let raw_rw = unsafe { std::slice::from_raw_parts(rw_ptr, rw_cap) };
        // SAFETY: `wipe_tape_buffers` wrote zeros across all `ra_cap` bytes of `ra` at `ra_ptr`.
        let raw_ra = unsafe { std::slice::from_raw_parts(ra_ptr, ra_cap) };
        assert!(raw_rw.iter().all(|&w| w == 0));
        assert!(raw_ra.iter().all(|&b| b == 0));
    }

    #[test]
    #[allow(unsafe_code)]
    fn wipe_guard_and_meta_zeroize_link_pill_and_color_strings() {
        use std::cell::Cell;

        struct Spy<'a>(&'a Cell<bool>);
        impl super::Wipe for Spy<'_> {
            fn wipe(&mut self) {
                self.0.set(true);
            }
        }

        let dropped_wiped = Cell::new(false);
        drop(super::WipeGuard::new(Spy(&dropped_wiped)));
        assert!(dropped_wiped.get(), "WipeGuard must wipe on drop");

        let kept_wiped = Cell::new(false);
        let _ = super::WipeGuard::new(Spy(&kept_wiped)).into_inner();
        assert!(!kept_wiped.get(), "WipeGuard::into_inner must disarm wipe");

        let mut meta = crate::history::Meta {
            anchor: 0,
            focus: 0,
            secondary: crate::SharedSlice::EMPTY,
            marks: crate::SharedSlice::from_vec(vec![
                crate::MarkRange::new(0..1, crate::Mark::Link("https://secret.example/tok".into())),
                crate::MarkRange::new(1..2, crate::Mark::Pill("pill-secret-token".into())),
                crate::MarkRange::new(2..3, crate::Mark::Color("#abcdef".into())),
            ]),
            blocks: crate::SparseBlocks::from_dense(&[]),
            soft_breaks: crate::SharedSlice::EMPTY,
        };
        let spans: Vec<(*const u8, usize)> = meta
            .marks
            .iter()
            .map(|r| match &r.mark {
                crate::Mark::Link(s) | crate::Mark::Pill(s) | crate::Mark::Color(s) => {
                    assert!(s.capacity() > 0);
                    (s.as_ptr(), s.capacity())
                }
                _ => unreachable!(),
            })
            .collect();
        super::Wipe::wipe(&mut meta);
        for (r, (ptr, cap)) in meta.marks.iter().zip(spans) {
            let s = match &r.mark {
                crate::Mark::Link(s) | crate::Mark::Pill(s) | crate::Mark::Color(s) => s,
                _ => unreachable!(),
            };
            assert!(s.is_empty());
            assert_eq!((s.as_ptr(), s.capacity()), (ptr, cap));
            // SAFETY: `Wipe::wipe` zeroed all `cap` bytes of `s`'s still-live allocation.
            let raw = unsafe { std::slice::from_raw_parts(ptr, cap) };
            assert!(raw.iter().all(|&b| b == 0));
        }

        // End-to-end: rejected payload with link/pill/color marks leaves history untouched.
        let bad = r##"{"v":2,"d":"abc","undo":[{"at":0,"r":"","i":"abc","bl":0,"al":3,"b":{"a":0,"f":0,"m":[[0,1,["l","https://secret.example"]],[1,2,["p","pill-1"]],[2,3,["fg","#112233"]]],"k":[],"s":[]},"a":{"a":3,"f":3,"m":[],"k":[],"s":[]}}],"redo":[]}"##;
        let mut target = TextEdit::new("abc");
        assert!(!target.restore_history_json_str(bad));
        assert_eq!(target.history_len(), (0, 0));
    }

    #[test]
    fn restore_history_json_rejects_mismatched_single_hunk_lengths() {
        let bad_undo_bl = r#"{"v":2,"d":"ab","undo":[{"at":1,"r":"","i":"b","bl":999,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
        let bad_redo_al = r#"{"v":2,"d":"a","undo":[],"redo":[{"at":1,"r":"","i":"b","bl":1,"al":999,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}]}"#;
        let bad_at = r#"{"v":2,"d":"ab","undo":[{"at":5,"r":"","i":"b","bl":1,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
        let mut undo_target = TextEdit::new("ab");
        assert!(!undo_target.restore_history_json_str(bad_undo_bl));
        assert!(!undo_target.restore_history_json_str(bad_at));
        assert_eq!(undo_target.history_len(), (0, 0));

        let mut redo_target = TextEdit::new("a");
        assert!(!redo_target.restore_history_json_str(bad_redo_al));
        assert_eq!(redo_target.history_len(), (0, 0));

        let valid = r#"{"v":2,"d":"ab","undo":[{"at":1,"r":"","i":"b","bl":1,"al":2,"b":{"a":1,"f":1,"m":[],"k":[],"s":[]},"a":{"a":2,"f":2,"m":[],"k":[],"s":[]}}],"redo":[]}"#;
        assert!(undo_target.restore_history_json_str(valid));
        assert!(!undo_target.restore_history_json_str(bad_undo_bl));
        assert_eq!(undo_target.history_len(), (1, 0));
        undo_target.undo();
        assert_eq!(undo_target.text, "a");
        undo_target.redo();
        assert_eq!(undo_target.text, "ab");
    }
}
