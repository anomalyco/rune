//! Incremental pre-parse input transforms ([`InputTransform`], [`InputEdit`]) with raw source-byte
//! offset remapping and safe streaming prefix cuts.

use std::any::TypeId;
use std::fmt;
use std::hash::Hash;
use std::ops::Range;
use std::rc::Rc;

use super::cache::contains_ref_def;
use super::memo::PairHasher;
use super::{Block, BlockMap, Cut, Dialect, Markdown, ParsedDoc, SpanMap, parse_doc_with};

/// A replacement of a raw UTF-8 byte range returned by an [`InputTransform`].
///
/// `range` is a byte range into the raw slice passed to the transform closure (the whole document
/// on a full parse, or only the unsettled tail starting at the last settled top-level block line
/// during an incremental append). An empty range (`at..at`) inserts `replacement` at `at`; an
/// empty `replacement` deletes `range`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InputEdit {
    /// UTF-8 byte range inside the raw slice passed to the transform closure.
    pub range: Range<usize>,
    /// Replacement Markdown or plain text written in place of `range`.
    pub replacement: String,
}

impl InputEdit {
    /// Replaces `range` in the raw input slice with `replacement`.
    pub fn new(range: Range<usize>, replacement: impl Into<String>) -> Self {
        Self { range, replacement: replacement.into() }
    }

    /// Inserts `text` at raw byte offset `at` without removing raw bytes.
    pub fn insert(at: usize, text: impl Into<String>) -> Self {
        Self { range: at..at, replacement: text.into() }
    }

    /// Deletes `range` from the raw input slice.
    pub fn delete(range: Range<usize>) -> Self {
        Self { range, replacement: String::new() }
    }
}

type TransformFn = dyn Fn(&str) -> Vec<InputEdit>;

/// A reusable pre-parse Markdown input transform for [`Markdown::input_transform`],
/// [`parse_with_transform`], [`parse_cached_with_transform`](super::parse_cached_with_transform),
/// [`find_with_transform`](super::find_with_transform), and
/// [`Rendered::new_with_transform`](super::Rendered::new_with_transform).
///
/// The closure receives a raw Markdown slice and returns structured [`InputEdit`]s describing how
/// to rewrite it before `pulldown-cmark` parses it. While streaming (and on append-only growth),
/// `rune-kit` invokes the closure only on the unsettled tail starting at the last safe top-level
/// block boundary, reusing settled parsed blocks, digests, source maps, and chunk summaries in
/// place without retaining or copying a full transformed prefix string.
///
/// Because edits are keyed to raw bytes, `rune-kit` maps every parsed `BlockMap` / `SpanMap`,
/// block start offset ([`Markdown::block_keys`]), task checkbox offset ([`Markdown::on_task`]),
/// and search/highlight range ([`find_with_transform`](super::find_with_transform),
/// [`Markdown::highlights`]) back to the original un-transformed source bytes, while
/// [`Markdown::copy_source`] continues copying the raw source verbatim.
///
/// Call [`Self::key`] with a hashable digest of any external state the closure depends on (such
/// as an image-admission policy revision or normalization flags) so changing that state never
/// reuses stale cached blocks.
///
/// Edits are applied in ascending `range.start` order (keeping the earlier returned edit on ties).
/// Out-of-bounds, reversed, non-UTF-8-boundary, no-op, and overlapping edits are ignored;
/// returning no effective edits takes a zero-allocation identity path.
///
/// ```
/// # use rune_kit_core::{InputEdit, InputTransform, Kit, Markdown};
/// # let kit = Kit::neutral(true);
/// let policy_rev = 1u64;
/// let transform = InputTransform::new(|slice| {
///     slice
///         .match_indices("![blocked](https://example.com/x.png)")
///         .map(|(at, m)| InputEdit::new(at..at + m.len(), "[image: blocked]"))
///         .collect()
/// })
/// .key(policy_rev);
/// let _view = Markdown::new("See ![blocked](https://example.com/x.png) inline.")
///     .streaming(true)
///     .input_transform(transform)
///     .build(&kit);
/// ```
#[derive(Clone)]
pub struct InputTransform {
    id: (u64, u64),
    f: Rc<TransformFn>,
}

impl InputTransform {
    /// Creates an [`InputTransform`] from a closure returning raw-byte [`InputEdit`]s.
    ///
    /// Cache entries are disambiguated by `F`'s concrete [`TypeId`]. If `f` reads external policy
    /// or configuration state that can vary across calls with the same closure type, chain
    /// [`Self::key`].
    pub fn new<F>(f: F) -> Self
    where
        F: Fn(&str) -> Vec<InputEdit> + 'static,
    {
        let mut h = PairHasher::new();
        TypeId::of::<F>().hash(&mut h);
        Self { id: h.finish128(), f: Rc::new(f) }
    }

