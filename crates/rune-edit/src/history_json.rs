//! JSON serialization and validation for [`TextEdit`] undo/redo history (`history_json` /
//! `restore_history_json`). Version 2 stores each step's text diff and metadata; version 1
//! stored full document snapshots and is still accepted on restore.

use super::*;
use crate::history::{Change, History, Meta, Run, Snapshot, shared};

const HISTORY_FORMAT: u64 = 2;

struct ParsedChange {
    change: Change,
    before_k_len: Option<usize>,
    after_k_len: Option<usize>,
}

impl TextEdit {
    /// The undo and redo history as JSON, for an app to keep past a restart and give back with
    /// [`TextEdit::restore_history_json`]: the document's text as it is, and the newest steps,
    /// at most `max_steps` of them and about `max_bytes` of changes between them (each step the
    /// text it replaced and the selection, marks and blocks either side). The newest undo step
    /// is always there, however large. `None` for a secure field, which records nothing, and for
    /// an empty history.
    pub fn history_json(&self, max_steps: usize, max_bytes: usize) -> Option<serde_json::Value> {
        if self.secure || (self.history.undo.is_empty() && self.history.redo.is_empty()) {
            return None;
        }
        let any_styled = self
            .history
            .undo
            .iter()
            .chain(self.history.redo.iter())
            .any(|c| !c.before.blocks.is_empty() || !c.after.blocks.is_empty());
        let doc_lines = if any_styled { 1 + count_newlines(self.text.as_bytes()) } else { 0 };
        let (mut steps, mut bytes) = (0usize, 0usize);
        let step_before_lines = |after_l: usize, c: &Change| {
            if any_styled {
                after_l
                    .saturating_add(count_newlines(c.removed.as_bytes()))
                    .saturating_sub(count_newlines(c.inserted.as_bytes()))
            } else {
                0
            }
        };
        // The newest undo step first: it's the way back from what was done last.
        let mut undo_lines = doc_lines;
        let newest = self.history.undo.back().map(|c| {
            let after_l = undo_lines;
            let before_l = step_before_lines(after_l, c);
            undo_lines = before_l;
            steps += 1;
            bytes = bytes.saturating_add(change_json_bytes(c, before_l, after_l));
            change_json(c, before_l, after_l)
        });
        let mut fits = |c: &Change, before_l: usize, after_l: usize| {
            steps += 1;
            bytes = bytes.saturating_add(change_json_bytes(c, before_l, after_l));
            steps <= max_steps && bytes <= max_bytes
        };
        let mut redo_lines = doc_lines;
        let mut redo = Vec::with_capacity(self.history.redo.len());
        for c in self.history.redo.iter().rev() {
            let before_l = redo_lines;
            let after_l = if any_styled {
                redo_lines
                    .saturating_add(count_newlines(c.inserted.as_bytes()))
                    .saturating_sub(count_newlines(c.removed.as_bytes()))
            } else {
                0
            };
            if !fits(c, before_l, after_l) {
                break;
            }
            redo_lines = after_l;
            redo.push(change_json(c, before_l, after_l));
        }
        let older = self.history.undo.len().saturating_sub(1);
        let mut undo = Vec::with_capacity(older + usize::from(newest.is_some()));
        for c in self.history.undo.iter().take(older).rev() {
            let after_l = undo_lines;
            let before_l = step_before_lines(after_l, c);
            if !fits(c, before_l, after_l) {
                break;
            }
            undo_lines = before_l;
            undo.push(change_json(c, before_l, after_l));
        }
        undo.reverse();
        undo.extend(newest);
        redo.reverse();
        Some(serde_json::json!({ "v": HISTORY_FORMAT, "d": self.text.as_str(), "undo": undo, "redo": redo }))
    }

