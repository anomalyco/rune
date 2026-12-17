//! JSON serialization and validation for [`TextEdit`] undo/redo history (`history_json`,
//! `restore_history_json`, `restore_history_json_str`). Version 2 stores each step's text diff
//! and metadata; version 1 stored full document snapshots and is still accepted on restore.

use rune_json::{Value, json};

use super::*;
use crate::history::{Change, History, Hunk, Meta, Snapshot, shared, shift_offset, update_delta};

const HISTORY_FORMAT: u64 = 2;

/// A stored step and the block-line counts of its before and after sides (`None` when unstated).
type Step = (Change, [Option<usize>; 2]);
/// A restored document and its undo and redo steps.
type Parsed = (Zeroizing<String>, Vec<Step>, Vec<Step>);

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
        if self.secure || self.group.is_open() {
            return false;
        }
        let read = match v["v"].as_u64() {
            Some(2) => read_v2,
            Some(1) => read_v1,
            _ => return false,
        };
        let Some((mut doc, undo_parsed, redo_parsed)) = read(v) else {
            return false;
        };
        if !chain_holds(&doc, &undo_parsed, &redo_parsed) {
            return false;
        }
        let mut undo: Vec<Change> = undo_parsed.into_iter().map(|p| p.0).collect();
        let mut redo: Vec<Change> = redo_parsed.into_iter().map(|p| p.0).collect();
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
                return false;
            }
            redo.clear();
            // `doc` is not read again: move its buffer instead of copying the document. `Wiped`
            // wipes it on drop as `Zeroizing` would have.
            let stored = Snapshot::from_text_and_meta(Arc::new(Wiped(std::mem::take(&mut *doc))), last);
            undo.push(Change::between(&stored, &now));
        }
        let mut h = History::default();
        (h.undo, h.redo) = (undo.into(), redo);
        h.bytes = h.undo.iter().chain(h.redo.iter()).map(Change::bytes).sum();
        h.trim();
        self.history = Arc::new(h);
        true
    }

    /// Parses `json` and restores it with [`TextEdit::restore_history_json`]. Returns `false`
    /// without altering the field's history when `json` is not valid JSON or is rejected by
    /// [`TextEdit::restore_history_json`].
    pub fn restore_history_json_str(&mut self, json: &str) -> bool {
        rune_json::parse_owned(json)
            .ok()
            .is_some_and(|v| self.restore_history_json(&v))
    }
}

/// Maps every item of the JSON array `v`; `None` when `v` isn't an array or an item doesn't map.
fn each<T>(v: &Value, f: impl FnMut(&Value) -> Option<T>) -> Option<Vec<T>> {
    v.as_array()?.iter().map(f).collect()
}

/// A JSON number as a `usize` offset or length.
fn index(v: &Value) -> Option<usize> {
    v.as_u64().and_then(|n| usize::try_from(n).ok())
}

/// Version 2: the document as written, and each step's change.
fn read_v2(v: &Value) -> Option<Parsed> {
    let doc = Zeroizing::new(v["d"].as_str()?.to_owned());
    let read = |key: &str| each(&v[key], change_from);
    Some((doc, read("undo")?, read("redo")?))
}

/// Version 1: each step the document before and after it; the document as written is the
/// newest undo step's after (or the next redo step's before).
fn read_v1(v: &Value) -> Option<Parsed> {
    let pair = |c: &Value| Some((snapshot_from(&c["b"])?, snapshot_from(&c["a"])?));
    let (undo, redo) = (each(&v["undo"], pair)?, each(&v["redo"], pair)?);
    let (after, before) = (undo.last().map(|c| &c.1), redo.last().map(|c| &c.0));
    let doc = Zeroizing::new(after.or(before)?.text.as_str().to_owned());
    let wrap = |(b, a): &(Snapshot, Snapshot)| (Change::between(b, a), [None; 2]);
    let undo = undo.iter().map(wrap).collect();
    Some((doc, undo, redo.iter().map(wrap).collect()))
}

/// Whether `undo` leads back from `doc` step by step, and `redo` forward, every offset on a
/// character boundary of the document it's in.
fn chain_holds(doc: &str, undo: &[Step], redo: &[Step]) -> bool {
    let mut text = String::with_capacity(doc.len());
    let walks = [(undo, true), (redo, false)];
    let holds = walks.into_iter().all(|(steps, back)| {
        text.clear();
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
                text.replace_range(c.at..c.at + texts[from].len(), texts[to]);
            } else {
                let next_text = c.apply_to(&text, back);
                wipe(&mut text);
                text = next_text;
            }
            meta_holds(metas[to], k[to], &text)
        })
    });
    wipe(&mut text);
    holds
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

