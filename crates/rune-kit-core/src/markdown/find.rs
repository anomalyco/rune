//! Rendered-text search over Markdown documents, returning source UTF-8 byte ranges for
//! [`Markdown::highlights`].

use std::borrow::Cow;
#[cfg(feature = "mermaid")]
use std::cell::RefCell;
#[cfg(feature = "mermaid")]
use std::collections::HashMap;
use std::ops::Range;

use super::{Block, BlockMap, Dialect, Highlight, HighlightItem, InputTransform, Markdown, PAD, Source, SpanMap, doc_cached_with_transform};

/// Case sensitivity for [`find`] (and [`Markdown::find`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Case {
    /// Case-insensitive matching using per-character Unicode lowercase folding
    /// ([`char::to_lowercase`], with Greek final `'ς'` folded to `'σ'`).
    #[default]
    Insensitive,
    /// Exact code-point matching.
    Sensitive,
    /// As a person expects in every language: case folding (`ß` as `ss`, Turkish `ı`), full-width
    /// and half-width forms, and accents a query leaves out ([`crate::search`]).
    Folded(crate::search::Fold),
}

impl Case {
    /// [`Case::Insensitive`].
    pub const fn insensitive() -> Self {
        Self::Insensitive
    }
    /// [`Case::Sensitive`].
    pub const fn sensitive() -> Self {
        Self::Sensitive
    }
}

/// Finds non-overlapping matches of `query` in the rendered text of `src`, in document order.
///
/// Each outer entry is one match over the rendered text of a single block (paragraph, heading,
/// list item block, table cell, code block or diff block; matches never cross block boundaries).
/// Each inner [`Vec`] lists the Markdown source UTF-8 byte ranges covered by that match, in
/// order and merged where adjacent, skipping inline formatting markers (`**`, `*`, `~~`, `` ` ``),
/// link and image destinations, and container prefixes.
///
/// [`Case::Insensitive`] folds each character with [`char::to_lowercase`] (and Greek final `'ς'`
/// to `'σ'`) while tracking character boundaries in the rendered and source text, so characters
/// whose byte length changes when lowercased (such as `'İ'` or `'ẞ'`/`'ß'`) keep valid UTF-8
/// byte ranges. An empty `query` returns an empty [`Vec`].
///
/// With the `mermaid` feature, whether a fence draws is remembered per thread by its source
/// (bounded at 64 KiB per thread, counting 64 bytes of overhead per source), so running the
/// search again as the query changes parses each diagram once rather than once per keystroke.
///
/// The returned matches feed straight into [`Markdown::highlights`]:
///
/// ```
/// # use rune_kit_core::{Case, Kit, Markdown, markdown};
/// # let (src, query) = ("Hello **world**", "world");
/// # let kit = Kit::neutral(true);
/// let view = Markdown::new(src).highlights(markdown::find(src, query, Case::Insensitive)).build(&kit);
/// ```
pub fn find(src: &str, query: &str, case: Case) -> Vec<Vec<Range<usize>>> {
    find_with(src, query, case, Dialect::new())
}

/// [`find`] over `src` parsed under `dialect`, sharing the parse cache with [`Markdown`].
///
/// Use this when the view enables parse-time options such as [`Markdown::html_as_text`] or
/// [`Markdown::hard_breaks`] so search matches the text that draws.
pub fn find_with(src: &str, query: &str, case: Case, dialect: Dialect) -> Vec<Vec<Range<usize>>> {
    find_impl(src, query, case, dialect, None)
}

/// [`find_with`] over `src` after applying `transform`, sharing the parse cache with [`Markdown`].
///
/// Returned ranges refer to UTF-8 bytes of the original un-transformed `src`.
pub fn find_with_transform(
    src: &str,
    query: &str,
    case: Case,
    dialect: Dialect,
    transform: &InputTransform,
) -> Vec<Vec<Range<usize>>> {
    find_impl(src, query, case, dialect, Some(transform))
}

