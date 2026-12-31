//! Rendered-text search over Markdown documents, returning source UTF-8 byte ranges for
//! [`Markdown::highlights`].

use std::borrow::Cow;
use std::ops::Range;

use crate::search::{FoldScratch, FoldSearcher};

use super::{Block, BlockMap, Dialect, InputTransform, Markdown, Source, SpanMap, doc_cached_for_render};

mod place;
mod ranges;
#[cfg(feature = "mermaid")]
mod supported;

pub use place::TextStep;
pub(super) use place::{ISOLATE_MARK_LEN, inline_isolate_marks};

#[cfg(feature = "mermaid")]
use supported::mermaid_supported;
#[cfg(all(test, feature = "mermaid"))]
use supported::{SUPPORTED_BYTES, reset_supported, supported_bytes, supported_parses};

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
    let ((blocks, sources, _, _, maps), _) = doc_cached_for_render(src, dialect, transform, false);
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

    /// Builds a [`Rendered`] view of this document using the builder's own parse and key
    /// configuration (`dialect`, `input_transform`, `streaming`, `stream_key`, `text_links`, and
    /// `block_keys`), sharing the parse cache with drawing.
    ///
    /// Borrows `self` so the same [`Markdown`] can still be built afterward, and returns an owned
    /// `Send` [`Rendered`].
    pub fn rendered(&self) -> Rendered {
        let src = self.src.as_str();
        let (doc, _, _, _, keys) = self.prepare_document(src, false, false);
        let names = if keys.is_empty() {
            Vec::new()
        } else {
            super::render::rendered_keys(doc.0.len(), &keys)
        };
        Rendered::from_doc(src, &doc.0, &doc.1, &doc.3, &doc.4, names)
    }
}

enum Needle<'a> {
    Sensitive(&'a str),
    Folded(FoldSearcher),
    Insensitive { folded: String, ascii: bool },
}

