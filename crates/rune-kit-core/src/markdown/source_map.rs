//! Drawn-to-source UTF-8 byte offset lookup for selectable [`Markdown`] documents.

use std::fmt;
use std::ops::Range;
use std::rc::Rc;

use super::cache::{CopySourceOwner, doc_cached_for_render};
use super::find::{ISOLATE_MARK_LEN, inline_isolate_marks, is_linear_seg};
use super::parser::{BlockMap, SpanMap};
use super::{Block, Dialect, Inline, InputTransform};

/// Callback supplied to [`Markdown::copy_source_with`](super::Markdown::copy_source_with).
pub(super) type CopySourceWithFn =
    Rc<dyn Fn(&rune::TextSelection, &MarkdownSourceMap) -> Option<String>>;

/// Maps drawn UTF-8 byte offsets of selectable texts rendered by [`Markdown`](super::Markdown)
/// back to byte offsets in the original Markdown source.
///
/// Paths passed to [`Self::source_offset`] and [`Self::source_range`] are relative to the
/// `Markdown` root element, matching [`SelectedText::path`](rune::SelectedText::path) inside
/// [`Markdown::copy_source_with`](super::Markdown::copy_source_with) or an `El::selection_copy`
/// handler attached to the `Markdown` root (for example `"b1"` or `"b2/i0/#1/b0"`).
#[derive(Clone, Default)]
pub struct MarkdownSourceMap {
    src: Option<Rc<CopySourceOwner>>,
    blocks: Rc<Vec<Block>>,
    maps: Rc<Vec<BlockMap>>,
    names: Vec<String>,
    chunked: bool,
    windowed: bool,
}

impl fmt::Debug for MarkdownSourceMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MarkdownSourceMap")
            .field("blocks", &self.blocks.len())
            .field("maps", &self.maps)
            .field("names", &self.names)
            .field("chunked", &self.chunked)
            .field("windowed", &self.windowed)
            .finish()
    }
}

impl MarkdownSourceMap {
    /// Builds a source map for `src` using the default [`Dialect`], sharing the parse cache with
    /// [`Markdown`](super::Markdown).
    pub fn new(src: &str) -> Self {
        Self::new_with(src, Dialect::new())
    }

    /// Builds a source map for `src` parsed under `dialect`, sharing the parse cache with
    /// [`Markdown`](super::Markdown).
    pub fn new_with(src: &str, dialect: Dialect) -> Self {
        Self::new_impl(src, dialect, None)
    }

    /// Builds a source map for `src` parsed under `dialect` with `transform`, sharing the parse
    /// cache with [`Markdown`](super::Markdown). Returned offsets index the original
    /// un-transformed `src`.
    pub fn new_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Self {
        Self::new_impl(src, dialect, Some(transform))
    }

    fn new_impl(src: &str, dialect: Dialect, transform: Option<&InputTransform>) -> Self {
        let ((blocks, _, _, _, maps), _) = doc_cached_for_render(src, dialect, transform, false);
        Self {
            src: Some(Rc::new(CopySourceOwner::Owned(src.to_owned()))),
            blocks,
            maps,
            names: Vec::new(),
            chunked: false,
            windowed: false,
        }
    }

    pub(super) fn from_parts(
        src: Option<Rc<CopySourceOwner>>,
        blocks: &Rc<Vec<Block>>,
        maps: &Rc<Vec<BlockMap>>,
        names: Vec<String>,
        chunked: bool,
        windowed: bool,
    ) -> Self {
        let (blocks, maps) = if windowed {
            // Detach from `Parsed`'s `Rc`s so streaming appends keep strong count 1.
            (Rc::new(blocks.as_slice().to_vec()), Rc::new(maps.as_slice().to_vec()))
        } else {
            (Rc::clone(blocks), Rc::clone(maps))
        };
        Self { src, blocks, maps, names, chunked, windowed }
    }