    /// Takes back a history [`TextEdit::history_json`] wrote, when it leads to this document.
    /// A history stored a few keystrokes before the document was (an app stores it less often
    /// than the text) gets one more step, from the document it was stored with to this one, so
    /// the first undo goes back to where the stored history stood. Anything that doesn't fit (a
    /// step whose text or offsets aren't in its document) is left out and the field keeps no
    /// history. Reads version 1 too. Returns whether it was taken.
    pub fn restore_history_json(&mut self, v: &serde_json::Value) -> bool {
        if self.secure || self.group.is_open() {
            return false;
        }
        let Some((doc, undo_parsed, redo_parsed)) = (match v["v"].as_u64() {
            Some(2) => read_v2(v),
            Some(1) => read_v1(v),
            _ => None,
        }) else {
            return false;
        };
        if !chain_holds(&doc, &undo_parsed, &redo_parsed) {
            return false;
        }
        let mut undo: Vec<Change> = undo_parsed.into_iter().map(|p| p.change).collect();
        let mut redo: Vec<Change> = redo_parsed.into_iter().map(|p| p.change).collect();
        self.sync_invariants();
        let now = self.snapshot_now();
        let same = |m: &Meta| {
            *doc == now.text.as_str()
                && m.marks == now.marks
                && m.blocks == now.blocks
                && m.soft_breaks == now.soft_breaks
        };
        let leads_here = undo
            .last()
            .map(|c| &c.after)
            .or_else(|| redo.last().map(|c| &c.before))
            .is_some_and(same);
        if !leads_here {
            let Some(last) = undo.last().map(|c| c.after.clone()) else {
                return false;
            };
            if *doc == now.text.as_str() {
                return false;
            }
            redo.clear();
            let stored = Snapshot::from_text_and_meta(Arc::new(Wiped(doc.to_string())), last);
            undo.push(Change::between(&stored, &now));
        }
        let mut h = History { undo: undo.into(), redo, bytes: 0, trim_after_bytes: 0, run: Run::Closed };
        h.bytes = h.undo.iter().chain(h.redo.iter()).map(Change::bytes).sum();
        h.trim();
        self.history = Arc::new(h);
        true
    }
}

/// Version 2: the document as written, and each step's change.
fn read_v2(v: &serde_json::Value) -> Option<(Zeroizing<String>, Vec<ParsedChange>, Vec<ParsedChange>)> {
    let doc = Zeroizing::new(v["d"].as_str()?.to_owned());
    let read = |key: &str| -> Option<Vec<ParsedChange>> {
        v[key].as_array()?.iter().map(change_from).collect()
    };
    Some((doc, read("undo")?, read("redo")?))
}

/// Version 1: each step the document before and after it; the document as written is the
/// newest undo step's after (or the next redo step's before).
fn read_v1(v: &serde_json::Value) -> Option<(Zeroizing<String>, Vec<ParsedChange>, Vec<ParsedChange>)> {
    let read = |key: &str| -> Option<Vec<(Snapshot, Snapshot)>> {
        v[key]
            .as_array()?
            .iter()
            .map(|c| Some((snapshot_from(&c["b"])?, snapshot_from(&c["a"])?)))
            .collect()
    };
    let (undo, redo) = (read("undo")?, read("redo")?);
    let doc = undo.last().map(|c| &c.1).or_else(|| redo.last().map(|c| &c.0))?.text.as_str().to_owned();
    let wrap = |(b, a): &(Snapshot, Snapshot)| ParsedChange {
        change: Change::between(b, a),
        before_k_len: None,
        after_k_len: None,
    };
    Some((Zeroizing::new(doc), undo.iter().map(wrap).collect(), redo.iter().map(wrap).collect()))
}