fn find_impl(
    src: &str,
    query: &str,
    case: Case,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Vec<Vec<Range<usize>>> {
    if src.is_empty() || query.is_empty() {
        return Vec::new();
    }
    let ((blocks, sources, _, _, maps), _) = doc_cached_with_transform(src, dialect, transform);
    let needle = Needle::new(query, case);
    let mut out = Vec::new();
    find_in_blocks(src, &blocks, &sources, &maps, &needle, &mut out);
    out
}

impl Markdown {
    /// Finds non-overlapping matches of `query` in the rendered text of `src` (see [`find`]).
    pub fn find(src: &str, query: &str, case: Case) -> Vec<Vec<Range<usize>>> {
        find(src, query, case)
    }

    /// Finds non-overlapping matches of `query` in `src` parsed under `dialect` (see [`find_with`]).
    pub fn find_with(src: &str, query: &str, case: Case, dialect: Dialect) -> Vec<Vec<Range<usize>>> {
        find_with(src, query, case, dialect)
    }

    /// Finds non-overlapping matches of `query` in `src` parsed under `dialect` with `transform`
    /// (see [`find_with_transform`]).
    pub fn find_with_transform(
        src: &str,
        query: &str,
        case: Case,
        dialect: Dialect,
        transform: &InputTransform,
    ) -> Vec<Vec<Range<usize>>> {
        find_with_transform(src, query, case, dialect, transform)
    }
}

enum Needle<'a> {
    Sensitive(&'a str),
    Folded(&'a str, crate::search::Fold),
    Insensitive { folded: String, ascii: bool },
}

impl<'a> Needle<'a> {
    fn new(query: &'a str, case: Case) -> Self {
        match case {
            Case::Sensitive => Needle::Sensitive(query),
            Case::Folded(fold) => Needle::Folded(query, fold),
            Case::Insensitive => {
                let ascii = query.is_ascii();
                let folded = if ascii {
                    query.to_ascii_lowercase()
                } else {
                    let mut s = String::with_capacity(query.len());
                    for c in query.chars() {
                        push_folded(&mut s, c);
                    }
                    s
                };
                Needle::Insensitive { folded, ascii }
            }
        }
    }
}

fn push_folded(out: &mut String, c: char) {
    if c == 'ς' {
        out.push('σ');
    } else {
        out.extend(c.to_lowercase());
    }
}

/// Bytes of Mermaid sources [`mermaid_supported`] remembers, and so the most a thread keeps.
#[cfg(feature = "mermaid")]
pub(super) const SUPPORTED_BYTES: usize = 64 << 10;

#[cfg(feature = "mermaid")]
struct SupportedSlot {
    draws: bool,
    bytes: usize,
    used: u64,
}

#[cfg(feature = "mermaid")]
struct SupportedMemo {
    map: HashMap<String, SupportedSlot>,
    bytes: usize,
    clock: u64,
}

#[cfg(feature = "mermaid")]
impl SupportedMemo {
    fn new() -> Self {
        rune::register_thread_rest_hook(rest_supported);
        Self { map: HashMap::new(), bytes: 0, clock: 0 }
    }

    fn get(&mut self, src: &str) -> Option<bool> {
        let slot = self.map.get_mut(src)?;
        self.clock += 1;
        slot.used = self.clock;
        Some(slot.draws)
    }

    fn insert(&mut self, src: &str, draws: bool) {
        let bytes = src.len().saturating_add(64);
        if bytes > SUPPORTED_BYTES {
            return;
        }
        self.clock += 1;
        let used = self.clock;
        if let Some(slot) = self.map.get_mut(src) {
            slot.draws = draws;
            slot.used = used;
            return;
        }
        let max_existing = SUPPORTED_BYTES - bytes;
        if self.bytes > max_existing {
            self.evict_to(max_existing);
        }
        self.map.insert(src.to_owned(), SupportedSlot { draws, bytes, used });
        self.bytes += bytes;
    }

    fn shrink_sparse(&mut self) {
        let cap = self.map.len().saturating_mul(2).max(8);
        if self.map.is_empty() && self.map.capacity() > 16 { self.map.shrink_to_fit(); }
        else if self.map.capacity() > cap.saturating_mul(2) { self.map.shrink_to(cap); }
    }

    fn evict_to(&mut self, max_bytes: usize) {
        if let Some((oldest_used, oldest_bytes)) = self
            .map
            .values()
            .map(|s| (s.used, s.bytes))
            .min_by_key(|&(u, _)| u)
            && self.bytes.saturating_sub(oldest_bytes) <= max_bytes
        {
            self.map.retain(|_, s| s.used != oldest_used);
            self.bytes = self.bytes.saturating_sub(oldest_bytes);
            self.shrink_sparse();
            return;
        }
        let mut order: Vec<(u64, usize)> = self.map.values().map(|s| (s.used, s.bytes)).collect();
        order.sort_unstable_by_key(|&(u, _)| u);
        let mut rem = self.bytes;
        let mut cutoff = 0u64;
        for (u, b) in order {
            if rem <= max_bytes {
                break;
            }
            rem = rem.saturating_sub(b);
            cutoff = u;
        }
        self.map.retain(|_, s| s.used > cutoff);
        self.bytes = rem;
        self.shrink_sparse();
    }

    fn clear(&mut self) {
        self.map.clear();
        if self.map.capacity() > 0 {
            self.map.shrink_to_fit();
        }
        self.bytes = 0;
    }
}

#[cfg(feature = "mermaid")]
fn rest_supported() {
    SUPPORTED
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.clear();
            }
        })
        .ok();
}

