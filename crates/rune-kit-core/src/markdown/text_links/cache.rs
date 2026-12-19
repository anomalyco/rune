//! Per-block, per-row, and whole-document caching for `Markdown::text_links`, plus edit-tree
//! representation and byte-budget accounting.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::hash::Hash;
use std::mem::{size_of, size_of_val};
use std::rc::{Rc, Weak};

use crate::budget::Budget;

use super::super::cache::{MARKDOWN_GAUGE, Meta};
use super::super::memo::{PairHasher, PreBlock, PreRow};
use super::super::{Align, Block, BlockMap, Inline, Style};
use super::transform::BlockOut;
use super::{Edit, Edits, LinkedDoc, RowRes};

/// Estimated bytes of text-linked blocks kept beyond those on screen.
const BLOCK_CACHE_BYTES: usize = 2 << 20;
/// Estimated bytes of text-linked table rows kept beyond those on screen.
const ROW_CACHE_BYTES: usize = 1 << 20;
/// Recently linked whole documents kept for zero-clone frame-to-frame hits (matched by `Weak`
/// identity on the underlying cached parse `Rc`s plus the hook's key and closure type).
const RECENT_DOCS: usize = 4;

#[derive(Clone)]
pub(super) enum BlockEdits {
    None,
    Inline(Edits),
    Quote(Box<[BlockEdits]>),
    List(Box<[Box<[BlockEdits]>]>),
    Table { head: Box<[Edits]>, rows: Box<[Box<[Edits]>]> },
}

impl BlockEdits {
    pub(super) fn is_none(&self) -> bool {
        matches!(self, BlockEdits::None)
    }

    fn heap_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut stack = vec![self];
        while let Some(e) = stack.pop() {
            match e {
                BlockEdits::None => {}
                BlockEdits::Inline(edits) => total += edits.len() * size_of::<Edit>(),
                BlockEdits::Quote(inner) => {
                    total += inner.len() * size_of::<BlockEdits>();
                    stack.extend(inner.iter());
                }
                BlockEdits::List(items) => {
                    total += items.len() * size_of::<Box<[BlockEdits]>>();
                    for it in items {
                        total += it.len() * size_of::<BlockEdits>();
                        stack.extend(it.iter());
                    }
                }
                BlockEdits::Table { head, rows } => {
                    total += edits_slice_bytes(head) + rows.len() * size_of::<Box<[Edits]>>();
                    for row in rows {
                        total += edits_slice_bytes(row);
                    }
                }
            }
        }
        total
    }
}

enum CachedBlock {
    Unchanged,
    Changed { block: Rc<Block>, pre: Rc<PreBlock>, edits: BlockEdits },
}

enum CachedRow {
    Unchanged,
    Changed { cells: Rc<[Inline]>, pre: PreRow, edits: Box<[Edits]> },
}

enum DocResult {
    /// `text_links` made no changes: avoid holding strong `Rc`s back to `orig_*` so evicted
    /// parses drop immediately and streaming extensions keep `strong_count == 1` for zero-clone
    /// in-place mutation.
    Unchanged,
    Changed {
        blocks: Rc<Vec<Block>>,
        maps: Rc<Vec<BlockMap>>,
        meta: Meta,
    },
}

struct DocEntry {
    orig_blocks: Weak<Vec<Block>>,
    orig_maps: Weak<Vec<BlockMap>>,
    orig_meta: Weak<Vec<Rc<PreBlock>>>,
    wire_id: (u64, u64),
    result: DocResult,
}

impl DocEntry {
    fn is_alive(&self) -> bool {
        self.orig_blocks.strong_count() > 0 && self.orig_maps.strong_count() > 0 && self.orig_meta.strong_count() > 0
    }

    fn matches(&self, blocks: &Rc<Vec<Block>>, maps: &Rc<Vec<BlockMap>>, meta: &Meta, wire_id: (u64, u64)) -> bool {
        self.wire_id == wire_id
            && self.orig_blocks.upgrade().is_some_and(|b| Rc::ptr_eq(&b, blocks))
            && self.orig_maps.upgrade().is_some_and(|m| Rc::ptr_eq(&m, maps))
            && self.orig_meta.upgrade().is_some_and(|m| Rc::ptr_eq(&m, meta))
    }
}

struct TextLinksCache {
    blocks: Budget<(u64, u64), CachedBlock>,
    rows: Budget<(u64, u64), CachedRow>,
    docs: VecDeque<DocEntry>,
}

impl TextLinksCache {
    fn new() -> Self {
        INITIALIZED.set(true);
        rune::register_thread_rest_hook(rest_cache);
        rune::register_thread_trim_hook(crate::markdown::trim_unused);
        Self {
            blocks: Budget::with_gauge(BLOCK_CACHE_BYTES, &MARKDOWN_GAUGE),
            rows: Budget::with_gauge(ROW_CACHE_BYTES, &MARKDOWN_GAUGE),
            docs: VecDeque::new(),
        }
    }

    fn rest(&mut self) {
        self.blocks.rest();
        self.rows.rest();
        self.docs.clear();
        if self.docs.capacity() > 0 {
            self.docs = VecDeque::new();
        }
    }