    /// Disambiguates this transform's cached parses from other instances of the same closure type:
    /// pass everything the closure's output depends on besides the input slice (for example, an
    /// image-admission version, feature flags, or theme policy revision).
    pub fn key(mut self, key: impl Hash) -> Self {
        let mut h = PairHasher::new();
        self.id.hash(&mut h);
        key.hash(&mut h);
        self.id = h.finish128();
        self
    }

    pub(super) const fn id(&self) -> (u64, u64) {
        self.id
    }

    pub(super) fn apply(&self, raw: &str) -> Transformed {
        apply_edits(raw, (self.f)(raw))
    }

    pub(super) fn is_identity(&self, raw: &str) -> bool {
        matches!(self.apply(raw), Transformed::Identity)
    }
}

impl fmt::Debug for InputTransform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputTransform").field("id", &self.id).finish()
    }
}

impl Markdown {
    /// Applies a reusable pre-parse [`InputTransform`] before parsing this document.
    ///
    /// With [`Self::streaming`]`(true)` (and on append-only growth in the parse cache), the
    /// transform runs only on the unsettled tail from the last safe top-level block boundary while
    /// earlier settled blocks are reused unchanged. Source byte offsets (`highlights`,
    /// `block_keys`, `on_task`, `copy_source`, and [`find_with_transform`](super::find_with_transform))
    /// remain aligned to the raw source passed to [`Markdown::new`].
    pub fn input_transform(mut self, transform: InputTransform) -> Self {
        self.input_transform = Some(transform);
        self
    }
}