#[cfg(feature = "mermaid")]
thread_local! {
    // Pure font-independent Mermaid support memo shared across windows and keystroke search; rested when all runtimes rest.
    static SUPPORTED: RefCell<SupportedMemo> = RefCell::new(SupportedMemo::new());
}

/// Whether `src` draws, memoised per thread within [`SUPPORTED_BYTES`]. A diagram bigger than
/// the whole memo is asked every time instead of emptying it for every fence that follows.
#[cfg(feature = "mermaid")]
pub(super) fn mermaid_supported(src: &str) -> bool {
    if let Some(draws) = SUPPORTED.with_borrow_mut(|c| c.get(src)) {
        return draws;
    }
    #[cfg(test)]
    SUPPORTED_PARSES.with(|n| n.set(n.get() + 1));
    let draws = crate::mermaid::supported(src);
    SUPPORTED.with_borrow_mut(|c| c.insert(src, draws));
    draws
}

#[cfg(all(test, feature = "mermaid"))]
thread_local! {
    /// Diagrams parsed through [`mermaid_supported`] (for tests that count a search's cost).
    static SUPPORTED_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(all(test, feature = "mermaid"))]
pub(super) fn supported_parses() -> usize {
    SUPPORTED_PARSES.with(std::cell::Cell::get)
}

#[cfg(all(test, feature = "mermaid"))]
pub(super) fn supported_bytes() -> usize {
    SUPPORTED.with_borrow(|c| c.bytes)
}

#[cfg(all(test, feature = "mermaid"))]
pub(super) fn reset_supported() {
    SUPPORTED.with_borrow_mut(SupportedMemo::clear);
    SUPPORTED_PARSES.with(|n| n.set(0));
}

/// Calls `f` with each searchable text of `blocks` and its map back to `src`, in document order.
fn each_text<'a>(
    blocks: &'a [Block],
    sources: &'a [Source],
    next_source: &mut usize,
    maps: &'a [BlockMap],
    f: &mut impl FnMut(&'a str, &'a SpanMap),
) {
    let empty = &BlockMap::None;
    for (b, map) in blocks.iter().zip(maps.iter().chain(std::iter::repeat(empty))) {
        match (b, map) {
            (Block::Para(inl) | Block::Heading(_, inl), BlockMap::Inline(m)) => f(&inl.text, m),
            (Block::Para(inl), BlockMap::DeepTail { map, .. }) => f(&inl.text, map),
            (Block::Image { alt, .. }, BlockMap::Inline(m)) => f(alt, m),
            (Block::Code(code), BlockMap::Code(m)) => {
                let n = *next_source;
                *next_source += 1;
                #[cfg(feature = "math")]
                if let Some(src) = sources.get(n).filter(|s| s.len == code.len() && !s.open)
                    && crate::math::is_math_fence(src.lang.as_deref())
                    && crate::math::is_rendered(code)
                {
                    continue;
                }
                let _ = (sources, n);
                f(code, m);
            }
            (Block::Diff(code), BlockMap::Diff { map: m, .. } | BlockMap::Code(m)) => f(code, m),
            (Block::Mermaid(code), BlockMap::Code(m)) => {
                *next_source += 1;
                #[cfg(feature = "mermaid")]
                if mermaid_supported(code) { continue; }
                f(code, m);
            }
            (Block::Table(t), BlockMap::Table { head, rows }) => {
                for (cell, map) in t.head.iter().zip(head) {
                    f(&cell.text, map);
                }
                for (row, rmaps) in t.rows.iter().zip(rows) {
                    for (cell, map) in row.iter().zip(rmaps) {
                        f(&cell.text, map);
                    }
                }
            }
            (Block::List { items, .. }, BlockMap::List(item_maps)) => {
                for (item, imap) in items.iter().zip(item_maps) {
                    each_text(item, sources, next_source, imap, f);
                }
            }
            (Block::Quote(inner), BlockMap::Quote(inner_maps)) => each_text(inner, sources, next_source, inner_maps, f),
            (Block::Code(_) | Block::Mermaid(_), _) => {
                *next_source += 1;
            }
            _ => {}
        }
    }
}