/// Whether `undo` leads back from `doc` step by step, and `redo` forward, every offset on a
/// character boundary of the document it's in.
fn chain_holds(doc: &str, undo: &[ParsedChange], redo: &[ParsedChange]) -> bool {
    let mut text = doc.to_owned();
    for p in undo.iter().rev() {
        let c = &p.change;
        if !c.leads_to(&text, true) || !meta_holds(&c.after, p.after_k_len, &text) {
            return false;
        }
        text.replace_range(c.at..c.at + c.inserted.len(), &c.removed);
        if !meta_holds(&c.before, p.before_k_len, &text) {
            return false;
        }
    }
    text.clear();
    text.push_str(doc);
    for p in redo.iter().rev() {
        let c = &p.change;
        if !c.leads_to(&text, false) || !meta_holds(&c.before, p.before_k_len, &text) {
            return false;
        }
        text.replace_range(c.at..c.at + c.removed.len(), &c.inserted);
        if !meta_holds(&c.after, p.after_k_len, &text) {
            return false;
        }
    }
    text.zeroize();
    true
}

/// Whether `m`'s offsets are on character boundaries of `text`, its blocks one a line (or
/// none) and its soft breaks inside it.
fn meta_holds(m: &Meta, k_len: Option<usize>, text: &str) -> bool {
    let at = |n: usize| text.is_char_boundary(n);
    let lines = 1 + count_newlines(text.as_bytes());
    at(m.anchor)
        && at(m.focus)
        && m.secondary.iter().all(|&(a, f)| at(a) && at(f))
        && m.marks.iter().all(|r| at(r.start) && at(r.end) && r.start < r.end)
        && k_len.is_none_or(|n| n == lines)
        && m.blocks.fits_lines(lines)
        && m.soft_breaks.iter().all(|&n| n > 0 && (n as usize) < lines)
}

/// Serialized byte budget estimate for one JSON history step.
/// JSON does not share `Arc` buffers across `before`/`after` and expands non-empty `SparseBlocks`
/// into dense per-line `"k"` arrays (`"p",` is at least 4 bytes per line).
fn change_json_bytes(c: &Change, before_lines: usize, after_lines: usize) -> usize {
    let meta_cost = |m: &Meta, lines: usize| {
        let blocks = if m.blocks.is_empty() { 0 } else { lines.saturating_mul(4) };
        m.secondary
            .bytes()
            .saturating_add(m.marks.bytes())
            .saturating_add(m.soft_breaks.bytes())
            .saturating_add(blocks)
    };
    c.removed
        .len()
        .saturating_add(c.inserted.len())
        .saturating_add(meta_cost(&c.before, before_lines))
        .saturating_add(meta_cost(&c.after, after_lines))
}

fn change_json(c: &Change, before_lines: usize, after_lines: usize) -> serde_json::Value {
    serde_json::json!({
        "at": c.at,
        "r": c.removed.as_str(),
        "i": c.inserted.as_str(),
        "bl": c.lens[0],
        "al": c.lens[1],
        "b": meta_json(&c.before, before_lines),
        "a": meta_json(&c.after, after_lines),
    })
}

fn change_from(v: &serde_json::Value) -> Option<ParsedChange> {
    let n = |k: &str| v[k].as_u64().and_then(|n| usize::try_from(n).ok());
    let (before, before_k_len) = meta_from(&v["b"])?;
    let (after, after_k_len) = meta_from(&v["a"])?;
    Some(ParsedChange {
        change: Change {
            at: n("at")?,
            removed: shared(v["r"].as_str()?),
            inserted: shared(v["i"].as_str()?),
            lens: [n("bl")?, n("al")?],
            before,
            after,
            shifts: Vec::new(),
        },
        before_k_len,
        after_k_len,
    })
}

fn block_json(b: Block) -> serde_json::Value {
    match b {
        Block::Paragraph => serde_json::json!("p"),
        Block::Quote => serde_json::json!("q"),
        Block::Code => serde_json::json!("c"),
        Block::Rule => serde_json::json!("r"),
        Block::Bullet(l) => serde_json::json!(["b", l]),
        Block::Numbered(l) => serde_json::json!(["n", l]),
        Block::Heading(l) => serde_json::json!(["h", l]),
    }
}