    /// Maps a drawn UTF-8 byte offset inside the selectable text at `path` (relative to the
    /// `Markdown` root) to a byte offset in the original Markdown source.
    ///
    /// At a hidden-syntax boundary (or unmapped inline-code padding or bidi isolate mark),
    /// `end == false` snaps forward to the next drawn character's first source byte and
    /// `end == true` snaps backward to just past the previous drawn character's last source byte.
    /// Inside a non-1:1 atomic unit (such as an escape, entity, inline math, inline HTML, inline
    /// image alt text, or [`InputTransform`] replacement), `end == false` returns the unit's start
    /// byte and `end == true` returns its end byte.
    ///
    /// Returns `None` when `path` does not name a mapped Markdown text or when that text has no
    /// mapped source bytes.
    pub fn source_offset(&self, path: &str, drawn_offset: usize, end: bool) -> Option<usize> {
        let leaf = self.leaf_for(path)?;
        let (text, map, raw_offset) = leaf.to_raw_offset(drawn_offset);
        self.with_src(|src| span_source_offset(src, text, map, raw_offset, end))
    }

    /// Maps a non-empty drawn UTF-8 byte `range` inside the selectable text at `path` to its
    /// source byte range (`source_offset(path, range.start, false)..source_offset(path, range.end, true)`).
    ///
    /// Returns `None` when `range` is empty, `path` is unmapped, or `range` covers only unmapped
    /// padding or isolate bytes.
    pub fn source_range(&self, path: &str, range: Range<usize>) -> Option<Range<usize>> {
        if range.start >= range.end {
            return None;
        }
        let leaf = self.leaf_for(path)?;
        let (text, map, raw_start, raw_end) = leaf.to_raw_range(range);
        if raw_start >= raw_end {
            return None;
        }
        self.with_src(|src| {
            let start = span_source_offset(src, text, map, raw_start, false)?;
            let end = span_source_offset(src, text, map, raw_end, true)?;
            (start <= end).then_some(start..end)
        })
    }

    /// Maps the first and last selected texts of `sel` (whose paths are relative to the `Markdown`
    /// root) to the enclosing source byte range `start..end`.
    ///
    /// Returns `None` when nothing in `sel` is selected or either endpoint cannot be mapped.
    pub fn selection_range(&self, sel: &rune::TextSelection) -> Option<Range<usize>> {
        let mut selected = sel.texts().iter().filter(|t| t.is_selected());
        let first = selected.next()?;
        let last = selected.next_back().unwrap_or(first);
        let start = self.source_offset(first.path(), first.range().start, false)?;
        let end = self.source_offset(last.path(), last.range().end, true)?;
        (start <= end).then_some(start..end)
    }

    #[inline]
    fn with_src<R>(&self, f: impl FnOnce(Option<&str>) -> R) -> R {
        match &self.src {
            Some(owner) => owner.with_str(|s| f(Some(s))),
            None => f(None),
        }
    }

    fn leaf_for(&self, path: &str) -> Option<ResolvedLeaf<'_>> {
        let rel = if self.windowed || self.names.is_empty() {
            path.strip_prefix("vblocks/").unwrap_or(path)
        } else {
            path
        };
        let (block_idx, rest) = if !self.names.is_empty() && !self.chunked {
            let (idx, key) = self
                .names
                .iter()
                .enumerate()
                .filter(|(_, k)| {
                    rel == k.as_str()
                        || rel.strip_prefix(k.as_str()).is_some_and(|r| r.starts_with('/'))
                })
                .max_by_key(|(_, k)| k.len())?;
            let tail = rel.strip_prefix(key.as_str()).unwrap_or("");
            (idx, tail.strip_prefix('/').unwrap_or(tail))
        } else {
            let stripped = strip_chunk_prefix(rel);
            let (head, tail) = stripped.split_once('/').unwrap_or((stripped, ""));
            (parse_prefixed_index(head, 'b')?, tail)
        };
        resolve_leaf(self.blocks.get(block_idx)?, self.maps.get(block_idx)?, rest)
    }
}