fn find_in_blocks(src: &str, blocks: &[Block], sources: &[Source], maps: &[BlockMap], needle: &Needle<'_>, out: &mut Vec<Vec<Range<usize>>>) {
    let mut next_source = 0usize;
    // One buffer for every block's lowercased text, reused across a search.
    let mut lower = String::new();
    each_text(blocks, sources, &mut next_source, maps, &mut |text, map| find_in_text(src, text, map, needle, &mut lower, out));
}

#[derive(Clone, Debug)]
struct Seg {
    src: Range<usize>,
    out: Range<usize>,
    linear: bool,
}

fn is_linear_seg(src: &str, vis: &str, s_seg: &Range<usize>, o_seg: &Range<usize>) -> bool {
    s_seg.len() == o_seg.len()
        && (src.get(s_seg.clone()) == vis.get(o_seg.clone())
            || !src.get(s_seg.clone()).is_some_and(|s| s.starts_with('&')))
}

/// A text's visible characters and the segments mapping them to `src`: the text itself when its
/// map covers it end to end, else the pieces the map names, joined.
fn visible<'a>(src: &str, text: &'a str, map: &SpanMap) -> Option<(Cow<'a, str>, Vec<Seg>)> {
    if text.is_empty() || map.0.is_empty() {
        return None;
    }
    let contiguous = map.0[0].out_start == 0
        && map.0[map.0.len() - 1].out_end as usize == text.len()
        && map.0.windows(2).all(|w| w[0].out_end == w[1].out_start);

    let mut segments = Vec::with_capacity(map.0.len());
    let vis = if contiguous {
        for e in &map.0 {
            let (src_r, out_r) = (e.src(), e.out());
            let linear = is_linear_seg(src, text, &src_r, &out_r);
            segments.push(Seg { src: src_r, out: out_r, linear });
        }
        Cow::Borrowed(text)
    } else {
        let mut owned_vis = String::with_capacity(text.len());
        for e in &map.0 {
            let (src_r, out_r) = (e.src(), e.out());
            if let Some(slice) = text.get(out_r) && !slice.is_empty() {
                let start = owned_vis.len();
                owned_vis.push_str(slice);
                let new_out = start..owned_vis.len();
                let linear = is_linear_seg(src, &owned_vis, &src_r, &new_out);
                segments.push(Seg { src: src_r, out: new_out, linear });
            }
        }
        Cow::Owned(owned_vis)
    };
    (!vis.is_empty()).then_some((vis, segments))
}

fn find_in_text(src: &str, text: &str, map: &SpanMap, needle: &Needle<'_>, lower: &mut String, out: &mut Vec<Vec<Range<usize>>>) {
    if let Some((vis, segments)) = visible(src, text, map) {
        find_in_visible(src, &vis, &segments, needle, lower, out);
    }
}

/// The text each block of a document shows, as [`find`] searches it, with the map from each
/// back to the document's source bytes: a read of the parse Rune already keeps for drawing
/// ([`parse_cached`](super::parse_cached); the source is parsed and kept there if it isn't).
///
/// It owns its text and is `Send`, so a search over many documents can make one per document
/// once and run every query over them with [`Rendered::find`], on any thread, without parsing
/// again. `Rendered::find(src, q, case)` returns what [`find`]`(src, q, case)` does.
#[derive(Clone, Debug, Default)]
pub struct Rendered {
    blocks: Vec<(String, Vec<Seg>)>,
}

impl Rendered {
    /// `src`'s rendered blocks, from the cached parse.
    pub fn new(src: &str) -> Self {
        Self::new_with(src, Dialect::new())
    }