/// Parses `src` into blocks under `dialect` after applying `transform` (uncached).
pub fn parse_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Vec<Block> {
    match transform.apply(src) {
        Transformed::Identity => parse_doc_with(src, dialect).0,
        Transformed::Edited { text, .. } => parse_doc_with(&text, dialect).0,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AppliedEdit {
    pub(super) raw: Range<usize>,
    pub(super) out: Range<usize>,
}

pub(super) enum Transformed {
    Identity,
    Edited { text: String, edits: Vec<AppliedEdit> },
}

fn apply_edits(raw: &str, mut edits: Vec<InputEdit>) -> Transformed {
    edits.retain(|e| {
        e.range.start <= e.range.end
            && e.range.end <= raw.len()
            && raw.is_char_boundary(e.range.start)
            && raw.is_char_boundary(e.range.end)
            && !(e.range.is_empty() && e.replacement.is_empty())
            && raw.get(e.range.clone()) != Some(e.replacement.as_str())
    });
    if edits.is_empty() {
        return Transformed::Identity;
    }
    if !edits.is_sorted_by_key(|e| e.range.start) {
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_unstable_by(|&a, &b| {
            edits[a]
                .range
                .start
                .cmp(&edits[b].range.start)
                .then_with(|| a.cmp(&b))
        });
        for start in 0..order.len() {
            let mut cur = start;
            while order[cur] != start {
                let next = order[cur];
                order[cur] = cur;
                edits.swap(cur, next);
                cur = next;
            }
            order[cur] = cur;
        }
    }

    let mut text = String::with_capacity(raw.len());
    let mut applied: Vec<AppliedEdit> = Vec::with_capacity(edits.len());
    let mut raw_pos = 0usize;
    for e in edits {
        if e.range.start < raw_pos {
            continue;
        }
        text.push_str(&raw[raw_pos..e.range.start]);
        let out_start = text.len();
        text.push_str(&e.replacement);
        let out_end = text.len();
        raw_pos = e.range.end;
        if e.range.is_empty()
            && let Some(prev) = applied.last_mut()
            && prev.raw == e.range
        {
            prev.out.end = out_end;
        } else if out_start == out_end
            && let Some(prev) = applied.last_mut()
            && prev.out.is_empty()
            && prev.raw.end == e.range.start
        {
            prev.raw.end = e.range.end;
        } else {
            applied.push(AppliedEdit { raw: e.range, out: out_start..out_end });
        }
    }
    if applied.is_empty() {
        return Transformed::Identity;
    }
    text.push_str(&raw[raw_pos..]);
    Transformed::Edited { text, edits: applied }
}

/// Parses `raw` (a slice starting at byte `base_raw` in the full raw document) with optional
/// `transform`, returning every source offset (`maps`, `tasks`, `starts`, `cuts`) already in full
/// raw-document byte coordinates plus whether `pulldown-cmark` registered any link reference
/// definition.
///
/// When `bail_on_ref_def` is `true`, returns `None` before invoking `parse` if `transform`
/// introduces a candidate link reference definition, or after `parse` if `pulldown-cmark`
/// registers one, so the caller falls back cleanly to a whole-document parse.
pub(super) fn parse_slice(
    raw: &str,
    base_raw: usize,
    dialect: Dialect,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    transform: Option<&InputTransform>,
    bail_on_ref_def: bool,
) -> Option<(ParsedDoc, bool, bool, Option<usize>)> {
    let Some(transform) = transform else {
        let (doc, has_ref_def, patch_start) = parse(raw, dialect);
        if bail_on_ref_def && has_ref_def {
            return None;
        }
        return Some((shift_doc(doc, base_raw), has_ref_def, false, patch_start.map(|at| base_raw + at)));
    };
    match transform.apply(raw) {
        Transformed::Identity => {
            let (doc, has_ref_def, patch_start) = parse(raw, dialect);
            if bail_on_ref_def && has_ref_def {
                return None;
            }
            Some((shift_doc(doc, base_raw), has_ref_def, false, patch_start.map(|at| base_raw + at)))
        }
        Transformed::Edited { text, edits } => {
            if bail_on_ref_def && contains_ref_def(text.as_bytes()) {
                return None;
            }
            let (doc, has_ref_def, _) = parse(&text, dialect);
            if bail_on_ref_def && has_ref_def {
                return None;
            }
            Some((remap_parsed_doc(doc, raw, text.len(), &edits, base_raw), has_ref_def, true, None))
        }
    }
}

fn shift_doc(doc: ParsedDoc, base_raw: usize) -> ParsedDoc {
    if base_raw == 0 {
        return doc;
    }
    let (blocks, sources, mut tasks, mut cuts, mut starts, maps) = doc;
    for (_, at) in tasks.iter_mut().flatten() {
        *at += base_raw;
    }
    for start in &mut starts {
        *start += base_raw;
    }
    for cut in &mut cuts {
        cut.at += base_raw;
    }
    let maps = maps.into_iter().map(|m| m.shift_src(base_raw)).collect();
    (blocks, sources, tasks, cuts, starts, maps)
}

fn remap_parsed_doc(
    doc: ParsedDoc,
    raw: &str,
    transformed_len: usize,
    edits: &[AppliedEdit],
    base_raw: usize,
) -> ParsedDoc {
    let (blocks, sources, mut tasks, cuts, mut starts, mut maps) = doc;
    let raw_len = raw.len();
    for (_, at) in tasks.iter_mut().flatten() {
        *at = base_raw + map_point_start(edits, (*at).min(transformed_len), raw_len);
    }
    for start in &mut starts {
        let r = map_point_start(edits, (*start).min(transformed_len), raw_len);
        let line_start = raw[..r].rfind('\n').map_or(0, |i| i + 1);
        *start = base_raw + line_start;
    }
    let cuts = cuts
        .into_iter()
        .filter_map(|c| {
            let raw_at = map_cut(edits, raw, c.at, transformed_len)?;
            Some(Cut { at: base_raw + raw_at, ..c })
        })
        .collect();
    for map in &mut maps {
        remap_block_map_in_place(map, edits, raw_len, transformed_len, base_raw);
    }
    (blocks, sources, tasks, cuts, starts, maps)
}

#[inline]
fn gap_raw(edits: &[AppliedEdit], ei: usize, t: usize) -> usize {
    if ei > 0 {
        edits[ei - 1].raw.end + (t - edits[ei - 1].out.end)
    } else {
        t
    }
}

/// Maps an inclusive start offset `t` in the transformed slice back to the raw slice.
fn map_point_start(edits: &[AppliedEdit], t: usize, raw_len: usize) -> usize {
    let i = edits.partition_point(|e| e.out.end <= t);
    if i < edits.len() && edits[i].out.start <= t {
        edits[i].raw.start.min(raw_len)
    } else {
        gap_raw(edits, i, t).min(raw_len)
    }
}

/// Maps an exclusive end offset `t` in the transformed slice back to the raw slice.
fn map_point_end(edits: &[AppliedEdit], t: usize, raw_len: usize) -> usize {
    let i = edits.partition_point(|e| e.out.end < t);
    if i < edits.len() && edits[i].out.start < t {
        edits[i].raw.end.min(raw_len)
    } else {
        gap_raw(edits, i, t).min(raw_len)
    }
}

/// Maps a top-level block cut offset `t_at` in the transformed slice back to a safe raw-slice cut.
///
/// A cut `t_at > 0` is safe only when every edit starting strictly before `t_at` also ends
/// strictly before `t_at` (so `t_at - 1` is an unmodified copy of `raw[raw_at - 1]`) and that raw
/// byte is `'\n'`. This prevents splitting an edit across prefix and tail, duplicating a pure
/// insertion right at the boundary, or cutting on a synthetic newline injected by an edit.
fn map_cut(edits: &[AppliedEdit], raw: &str, t_at: usize, transformed_len: usize) -> Option<usize> {
    if t_at > transformed_len {
        return None;
    }
    if t_at == 0 {
        return Some(0);
    }
    let i = edits.partition_point(|e| e.out.end < t_at);
    if i < edits.len() && edits[i].out.start < t_at {
        return None;
    }
    let raw_at = gap_raw(edits, i, t_at);
    (raw_at <= raw.len() && raw_at > 0 && raw.as_bytes()[raw_at - 1] == b'\n').then_some(raw_at)
}

/// Remaps every [`SpanMap`] inside `root` iteratively (`O(1)` call stack at deep nesting).
fn remap_block_map_in_place(
    root: &mut BlockMap,
    edits: &[AppliedEdit],
    raw_len: usize,
    transformed_len: usize,
    base_raw: usize,
) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        match node {
            BlockMap::Inline(m)
            | BlockMap::Code(m)
            | BlockMap::Diff { map: m, .. }
            | BlockMap::DeepTail { map: m, .. } => {
                *m = remap_span_map(m, edits, raw_len, transformed_len, base_raw);
            }
            BlockMap::List(items) => {
                for item in items {
                    for child in item {
                        stack.push(child);
                    }
                }
            }
            BlockMap::Quote(inner) => {
                for child in inner {
                    stack.push(child);
                }
            }
            BlockMap::Table(tm) => {
                for m in &mut tm.head {
                    *m = remap_span_map(m, edits, raw_len, transformed_len, base_raw);
                }
                for row in &mut tm.rows {
                    for m in row {
                        *m = remap_span_map(m, edits, raw_len, transformed_len, base_raw);
                    }
                }
            }
            BlockMap::None => {}
        }
    }
}

