//! Accurate heap-byte accounting for cached Markdown ASTs and source-to-rendered maps.
//!
//! Used by [`super::Cache`] so [`crate::budget::Budget`] tracks actual owned heap capacities
//! (text, spans, links, code blocks, tables, nested lists/quotes, `SpanMap` entries, `Source`
//! language strings, `PreBlock` metadata, chunk summaries, and the cached `Rc<str>` source key)
//! instead of a coarse `2 * src.len()` multiple.

use std::mem::size_of;
use std::rc::Rc;

use super::super::memo::PreBlock;
use super::super::parser::{BlockMap, Cut, Source, SpanMap};
use super::super::{Align, Block, Inline, Style, TaskState};
use std::cell::RefCell;

use super::Parsed;
use super::key::CacheKey;
use super::source::EpochBacking;
use super::verified::{VerifiedEntry, VerifiedSlot, VerifiedSlotKey};

const RC_HEADER: usize = 2 * size_of::<usize>();

#[inline]
pub(super) fn inline_heap_bytes(inl: &Inline) -> usize {
    inl.text.capacity()
        + inl.spans.capacity() * size_of::<(u32, u32, Style)>()
        + inl.links.capacity() * size_of::<(usize, usize, String)>()
        + inl.links.iter().map(|(_, _, u)| u.capacity()).sum::<usize>()
}

#[inline]
pub(super) fn table_rows_slice_heap_bytes(rows: &[Vec<Inline>]) -> usize {
    let mut total = 0usize;
    for row in rows {
        total += row.capacity() * size_of::<Inline>();
        for c in row {
            total += inline_heap_bytes(c);
        }
    }
    total
}

#[inline]
fn table_heap_bytes(t: &super::super::Table) -> usize {
    let mut total = t.align.capacity() * size_of::<Align>()
        + t.head.capacity() * size_of::<Inline>()
        + t.rows.capacity() * size_of::<Vec<Inline>>();
    for c in &t.head {
        total += inline_heap_bytes(c);
    }
    total + table_rows_slice_heap_bytes(&t.rows)
}

/// Owned heap bytes beneath `root` (excluding `size_of::<Block>()` of `root` itself, which is
/// counted by the enclosing `Vec<Block>` capacity). Leaf blocks return without allocating; nested
/// containers walk iteratively (`O(1)` call stack).
pub(super) fn block_heap_bytes(root: &Block) -> usize {
    match root {
        Block::Para(inl) | Block::Heading(_, inl) => return inline_heap_bytes(inl),
        Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => return s.capacity(),
        Block::Image { src, alt, title } => return src.capacity() + alt.capacity() + title.capacity(),
        Block::Rule => return 0,
        Block::Table(t) => return table_heap_bytes(t),
        Block::Quote(_) | Block::List { .. } => {}
    }
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        match b {
            Block::Para(inl) | Block::Heading(_, inl) => total += inline_heap_bytes(inl),
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => total += s.capacity(),
            Block::Image { src, alt, title } => total += src.capacity() + alt.capacity() + title.capacity(),
            Block::Rule => {}
            Block::Quote(inner) => {
                total += inner.capacity() * size_of::<Block>();
                stack.extend(inner.iter());
            }
            Block::List { items, .. } => {
                total += items.capacity() * size_of::<Vec<Block>>();
                for item in items {
                    total += item.capacity() * size_of::<Block>();
                    stack.extend(item.iter());
                }
            }
            Block::Table(t) => total += table_heap_bytes(t),
        }
    }
    total
}

#[inline]
pub(super) fn table_map_rows_slice_heap_bytes(rows: &[Vec<SpanMap>]) -> usize {
    let mut total = 0usize;
    for row in rows {
        total += row.capacity() * size_of::<SpanMap>();
        for s in row {
            total += s.heap_bytes();
        }
    }
    total
}

#[inline]
fn table_map_heap_bytes(head: &[SpanMap], head_cap: usize, rows: &[Vec<SpanMap>], rows_cap: usize) -> usize {
    let mut total = head_cap * size_of::<SpanMap>() + rows_cap * size_of::<Vec<SpanMap>>();
    for s in head {
        total += s.heap_bytes();
    }
    total + table_map_rows_slice_heap_bytes(rows)
}