    fn trim_unused(&mut self) {
        self.blocks.trim_unused();
        self.rows.trim_unused();
        self.docs.retain(DocEntry::is_alive);
        if self.docs.is_empty() {
            if self.docs.capacity() > 0 {
                self.docs = VecDeque::new();
            }
        } else if self.docs.capacity() > RECENT_DOCS {
            self.docs.shrink_to(RECENT_DOCS);
        }
    }
}

pub(in crate::markdown) fn rest_cache() {
    if !INITIALIZED.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    CACHE
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.rest();
            }
        })
        .ok();
}

pub(in crate::markdown) fn trim_unused() {
    if !INITIALIZED.try_with(Cell::get).unwrap_or(false) {
        return;
    }
    CACHE
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.trim_unused();
            }
        })
        .ok();
}

rune_core::tls::thread_local! {
    static INITIALIZED: Cell<bool> = const { Cell::new(false) };
    static CACHE: RefCell<TextLinksCache> = RefCell::new(TextLinksCache::new());
}

pub(super) fn cache_key(tag: u8, digest: (u64, u64), wire_id: (u64, u64)) -> (u64, u64) {
    let mut h = PairHasher::new();
    (tag, digest, wire_id).hash(&mut h);
    h.finish128()
}

pub(super) fn get_doc(
    blocks: &Rc<Vec<Block>>,
    maps: &Rc<Vec<BlockMap>>,
    meta: &Meta,
    wire_id: (u64, u64),
) -> Option<LinkedDoc> {
    CACHE.with_borrow_mut(|c| {
        let pos = c.docs.iter().position(|d| d.matches(blocks, maps, meta, wire_id))?;
        let entry = c.docs.remove(pos)?;
        let out = match &entry.result {
            DocResult::Unchanged => (blocks.clone(), maps.clone(), meta.clone()),
            DocResult::Changed { blocks, maps, meta } => (blocks.clone(), maps.clone(), meta.clone()),
        };
        c.docs.push_front(entry);
        Some(out)
    })
}

pub(super) fn remember_doc(
    (orig_blocks, orig_maps, orig_meta): (&Rc<Vec<Block>>, &Rc<Vec<BlockMap>>, &Meta),
    wire_id: (u64, u64),
    (blocks, maps, meta): LinkedDoc,
) {
    let result = if Rc::ptr_eq(&blocks, orig_blocks) && Rc::ptr_eq(&maps, orig_maps) && Rc::ptr_eq(&meta, orig_meta) {
        DocResult::Unchanged
    } else {
        DocResult::Changed { blocks, maps, meta }
    };
    CACHE.with_borrow_mut(|c| {
        c.docs.retain(|d| d.is_alive() && !d.matches(orig_blocks, orig_maps, orig_meta, wire_id));
        while c.docs.len() >= RECENT_DOCS {
            c.docs.pop_back();
        }
        c.docs.push_front(DocEntry {
            orig_blocks: Rc::downgrade(orig_blocks),
            orig_maps: Rc::downgrade(orig_maps),
            orig_meta: Rc::downgrade(orig_meta),
            wire_id,
            result,
        });
    });
}

pub(super) fn get_block(key: (u64, u64)) -> Option<BlockOut> {
    CACHE.with_borrow_mut(|c| {
        c.blocks.get(&key).map(|hit| match hit {
            CachedBlock::Unchanged => BlockOut::Unchanged,
            CachedBlock::Changed { block, pre, edits } => {
                BlockOut::Changed((**block).clone(), pre.clone(), edits.clone())
            }
        })
    })
}

pub(super) fn store_block(key: (u64, u64), out: BlockOut) -> BlockOut {
    let (entry, bytes) = match &out {
        BlockOut::Unchanged => (CachedBlock::Unchanged, 64),
        BlockOut::Changed(block, pre, edits) => (
            CachedBlock::Changed { block: Rc::new(block.clone()), pre: pre.clone(), edits: edits.clone() },
            block_bytes(block) + pre.heap_bytes() + edits.heap_bytes() + 128,
        ),
    };
    CACHE.with_borrow_mut(|c| c.blocks.insert(key, entry, bytes));
    out
}

pub(super) fn get_row(key: (u64, u64)) -> Option<Option<RowRes>> {
    CACHE.with_borrow_mut(|c| {
        c.rows.get(&key).map(|hit| match hit {
            CachedRow::Unchanged => None,
            CachedRow::Changed { cells, pre, edits } => Some((cells.to_vec(), pre.clone(), edits.clone())),
        })
    })
}

pub(super) fn store_row(key: (u64, u64), res: Option<RowRes>) -> Option<RowRes> {
    let (entry, bytes) = match &res {
        None => (CachedRow::Unchanged, 64),
        Some((cells, pre, edits)) => {
            let cells_rc: Rc<[Inline]> = Rc::from(cells.as_slice());
            // Charge only `PreRow`'s cloned `Rc<str>` pointer slice here: the shared URL
            // allocations themselves are accounted once by the rebuilt `PreTable` in `store_block`.
            let bytes = cells_rc.iter().map(inline_bytes).sum::<usize>()
                + pre.links.len() * size_of::<Rc<str>>()
                + edits.iter().map(|e| e.len() * size_of::<Edit>()).sum::<usize>()
                + 96;
            (CachedRow::Changed { cells: cells_rc, pre: pre.clone(), edits: edits.clone() }, bytes)
        }
    };
    CACHE.with_borrow_mut(|c| c.rows.insert(key, entry, bytes));
    res
}