    /// `src`'s rendered blocks parsed under `dialect`, sharing the parse cache with [`Markdown`].
    pub fn new_with(src: &str, dialect: Dialect) -> Self {
        Self::new_impl(src, dialect, None)
    }

    /// `src`'s rendered blocks parsed under `dialect` with `transform`, sharing the parse cache
    /// with [`Markdown`]. Source ranges map back to the original un-transformed `src`.
    pub fn new_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Self {
        Self::new_impl(src, dialect, Some(transform))
    }

    fn new_impl(src: &str, dialect: Dialect, transform: Option<&InputTransform>) -> Self {
        let ((blocks, sources, _, _, maps), _) = doc_cached_with_transform(src, dialect, transform);
        let mut out = Vec::new();
        let mut next_source = 0usize;
        each_text(&blocks, &sources, &mut next_source, &maps, &mut |text, map| {
            if let Some((vis, segments)) = visible(src, text, map) {
                out.push((vis.into_owned(), segments));
            }
        });
        Rendered { blocks: out }
    }

    /// Each block's visible text, in document order (matches never cross from one to the next).
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.blocks.iter().map(|(text, _)| text.as_str())
    }

    /// The source byte ranges `range` of block `block`'s visible text covers, merged where they
    /// touch; empty when they name nothing in `src`. `src` is the source this was made from.
    pub fn source_ranges(&self, src: &str, block: usize, range: Range<usize>) -> Vec<Range<usize>> {
        let Some((text, segments)) = self.blocks.get(block) else { return Vec::new() };
        if range.start >= range.end || range.end > text.len() {
            return Vec::new();
        }
        map_vis_range(src, segments, &mut 0, range)
    }

    /// [`find`] over these blocks: `src` is the source this was made from.
    pub fn find(&self, src: &str, query: &str, case: Case) -> Vec<Vec<Range<usize>>> {
        if src.is_empty() || query.is_empty() {
            return Vec::new();
        }
        let needle = Needle::new(query, case);
        let mut out = Vec::new();
        // One buffer for every block's lowercased text, reused across a search.
        let mut lower = String::new();
        for (vis, segments) in &self.blocks {
            find_in_visible(src, vis, segments, &needle, &mut lower, &mut out);
        }
        out
    }
}

fn find_in_visible(src: &str, vis: &str, segments: &[Seg], needle: &Needle<'_>, lower: &mut String, out: &mut Vec<Vec<Range<usize>>>) {
    let mut seg_idx = 0usize;
    match needle {
        Needle::Sensitive(q) => {
            for (v0, _) in vis.match_indices(q) {
                let ranges = map_vis_range(src, segments, &mut seg_idx, v0..v0 + q.len());
                if !ranges.is_empty() { out.push(ranges); }
            }
        }
        Needle::Folded(q, fold) => {
            for r in fold.find(vis, q) {
                let ranges = map_vis_range(src, segments, &mut seg_idx, r);
                if !ranges.is_empty() { out.push(ranges); }
            }
        }
        Needle::Insensitive { folded: q, ascii: true } if vis.is_ascii() => {
            let hay = if vis.bytes().any(|b| b.is_ascii_uppercase()) {
                lower.clear(); lower.push_str(vis); lower.make_ascii_lowercase(); lower.as_str()
            } else { vis };
            for (v0, _) in hay.match_indices(q.as_str()) {
                let ranges = map_vis_range(src, segments, &mut seg_idx, v0..v0 + q.len());
                if !ranges.is_empty() { out.push(ranges); }
            }
        }
        Needle::Insensitive { folded: q, .. } => find_folded(src, vis, segments, q, &mut seg_idx, out),
    }
}