fn remap_span_map(
    map: &SpanMap,
    edits: &[AppliedEdit],
    raw_len: usize,
    transformed_len: usize,
    base_raw: usize,
) -> SpanMap {
    let mut out_map = SpanMap(Vec::with_capacity(map.0.len()), map.1.clone());
    let mut ei = 0usize;
    let mut prev_start = 0usize;
    for entry in &map.0 {
        let (t_src, out) = (entry.src(), entry.out());
        let t0 = t_src.start.min(transformed_len);
        let t1 = t_src.end.min(transformed_len);
        if t0 >= t1 || out.start >= out.end {
            continue;
        }
        if t0 < prev_start {
            ei = edits.partition_point(|e| e.out.end <= t0);
        } else {
            while ei < edits.len() && edits[ei].out.end <= t0 {
                ei += 1;
            }
        }
        prev_start = t0;

        // Non-linear entry (e.g. HTML entity `&amp;` -> `&` or hard break `  \n` -> `\n`):
        // emit once over the enclosing raw range so `out` is never duplicated in `SpanMap`.
        if t_src.len() != out.len() || t0 != t_src.start || t1 != t_src.end {
            let r0 = map_point_start(edits, t0, raw_len);
            let r1 = map_point_end(edits, t1, raw_len);
            out_map.push_raw(base_raw + r0..base_raw + r1, out);
            continue;
        }

        // Linear 1:1 entry (`t1 - t0 == out.end - out.start`): split at edit boundaries and keep
        // `push_raw` so unchanged gaps preserve exact byte-for-byte correspondence, isolated
        // 1-byte newline normalizations stay separate, and replaced text never merges outward.
        let mut pos = t0;
        let mut cur_ei = ei;
        while pos < t1 {
            if cur_ei >= edits.len() || edits[cur_ei].out.start >= t1 {
                let r0 = gap_raw(edits, cur_ei, pos).min(raw_len);
                let r1 = gap_raw(edits, cur_ei, t1).min(raw_len);
                let o0 = out.start + (pos - t0);
                let o1 = out.start + (t1 - t0);
                out_map.push_raw(base_raw + r0..base_raw + r1, o0..o1);
                break;
            }
            let e = &edits[cur_ei];
            if pos < e.out.start {
                let r0 = gap_raw(edits, cur_ei, pos).min(raw_len);
                let r1 = gap_raw(edits, cur_ei, e.out.start).min(raw_len);
                let o0 = out.start + (pos - t0);
                let o1 = out.start + (e.out.start - t0);
                out_map.push_raw(base_raw + r0..base_raw + r1, o0..o1);
                pos = e.out.start;
            }
            let ov_end = t1.min(e.out.end);
            if pos < ov_end {
                let o0 = out.start + (pos - t0);
                let o1 = out.start + (ov_end - t0);
                if e.raw.start < e.raw.end && o0 < o1 {
                    out_map.push_raw(base_raw + e.raw.start..base_raw + e.raw.end, o0..o1);
                }
                pos = ov_end;
            }
            if pos >= e.out.end {
                cur_ei += 1;
            }
        }
    }
    out_map
}

#[cfg(test)]
#[path = "transform_tests.rs"]
mod tests;