impl<'a> Needle<'a> {
    fn new(query: &'a str, case: Case) -> Self {
        match case {
            Case::Sensitive => Needle::Sensitive(query),
            Case::Folded(fold) => Needle::Folded(FoldSearcher::new(fold, query)),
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

#[inline]
fn skip_math_code(sources: &[Source], n: usize, code: &str) -> bool {
    #[cfg(feature = "math")]
    if let Some(src) = sources.get(n).filter(|s| s.len == code.len() && !s.open)
        && crate::math::is_math_fence(src.lang.as_deref())
        && crate::math::is_rendered(code)
    {
        return true;
    }
    let _ = (sources, n, code);
    false
}

#[inline]
fn skip_mermaid_code(code: &str) -> bool {
    #[cfg(feature = "mermaid")]
    if mermaid_supported(code) {
        return true;
    }
    let _ = code;
    false
}

/// Calls `f` with each searchable text of `blocks` and its map back to `src`, in document order.
fn each_text<'a>(
    blocks: &'a [Block],
    sources: &'a [Source],
    next_source: &mut usize,
    maps: &'a [BlockMap],
    f: &mut impl FnMut(&'a str, &'a SpanMap, bool),
) {
    let empty = &BlockMap::None;
    for (b, map) in blocks.iter().zip(maps.iter().chain(std::iter::repeat(empty))) {
        match (b, map) {
            (Block::Para(inl) | Block::Heading(_, inl), BlockMap::Inline(m)) => f(&inl.text, m, false),
            (Block::Para(inl), BlockMap::DeepTail { map, .. }) => f(&inl.text, map, false),
            (Block::Image { alt, .. }, BlockMap::Inline(m)) => f(alt, m, false),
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
                f(code, m, false);
            }
            (Block::Diff(code), BlockMap::Diff { map: m, .. } | BlockMap::Code(m)) => f(code, m, false),
            (Block::Mermaid(code), BlockMap::Code(m)) => {
                *next_source += 1;
                #[cfg(feature = "mermaid")]
                if mermaid_supported(code) { continue; }
                f(code, m, true);
            }
            (Block::Table(t), BlockMap::Table(tm)) => {
                for (cell, map) in t.head.iter().zip(&tm.head) {
                    f(&cell.text, map, false);
                }
                for (row, rmaps) in t.rows.iter().zip(&tm.rows) {
                    for (cell, map) in row.iter().zip(rmaps) {
                        f(&cell.text, map, false);
                    }
                }
            }
            (Block::List { items, .. }, BlockMap::List(item_maps)) => {
                for (item, imap) in items.iter().zip(item_maps) {
                    each_text(item, sources, next_source, imap, f);
                }
            }
            (Block::Quote(inner), BlockMap::Quote(inner_maps, _)) => each_text(inner, sources, next_source, inner_maps, f),
            (Block::Code(_) | Block::Mermaid(_), _) => {
                *next_source += 1;
            }
            _ => {}
        }
    }
}

fn find_in_blocks(src: &str, blocks: &[Block], sources: &[Source], maps: &[BlockMap], needle: &Needle<'_>, out: &mut Vec<Vec<Range<usize>>>) {
    let mut next_source = 0usize;
    // One lowercasing buffer and one fold scratch set, reused across every block in a search.
    let mut lower = String::new();
    let mut scratch = FoldScratch::default();
    each_text(blocks, sources, &mut next_source, maps, &mut |text, map, _| {
        find_in_text(src, text, map, needle, &mut lower, &mut scratch, out);
    });
}

#[derive(Clone, Debug)]
struct Seg {
    src: Range<usize>,
    out: Range<usize>,
    linear: bool,
}

pub(super) fn is_linear_seg(src: &str, vis: &str, s_seg: &Range<usize>, o_seg: &Range<usize>) -> bool {
    s_seg.len() == o_seg.len()
        && (s_seg.len() == 1
            || src.get(s_seg.clone()).is_some_and(|s| vis.get(o_seg.clone()) == Some(s)))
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

fn find_in_text(
    src: &str,
    text: &str,
    map: &SpanMap,
    needle: &Needle<'_>,
    lower: &mut String,
    scratch: &mut FoldScratch,
    out: &mut Vec<Vec<Range<usize>>>,
) {
    if let Some((vis, segments)) = visible(src, text, map) {
        find_in_visible(src, &vis, &segments, needle, lower, scratch, out);
    }
}

/// The text each block of a document shows, as [`find`] searches it, with the map from each
/// back to the document's source bytes: a read of the parse Rune already keeps for drawing
/// ([`parse_cached`](super::parse_cached); the source is parsed and kept there if it isn't).
///
/// It owns its text and is `Send`, so a search over many documents can make one per document
/// once and run every query over them with [`Rendered::find`], on any thread, without parsing
/// again. `Rendered::find(src, q, case)` returns what [`find`]`(src, q, case)` does.
#[derive(Clone, Debug)]
struct RenderedBlock {
    text: String,
    segments: Vec<Seg>,
    place: Box<[TextStep]>,
    drawn: place::DrawnMap,
    #[cfg(feature = "mermaid")]
    is_mermaid: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Rendered {
    blocks: Vec<RenderedBlock>,
    block_sources: Vec<Range<usize>>,
    tree: Vec<place::PlaceNode>,
    names: Vec<String>,
    #[cfg(feature = "mermaid")]
    mermaid_gen: u64,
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
        let ((blocks, sources, _, starts, maps), _) = doc_cached_for_render(src, dialect, transform, false);
        Self::from_doc(src, &blocks, &sources, &starts, &maps, Vec::new())
    }

    fn from_doc(
        src: &str,
        blocks: &[Block],
        sources: &[Source],
        starts: &[usize],
        maps: &[BlockMap],
        names: Vec<String>,
    ) -> Self {
        #[cfg(feature = "mermaid")]
        let mermaid_gen = crate::mermaid::web_ready_generation();
        let mut out = Vec::new();
        let mut next_source = 0usize;
        let mut cur_place = Vec::new();
        let tree = place::collect_blocks(src, blocks, sources, &mut next_source, maps, &mut cur_place, &mut out);
        let block_sources = place::build_block_sources(starts, src.len());
        Rendered {
            blocks: out,
            block_sources,
            tree,
            names,
            #[cfg(feature = "mermaid")]
            mermaid_gen,
        }
    }

    /// Each block's visible text, in document order (matches never cross from one to the next).
    pub fn texts(&self) -> impl Iterator<Item = &str> {
        self.blocks.iter().map(|b| b.text.as_str())
    }

    /// Where text `i` (from [`Self::texts`]) sits in the document, from its top-level block down.
    /// Returns an empty slice when `i` is out of bounds.
    pub fn place(&self, i: usize) -> &[TextStep] {
        self.blocks.get(i).map_or(&[], |b| &b.place)
    }

    /// The non-overlapping source UTF-8 byte ranges of each top-level block, in document order.
    pub fn block_sources(&self) -> &[Range<usize>] {
        &self.block_sources
    }

    /// Maps a selected piece of a rendered [`Markdown`] document to its entry index in
    /// [`Self::texts`] and the corresponding UTF-8 byte range in that text, ready for
    /// [`Self::source_ranges`].
    ///
    /// `root` is the element path of the [`Markdown`] root (for tree-rooted paths from
    /// `Tx::text_selection` or `El::on_selection_change`), or `""` for paths already relative to
    /// the [`Markdown`] root (as in `El::selection_copy`). Returns `None` when `piece` lies
    /// outside `root` or does not name a mapped text entry.
    ///
    /// Accounts for inline-code padding, BiDi isolate marks, non-monospace 4-column tab expansion
    /// in code/diff blocks, chunked and windowed wrappers, custom [`Markdown::block_keys`], and
    /// per-line diff elements (`l0`, `l1`, ...), which map into the single diff entry's byte
    /// range.
    pub fn text_at(&self, root: &str, piece: &rune::SelectedText) -> Option<(usize, Range<usize>)> {
        place::resolve_text_at(&self.blocks, &self.tree, &self.names, root, piece)
    }

    /// The source byte ranges `range` of block `block`'s visible text covers, merged where they
    /// touch; empty when they name nothing in `src`. `src` is the source this was made from.
    pub fn source_ranges(&self, src: &str, block: usize, range: Range<usize>) -> Vec<Range<usize>> {
        let Some(entry) = self.blocks.get(block) else { return Vec::new() };
        if range.start >= range.end
            || range.end > entry.text.len()
            || !entry.text.is_char_boundary(range.start)
            || !entry.text.is_char_boundary(range.end)
        {
            return Vec::new();
        }
        map_vis_range(src, &entry.segments, &mut 0, range)
    }

    /// [`find`] over these blocks: `src` is the source this was made from.
    pub fn find(&self, src: &str, query: &str, case: Case) -> Vec<Vec<Range<usize>>> {
        if src.is_empty() || query.is_empty() {
            return Vec::new();
        }
        #[cfg(feature = "mermaid")]
        let recheck_mermaid = self.mermaid_gen != crate::mermaid::web_ready_generation();
        let needle = Needle::new(query, case);
        let mut out = Vec::new();
        // One lowercasing buffer and one fold scratch set, reused across every block in a search.
        let mut lower = String::new();
        let mut scratch = FoldScratch::default();
        for entry in &self.blocks {
            #[cfg(feature = "mermaid")]
            if recheck_mermaid && entry.is_mermaid && mermaid_supported(&entry.text) {
                continue;
            }
            find_in_visible(src, &entry.text, &entry.segments, &needle, &mut lower, &mut scratch, &mut out);
        }
        out
    }
}

fn find_in_visible(
    src: &str,
    vis: &str,
    segments: &[Seg],
    needle: &Needle<'_>,
    lower: &mut String,
    scratch: &mut FoldScratch,
    out: &mut Vec<Vec<Range<usize>>>,
) {
    let mut seg_idx = 0usize;
    match needle {
        Needle::Sensitive(q) => {
            for (v0, _) in vis.match_indices(q) {
                let ranges = map_vis_range(src, segments, &mut seg_idx, v0..v0 + q.len());
                if !ranges.is_empty() { out.push(ranges); }
            }
        }
        Needle::Folded(searcher) => {
            searcher.for_each_match(vis, scratch, |r| {
                let ranges = map_vis_range(src, segments, &mut seg_idx, r);
                if !ranges.is_empty() { out.push(ranges); }
            });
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

#[cfg(test)]
#[path = "find_tests.rs"]
mod tests;