fn find_folded(src: &str, vis: &str, segments: &[Seg], q: &str, seg_idx: &mut usize, out: &mut Vec<Vec<Range<usize>>>) {
    let mut folded = String::with_capacity(vis.len());
    let mut f_to_v = Vec::with_capacity(vis.len() + 1);
    let mut multi_char = false;
    for (v_byte, c) in vis.char_indices() {
        f_to_v.push(v_byte);
        if c == 'ς' {
            folded.push('σ');
        } else {
            let mut count = 0usize;
            for fc in c.to_lowercase() {
                folded.push(fc);
                count += 1;
            }
            if count > 1 { multi_char = true; }
        }
        f_to_v.resize(folded.len(), usize::MAX);
    }
    f_to_v.push(vis.len());

    if !multi_char {
        for (f0, _) in folded.match_indices(q) {
            let (v0, v1) = (f_to_v[f0], f_to_v[f0 + q.len()]);
            if v0 < v1 && v1 != usize::MAX {
                let ranges = map_vis_range(src, segments, seg_idx, v0..v1);
                if !ranges.is_empty() { out.push(ranges); }
            }
        }
        return;
    }

    let pat = q.as_bytes();
    let m = pat.len();
    let mut pi = vec![0usize; m];
    let mut len = 0usize;
    for i in 1..m {
        while len > 0 && pat[len] != pat[i] { len = pi[len - 1]; }
        if pat[len] == pat[i] { len += 1; }
        pi[i] = len;
    }

    let mut matched = 0usize;
    for (i, &b) in folded.as_bytes().iter().enumerate() {
        while matched > 0 && pat[matched] != b { matched = pi[matched - 1]; }
        if pat[matched] == b { matched += 1; }
        if matched == m {
            let (f0, f1) = (i + 1 - m, i + 1);
            let (v0, v1) = (f_to_v[f0], f_to_v[f1]);
            if v0 != usize::MAX && v1 != usize::MAX && v0 < v1 {
                let ranges = map_vis_range(src, segments, seg_idx, v0..v1);
                if !ranges.is_empty() { out.push(ranges); }
                matched = 0;
            } else {
                matched = pi[matched - 1];
            }
        }
    }
}

fn map_vis_range(src: &str, segments: &[Seg], seg_idx: &mut usize, v_range: Range<usize>) -> Vec<Range<usize>> {
    while *seg_idx < segments.len() && segments[*seg_idx].out.end <= v_range.start {
        *seg_idx += 1;
    }
    let mut ranges: Vec<Range<usize>> = Vec::new();
    let mut j = *seg_idx;
    while j < segments.len() && segments[j].out.start < v_range.end {
        let seg = &segments[j];
        let (s_seg, o_seg) = (&seg.src, &seg.out);
        let o0 = v_range.start.max(o_seg.start);
        let o1 = v_range.end.min(o_seg.end);
        if o0 < o1 {
            let rel0 = o0 - o_seg.start;
            let rel1 = o1 - o_seg.start;
            let (mut s0, mut s1) = if seg.linear
                && src.is_char_boundary(s_seg.start + rel0)
                && src.is_char_boundary(s_seg.start + rel1)
            {
                (s_seg.start + rel0, s_seg.start + rel1)
            } else {
                (s_seg.start, s_seg.end)
            };
            s0 = src.floor_char_boundary(s0.clamp(s_seg.start, s_seg.end).min(src.len()));
            s1 = src.ceil_char_boundary(s1.clamp(s_seg.start, s_seg.end).min(src.len()));
            if s0 < s1 {
                if let Some(prev) = ranges.last_mut()
                    && prev.end == s0
                {
                    prev.end = s1;
                } else if ranges.last().is_none_or(|prev| prev.end < s0) {
                    ranges.push(s0..s1);
                }
            }
        }
        if o_seg.end <= v_range.end {
            *seg_idx = j + 1;
        } else {
            *seg_idx = j;
        }
        j += 1;
    }
    ranges
}

fn normalize_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.retain(|r| r.start < r.end);
    if ranges.len() <= 1 || ranges.windows(2).all(|w| w[0].end < w[1].start) {
        return ranges;
    }
    ranges.sort_unstable_by_key(|r| (r.start, r.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(prev) = merged.last_mut()
            && prev.end >= r.start
        {
            prev.end = prev.end.max(r.end);
        } else {
            merged.push(r);
        }
    }
    merged
}