enum ResolvedLeaf<'a> {
    Inline { inl: &'a Inline, map: &'a SpanMap },
    Plain { text: &'a str, map: &'a SpanMap },
    DiffLine { code: &'a str, map: &'a SpanMap, line_start: usize, line_len: usize },
}

impl<'a> ResolvedLeaf<'a> {
    fn to_raw_offset(&self, drawn_offset: usize) -> (&'a str, &'a SpanMap, usize) {
        match *self {
            Self::Inline { inl, map } => {
                let marks = inline_isolate_marks(inl);
                (&inl.text, map, strip_isolate_marks(drawn_offset, &marks))
            }
            Self::Plain { text, map } => (text, map, drawn_offset),
            Self::DiffLine { code, map, line_start, line_len } => {
                (code, map, line_start + drawn_offset.min(line_len))
            }
        }
    }

    fn to_raw_range(&self, range: Range<usize>) -> (&'a str, &'a SpanMap, usize, usize) {
        match *self {
            Self::Inline { inl, map } => {
                let marks = inline_isolate_marks(inl);
                (
                    &inl.text,
                    map,
                    strip_isolate_marks(range.start, &marks),
                    strip_isolate_marks(range.end, &marks),
                )
            }
            Self::Plain { text, map } => (text, map, range.start, range.end),
            Self::DiffLine { code, map, line_start, line_len } => (
                code,
                map,
                line_start + range.start.min(line_len),
                line_start + range.end.min(line_len),
            ),
        }
    }
}

/// Converts a drawn byte offset (including outer 3-byte `El::isolate` marks inserted at `marks`)
/// back to a byte offset in `Inline::text`. Offsets falling inside a mark collapse to its
/// insertion point so both `end == false` and `end == true` snap cleanly past it.
fn strip_isolate_marks(drawn_offset: usize, marks: &[u32]) -> usize {
    let mark_len = ISOLATE_MARK_LEN as usize;
    let mut shift = 0usize;
    for &m in marks {
        let m = m as usize;
        let mark_start = m.saturating_add(shift);
        if drawn_offset <= mark_start {
            break;
        }
        if drawn_offset <= mark_start.saturating_add(mark_len) {
            return m;
        }
        shift += mark_len;
    }
    drawn_offset - shift
}

fn diff_line_bounds(code: &str, line_idx: usize) -> Option<(usize, usize)> {
    let mut line_start = 0usize;
    for (n, raw_line) in code.split('\n').enumerate() {
        if n == line_idx {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            return Some((line_start, line.len()));
        }
        line_start += raw_line.len() + 1;
    }
    None
}