fn edits_slice_bytes(list: &[Edits]) -> usize {
    size_of_val(list) + list.iter().map(|c| c.len() * size_of::<Edit>()).sum::<usize>()
}

fn inline_bytes(inl: &Inline) -> usize {
    inl.text.len()
        + inl.spans.len() * size_of::<(u32, u32, Style)>()
        + inl.links.iter().map(|(_, _, u)| u.len() + size_of::<(usize, usize, String)>()).sum::<usize>()
        + 48
}

fn block_bytes(root: &Block) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        total += size_of::<Block>();
        match b {
            Block::Para(inl) | Block::Heading(_, inl) => total += inline_bytes(inl),
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => total += s.len(),
            Block::Image { src, alt, title } => total += src.len() + alt.len() + title.len(),
            Block::Rule => {}
            Block::Quote(inner) => stack.extend(inner.iter()),
            Block::List { items, .. } => {
                total += items.len() * size_of::<Vec<Block>>();
                stack.extend(items.iter().flatten());
            }
            Block::Table(t) => {
                total += t.align.len() * size_of::<Align>()
                    + t.rows.len() * size_of::<Vec<Inline>>()
                    + t.head.iter().chain(t.rows.iter().flatten()).map(inline_bytes).sum::<usize>();
            }
        }
    }
    total
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_doc_entry_does_not_self_pin_and_trims_capacity() {
        rest_cache();

        let blocks = Rc::new(vec![Block::Rule]);
        let maps = Rc::new(vec![BlockMap::None]);
        let meta: Meta = Rc::new(Vec::new());
        let wire_id = (11, 22);

        // Recording an unchanged result must not keep strong `Rc`s back to `orig_*`.
        remember_doc((&blocks, &maps, &meta), wire_id, (blocks.clone(), maps.clone(), meta.clone()));
        assert_eq!(Rc::strong_count(&blocks), 1, "Unchanged DocEntry must not self-pin orig_blocks");
        assert_eq!(Rc::strong_count(&maps), 1, "Unchanged DocEntry must not self-pin orig_maps");
        assert_eq!(Rc::strong_count(&meta), 1, "Unchanged DocEntry must not self-pin orig_meta");

        let hit = get_doc(&blocks, &maps, &meta, wire_id).expect("unchanged doc must hit cache");
        assert!(Rc::ptr_eq(&hit.0, &blocks));
        assert!(Rc::ptr_eq(&hit.1, &maps));
        assert!(Rc::ptr_eq(&hit.2, &meta));
        drop(hit);

        // Dropping the original parse lets `trim_unused()` sweep the dead entry and free capacity.
        drop((blocks, maps, meta));
        CACHE.with_borrow_mut(|c| c.docs.reserve(64));
        trim_unused();
        CACHE.with_borrow(|c| {
            assert!(c.docs.is_empty(), "evicted unchanged doc must be swept by trim_unused()");
            assert_eq!(c.docs.capacity(), 0, "empty docs ring must shrink to 0 capacity");
        });

        // Bounded growth + non-empty slack shrink on `trim_unused()` + full release on `rest()`.
        let mut live: Vec<_> = (0..6)
            .map(|i| {
                let b = Rc::new(vec![Block::Rule]);
                let m = Rc::new(vec![BlockMap::None]);
                let p: Meta = Rc::new(Vec::new());
                remember_doc((&b, &m, &p), (i, i), (b.clone(), m.clone(), p.clone()));
                (b, m, p)
            })
            .collect();
        CACHE.with_borrow_mut(|c| c.docs.reserve(64));
        let cap_before = CACHE.with_borrow(|c| c.docs.capacity());
        trim_unused();
        CACHE.with_borrow(|c| {
            assert_eq!(c.docs.len(), RECENT_DOCS, "recent docs ring must stay capped at RECENT_DOCS");
            assert!(c.docs.capacity() < cap_before, "trim_unused must shrink oversized docs ring");
        });
        assert!(get_doc(&live[5].0, &live[5].1, &live[5].2, (5, 5)).is_some(), "newest live doc stays warm");

        // Weak handles in `docs` prevent `Rc::get_mut` until `rest_cache()` clears them.
        assert!(Rc::get_mut(&mut live[5].0).is_none(), "live Weak handle blocks Rc::get_mut before rest_cache()");
        rest_cache();
        CACHE.with_borrow(|c| {
            assert!(c.docs.is_empty());
            assert_eq!(c.docs.capacity(), 0);
        });
        assert!(Rc::get_mut(&mut live[5].0).is_some(), "rest_cache() must drop Weak handles so Rc::get_mut succeeds");
    }
}