fn change_from(v: &Value) -> Option<Step> {
    if !v.is_object() {
        return None;
    }
    let (before, before_k_len) = meta_from(&v["b"])?;
    let (after, after_k_len) = meta_from(&v["a"])?;
    let lens = [index(&v["bl"])?, index(&v["al"])?];
    let (at, removed, inserted, extra) = if let Some(raw_hunks) = v.get("h") {
        if v.get("at").is_some() || v.get("r").is_some() || v.get("i").is_some() {
            return None;
        }
        let items = raw_hunks.as_array()?;
        if items.is_empty() {
            return None;
        }
        let mut parsed = Vec::with_capacity(items.len());
        let mut prev_end: Option<usize> = None;
        let mut delta = 0isize;
        for item in items {
            let arr = item.as_array()?;
            if arr.len() != 3 {
                return None;
            }
            let at = index(&arr[0])?;
            let rem = arr[1].as_str()?;
            let ins = arr[2].as_str()?;
            if rem == ins {
                return None;
            }
            if let Some(prev) = prev_end && at <= prev {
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
            parsed.push(Hunk { at, removed: shared(rem), inserted: shared(ins) });
        }
        if shift_offset(lens[0], delta) != Some(lens[1]) {
            return None;
        }
        let mut iter = parsed.into_iter();
        let first = iter.next()?;
        (first.at, first.removed, first.inserted, iter.collect())
    } else {
        (index(&v["at"])?, shared(v["r"].as_str()?), shared(v["i"].as_str()?), Vec::new())
    };
    let change = Change { at, removed, inserted, extra, lens, before, after, shifts: Vec::new() };
    Some((change, [before_k_len, after_k_len]))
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
fn meta_from(v: &Value) -> Option<(Meta, Option<usize>)> {
    let marks = each(&v["m"], |m| {
        let (start, end) = (index(&m[0])?, index(&m[1])?);
        let mark = match (&m[2], m[2][0].as_str(), m[2][1].as_str()) {
            (k, _, _) if k == "b" => Mark::Bold,
            (k, _, _) if k == "i" => Mark::Italic,
            (k, _, _) if k == "u" => Mark::Underline,
            (k, _, _) if k == "s" => Mark::Strike,
            (k, _, _) if k == "c" => Mark::Code,
            (_, Some("l"), Some(url)) => Mark::Link(url.to_owned()),
            (_, Some("p"), Some(id)) => Mark::Pill(id.to_owned()),
            (_, Some("fg"), Some(hex)) => Mark::Color(crate::html::normalize_hex(hex)?),
            _ => return None,
        };
        Some(MarkRange { start, end, mark })
    })?;
    let k_len = v["k"].as_array().map(<[Value]>::len).filter(|&n| n > 0);
    let list = |l: u64| (l as u8).min(MAX_LIST_LEVEL);
    let blocks_dense = each(&v["k"], |b| {
        match (b.as_str(), b[0].as_str(), b[1].as_u64()) {
            (Some("p"), ..) => Some(Block::Paragraph),
            (Some("q"), ..) => Some(Block::Quote),
            (Some("c"), ..) => Some(Block::Code),
            (Some("r"), ..) => Some(Block::Rule),
            (_, Some("b"), Some(l)) => Some(Block::Bullet(list(l))),
            (_, Some("n"), Some(l)) => Some(Block::Numbered(list(l))),
            (_, Some("h"), Some(l)) => Some(Block::Heading((l as u8).clamp(1, MAX_HEADING_LEVEL))),
            _ => None,
        }
    })?;
    let soft_breaks = each(&v["s"], |n| n.as_u64().and_then(|n| u32::try_from(n).ok()))?;
    let secondary = match v.get("sc") {
        None | Some(Value::Null) => Vec::new(),
        Some(sc) => each(sc, |pair| Some((index(&pair[0])?, index(&pair[1])?)))?,
    };
    let meta = Meta {
        anchor: index(&v["a"])?,
        focus: index(&v["f"])?,
        secondary: SharedSlice::from_vec(secondary),
        marks: SharedSlice::from_vec(marks),
        blocks: SparseBlocks::from_dense(&blocks_dense),
        soft_breaks: SharedSlice::from_vec(soft_breaks),
    };
    Some((meta, k_len))
}

/// A version-1 snapshot, when every offset in it is on a character boundary of its text.
fn snapshot_from(v: &Value) -> Option<Snapshot> {
    let text = v["t"].as_str()?.to_owned();
    let (m, k_len) = meta_from(v)?;
    meta_holds(&m, k_len, &text).then(|| Snapshot::from_text_and_meta(Arc::new(Wiped(text)), m))
}

#[cfg(test)]
mod tests {
    use crate::TextEdit;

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
}