fn parse_prefixed_index(seg: &str, prefix: char) -> Option<usize> {
    let digits = seg.strip_prefix(prefix)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn strip_chunk_prefix(path: &str) -> &str {
    let Some((g, rest)) = path.split_once('/') else { return path };
    if parse_prefixed_index(g, 'g').is_none() {
        return path;
    }
    let Some((c, tail)) = rest.split_once('/') else { return path };
    if parse_prefixed_index(c, 'c').is_none() {
        return path;
    }
    tail
}

fn resolve_leaf<'a>(
    mut block: &'a Block,
    mut map: &'a BlockMap,
    rest: &str,
) -> Option<ResolvedLeaf<'a>> {
    let mut segs = rest.split('/').filter(|s| !s.is_empty());
    loop {
        match (block, map) {
            (Block::Para(inl) | Block::Heading(_, inl), BlockMap::Inline(m)) => {
                return Some(ResolvedLeaf::Inline { inl, map: m });
            }
            (Block::Para(inl), BlockMap::DeepTail { map: m, .. }) => {
                return Some(ResolvedLeaf::Plain { text: &inl.text, map: m });
            }
            (Block::Image { alt, .. }, BlockMap::Inline(m)) => {
                return Some(ResolvedLeaf::Plain { text: alt, map: m });
            }
            (Block::Code(code) | Block::Mermaid(code), BlockMap::Code(m)) => {
                return Some(ResolvedLeaf::Plain { text: code, map: m });
            }
            (Block::Diff(code), BlockMap::Diff { map: m, .. } | BlockMap::Code(m)) => {
                let line_idx = segs.find_map(|s| parse_prefixed_index(s, 'l'))?;
                let (line_start, line_len) = diff_line_bounds(code, line_idx)?;
                return Some(ResolvedLeaf::DiffLine { code, map: m, line_start, line_len });
            }
            (Block::Quote(b_children), BlockMap::Quote(m_children, _)) => {
                let idx = segs.find_map(|s| parse_prefixed_index(s, 'b'))?;
                block = b_children.get(idx)?;
                map = m_children.get(idx)?;
            }
            (Block::List { items: b_items, .. }, BlockMap::List(m_items)) => {
                let item_idx = segs.find_map(|s| parse_prefixed_index(s, 'i'))?;
                let blk_idx = segs.find_map(|s| parse_prefixed_index(s, 'b'))?;
                block = b_items.get(item_idx)?.get(blk_idx)?;
                map = m_items.get(item_idx)?.get(blk_idx)?;
            }
            (Block::Table(b_table), BlockMap::Table(m_table)) => {
                let (row_cells, row_maps) = loop {
                    let seg = segs.next()?;
                    if seg == "th" {
                        break (b_table.head.as_slice(), m_table.head.as_slice());
                    }
                    if let Some(r) = parse_prefixed_index(seg, 'r') {
                        break (b_table.rows.get(r)?.as_slice(), m_table.rows.get(r)?.as_slice());
                    }
                };
                let col_idx = segs.find_map(|s| parse_prefixed_index(s, 'c'))?;
                return Some(ResolvedLeaf::Inline {
                    inl: row_cells.get(col_idx)?,
                    map: row_maps.get(col_idx)?,
                });
            }
            _ => return None,
        }
    }
}

fn span_source_offset(
    src: Option<&str>,
    text: &str,
    map: &SpanMap,
    mut raw_offset: usize,
    end: bool,
) -> Option<usize> {
    if map.0.is_empty() {
        return None;
    }
    for &(a, b) in map.1.iter() {
        let (a, b) = (a as usize, b as usize);
        if a < raw_offset && raw_offset < b {
            raw_offset = if end { b } else { a };
            break;
        }
    }
    let is_linear = |s_seg: Range<usize>, o_seg: Range<usize>| match src {
        Some(src) => is_linear_seg(src, text, &s_seg, &o_seg),
        None => s_seg.len() == o_seg.len(),
    };
    let clamp_boundary = |off: usize, ceil: bool| match src {
        Some(src) => {
            let off = off.min(src.len());
            if ceil { src.ceil_char_boundary(off) } else { src.floor_char_boundary(off) }
        }
        None => off,
    };
    if !end {
        let idx = map.0.partition_point(|e| (e.out_end as usize) <= raw_offset);
        let Some(e) = map.0.get(idx) else {
            return map.0.last().map(|last| clamp_boundary(last.src_end as usize, true));
        };
        let out_start = e.out_start as usize;
        if raw_offset <= out_start || !is_linear(e.src(), e.out()) {
            Some(clamp_boundary(e.src_start as usize, false))
        } else {
            Some(clamp_boundary(e.src_start as usize + (raw_offset - out_start), false))
        }
    } else {
        let idx = map.0.partition_point(|e| (e.out_start as usize) < raw_offset);
        let Some(e) = idx.checked_sub(1).and_then(|k| map.0.get(k)) else {
            return map.0.first().map(|first| clamp_boundary(first.src_start as usize, false));
        };
        let out_end = e.out_end as usize;
        if raw_offset >= out_end || !is_linear(e.src(), e.out()) {
            Some(clamp_boundary(e.src_end as usize, true))
        } else {
            Some(clamp_boundary(e.src_start as usize + (raw_offset - e.out_start as usize), true))
        }
    }
}

#[cfg(test)]
#[path = "source_map_tests.rs"]
mod tests;