fn meta_json(m: &Meta, lines: usize) -> serde_json::Value {
    let marks: Vec<_> = m
        .marks
        .iter()
        .map(|m| {
            let kind = match &m.mark {
                Mark::Bold => serde_json::json!("b"),
                Mark::Italic => serde_json::json!("i"),
                Mark::Underline => serde_json::json!("u"),
                Mark::Strike => serde_json::json!("s"),
                Mark::Code => serde_json::json!("c"),
                Mark::Link(url) => serde_json::json!(["l", url]),
                Mark::Pill(id) => serde_json::json!(["p", id]),
                Mark::Color(hex) => serde_json::json!(["fg", hex]),
            };
            serde_json::json!([m.start, m.end, kind])
        })
        .collect();
    let blocks: Vec<_> = if m.blocks.is_empty() {
        Vec::new()
    } else {
        m.blocks.to_dense(lines).into_iter().map(block_json).collect()
    };
    let mut out = serde_json::json!({
        "a": m.anchor,
        "f": m.focus,
        "m": marks,
        "k": blocks,
        "s": m.soft_breaks.as_slice(),
    });
    if !m.secondary.is_empty() {
        out["sc"] = serde_json::json!(m.secondary.as_slice());
    }
    out
}

/// A stored document's selection, marks, blocks and soft breaks, as numbers: `meta_holds`
/// checks them against the text they're for.
fn meta_from(v: &serde_json::Value) -> Option<(Meta, Option<usize>)> {
    let n = |n: &serde_json::Value| n.as_u64().and_then(|n| usize::try_from(n).ok());
    let marks = v["m"]
        .as_array()?
        .iter()
        .map(|m| {
            let (start, end) = (n(&m[0])?, n(&m[1])?);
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
        })
        .collect::<Option<Vec<_>>>()?;
    let k_arr = v["k"].as_array()?;
    let k_len = (!k_arr.is_empty()).then_some(k_arr.len());
    let blocks_dense = k_arr
        .iter()
        .map(|b| match (b.as_str(), b[0].as_str(), b[1].as_u64()) {
            (Some("p"), ..) => Some(Block::Paragraph),
            (Some("q"), ..) => Some(Block::Quote),
            (Some("c"), ..) => Some(Block::Code),
            (Some("r"), ..) => Some(Block::Rule),
            (_, Some("b"), Some(l)) => Some(Block::Bullet((l as u8).min(MAX_LIST_LEVEL))),
            (_, Some("n"), Some(l)) => Some(Block::Numbered((l as u8).min(MAX_LIST_LEVEL))),
            (_, Some("h"), Some(l)) => Some(Block::Heading((l as u8).clamp(1, MAX_HEADING_LEVEL))),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let soft_breaks = v["s"]
        .as_array()?
        .iter()
        .map(|n| n.as_u64().and_then(|n| u32::try_from(n).ok()))
        .collect::<Option<Vec<_>>>()?;
    let secondary = match v.get("sc") {
        None | Some(serde_json::Value::Null) => Vec::new(),
        Some(sc) => sc
            .as_array()?
            .iter()
            .map(|pair| Some((n(&pair[0])?, n(&pair[1])?)))
            .collect::<Option<Vec<_>>>()?,
    };
    Some((
        Meta {
            anchor: n(&v["a"])?,
            focus: n(&v["f"])?,
            secondary: SharedSlice::from_vec(secondary),
            marks: SharedSlice::from_vec(marks),
            blocks: SparseBlocks::from_dense(&blocks_dense),
            soft_breaks: SharedSlice::from_vec(soft_breaks),
        },
        k_len,
    ))
}

/// A version-1 snapshot, when every offset in it is on a character boundary of its text.
fn snapshot_from(v: &serde_json::Value) -> Option<Snapshot> {
    let text = v["t"].as_str()?.to_owned();
    let (m, k_len) = meta_from(v)?;
    if !meta_holds(&m, k_len, &text) {
        return None;
    }
    Some(Snapshot::from_text_and_meta(Arc::new(Wiped(text)), m))
}