/// Owned heap bytes beneath `root` (excluding `size_of::<BlockMap>()` of `root` itself).
/// Leaf maps return without allocating; nested containers walk iteratively (`O(1)` call stack).
pub(super) fn block_map_heap_bytes(root: &BlockMap) -> usize {
    match root {
        BlockMap::Inline(s) | BlockMap::Code(s) | BlockMap::Diff { map: s, .. } | BlockMap::DeepTail { map: s, .. } => {
            return s.heap_bytes();
        }
        BlockMap::Table(t) => return std::mem::size_of_val(&**t) + table_map_heap_bytes(&t.head, t.head.capacity(), &t.rows, t.rows.capacity()),
        BlockMap::None => return 0,
        BlockMap::Quote(_) | BlockMap::List(_) => {}
    }
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(m) = stack.pop() {
        match m {
            BlockMap::Inline(s)
            | BlockMap::Code(s)
            | BlockMap::Diff { map: s, .. }
            | BlockMap::DeepTail { map: s, .. } => total += s.heap_bytes(),
            BlockMap::Quote(inner) => {
                total += inner.capacity() * size_of::<BlockMap>();
                stack.extend(inner.iter());
            }
            BlockMap::List(items) => {
                total += items.capacity() * size_of::<Vec<BlockMap>>();
                for item in items {
                    total += item.capacity() * size_of::<BlockMap>();
                    stack.extend(item.iter());
                }
            }
            BlockMap::Table(t) => {
                total += std::mem::size_of_val(&**t)
                    + table_map_heap_bytes(&t.head, t.head.capacity(), &t.rows, t.rows.capacity())
            }
            BlockMap::None => {}
        }
    }
    total
}

#[inline]
pub(super) fn source_heap_bytes(src: &Source) -> usize {
    src.lang.as_ref().map_or(0, |s| RC_HEADER + s.len())
}

pub(super) fn doc_ast_bytes(blocks: &[Block], maps: &[BlockMap], sources: &[Source]) -> usize {
    blocks.iter().map(block_heap_bytes).sum::<usize>()
        + maps.iter().map(block_map_heap_bytes).sum::<usize>()
        + sources.iter().map(source_heap_bytes).sum::<usize>()
}

#[inline]
fn parsed_body_heap_bytes(parsed: &Parsed) -> usize {
    let (blocks, sources, tasks, starts, maps) = &parsed.doc;
    let top_vecs = blocks.capacity() * size_of::<Block>()
        + sources.capacity() * size_of::<Source>()
        + tasks.capacity() * size_of::<Option<(TaskState, usize)>>()
        + starts.capacity() * size_of::<usize>()
        + maps.capacity() * size_of::<BlockMap>()
        + parsed.cuts.capacity() * size_of::<Cut>()
        + parsed.meta.capacity() * size_of::<Rc<PreBlock>>()
        + parsed.meta.len() * (RC_HEADER + size_of::<PreBlock>());
    8 * RC_HEADER + top_vecs + parsed.ast_bytes + parsed.meta_bytes + parsed.chunks.heap_bytes()
}

/// Total owned heap bytes for a cached `(key, parsed)` entry, combining the incrementally
/// maintained `parsed.ast_bytes` and `parsed.meta_bytes` with top-level `Vec`/`Rc` capacities
/// and `key.src` in `O(1)`.
pub(super) fn parsed_heap_bytes(key: &CacheKey, parsed: &Parsed) -> usize {
    let entry_overhead = RC_HEADER + key.src.len() + size_of::<Parsed>() + size_of::<CacheKey>() + 64;
    entry_overhead + parsed_body_heap_bytes(parsed)
}

/// Total owned heap bytes for a cached [`VerifiedEntry`] (AST + maps + meta + chunks + optional
/// append-only `copy_source` backing + map-slot overhead) in `O(1)`.
pub(super) fn verified_entry_heap_bytes(entry: &VerifiedEntry) -> usize {
    let backing_bytes =
        entry.backing.as_ref().map_or(0, |b| RC_HEADER + size_of::<RefCell<EpochBacking>>() + b.borrow().heap_bytes());
    let slot_overhead = size_of::<VerifiedSlotKey>() + size_of::<VerifiedSlot>() + 64;
    slot_overhead + backing_bytes + parsed_body_heap_bytes(&entry.parsed)
}