impl SpanMap {
    pub(super) fn map_ranges(&self, queries: &[Range<usize>], out_text: &str) -> Vec<Range<usize>> {
        if queries.is_empty() || self.0.is_empty() || out_text.is_empty() {
            return Vec::new();
        }
        let owned;
        let qs: &[Range<usize>] = if queries.iter().all(|r| r.start < r.end)
            && queries.windows(2).all(|w| w[0].end < w[1].start)
        {
            queries
        } else {
            owned = normalize_ranges(queries.to_vec());
            if owned.is_empty() {
                return Vec::new();
            }
            &owned
        };
        if qs[qs.len() - 1].end <= self.0[0].src_start as usize
            || (self.0[self.0.len() - 1].src_end as usize) <= qs[0].start
        {
            return Vec::new();
        }
        let mut mapped: Vec<Range<usize>> = Vec::new();
        let mut idx = self.0.partition_point(|e| (e.src_end as usize) <= qs[0].start);
        for q in qs {
            while idx < self.0.len() && (self.0[idx].src_end as usize) <= q.start {
                idx += 1;
            }
            if idx >= self.0.len() {
                break;
            }
            let mut j = idx;
            while j < self.0.len() && (self.0[j].src_start as usize) < q.end {
                let (src, out) = (self.0[j].src(), self.0[j].out());
                if let Some(r) = map_segment(q, &src, &out, out_text) {
                    if let Some(prev) = mapped.last_mut()
                        && (prev.end >= r.start || is_pad_only(out_text.get(prev.end..r.start)))
                    {
                        prev.start = prev.start.min(r.start);
                        prev.end = prev.end.max(r.end);
                    } else {
                        mapped.push(r);
                    }
                }
                if src.end <= q.end {
                    idx = j + 1;
                } else {
                    idx = j;
                }
                j += 1;
            }
        }
        mapped
    }
}

fn map_segment(
    query: &Range<usize>,
    src: &Range<usize>,
    out: &Range<usize>,
    out_text: &str,
) -> Option<Range<usize>> {
    let s0 = query.start.max(src.start);
    let s1 = query.end.min(src.end);
    if s0 >= s1 {
        return None;
    }
    let (mut o0, mut o1) = if src.len() == out.len() {
        (out.start + (s0 - src.start), out.start + (s1 - src.start))
    } else {
        let a = if s0 <= src.start {
            out.start
        } else {
            out.start + (((s0 - src.start) as u64 * out.len() as u64) / src.len() as u64) as usize
        };
        let b = if s1 >= src.end {
            out.end
        } else {
            (out.start + (((s1 - src.start) as u64 * out.len() as u64).div_ceil(src.len() as u64)) as usize).max(a + 1)
        };
        (a, b)
    };
    o0 = out_text.floor_char_boundary(o0.clamp(out.start, out.end).min(out_text.len()));
    o1 = out_text.ceil_char_boundary(o1.clamp(out.start, out.end).min(out_text.len()));
    (o0 < o1).then_some(o0..o1)
}

fn is_pad_only(s: Option<&str>) -> bool {
    s.is_some_and(|s| s == PAD || (!s.is_empty() && s.trim_matches(['\u{200b}', '\u{202f}', '\u{2066}', '\u{2069}']).is_empty()))
}

fn span_bounds(ranges: &[Range<usize>]) -> Range<usize> {
    let mut iter = ranges.iter().filter(|r| r.start < r.end);
    let Some(first) = iter.next() else { return 0..0 };
    iter.fold(first.clone(), |acc, r| acc.start.min(r.start)..acc.end.max(r.end))
}

impl HighlightItem for (Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { self }
}
impl HighlightItem for &(Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { self.clone() }
}
impl HighlightItem for (&Range<usize>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self.0.clone(), self.1) }
}
impl HighlightItem for Range<usize> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self, Highlight::new()) }
}
impl HighlightItem for &Range<usize> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (self.clone(), Highlight::new()) }
}
impl HighlightItem for Vec<Range<usize>> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self), Highlight::new()) }
}
impl HighlightItem for &Vec<Range<usize>> {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.clone()), Highlight::new()) }
}
impl HighlightItem for &[Range<usize>] {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self), Highlight::new()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.to_vec()), Highlight::new()) }
}
impl HighlightItem for (Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0), self.1) }
}
impl HighlightItem for &(Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(&self.0), self.1.clone()) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.clone()), self.1.clone()) }
}
impl HighlightItem for (&Vec<Range<usize>>, Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.clone()), self.1) }
}
impl HighlightItem for (&[Range<usize>], Highlight) {
    fn into_highlight(self) -> (Range<usize>, Highlight) { (span_bounds(self.0), self.1) }
    fn into_ranges(self) -> (Vec<Range<usize>>, Highlight) { (normalize_ranges(self.0.to_vec()), self.1) }
}

#[cfg(all(test, feature = "mermaid"))]
#[path = "find_tests.rs"]
mod tests;
