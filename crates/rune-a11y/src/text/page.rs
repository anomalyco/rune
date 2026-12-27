//! Bounded, revision-keyed cache for `TextPosition` line ordinals and `TextUnit_Page` sizing.

#![forbid(unsafe_code)]

#[cfg(test)]
use std::cell::Cell;
use std::cell::RefCell;

use rune_core::fx::FxHashMap;

use crate::model::NodeId;
use crate::tree::NodeRef;

use super::{TextPosition, node, run_character_len, tree_node_cap};

const MAX_SLOTS: usize = 2;
const MAX_ORDINALS_PER_SLOT: usize = 65_536;
const MAX_SLOT_BYTES: usize = 2 * 1024 * 1024;
const ORDINAL_STRIDE: usize = 8;

type PosKey = (NodeId, usize);

const ENTRY_BYTES: usize = core::mem::size_of::<(PosKey, usize)>() + 8;

#[inline]
const fn max_ordinals() -> usize {
    let by_bytes = MAX_SLOT_BYTES / ENTRY_BYTES;
    if by_bytes < MAX_ORDINALS_PER_SLOT {
        by_bytes
    } else {
        MAX_ORDINALS_PER_SLOT
    }
}

struct PageEntry {
    key: (u64, NodeId),
    page_lines: Option<usize>,
    ordinals: FxHashMap<PosKey, usize>,
}

impl PageEntry {
    fn new(key: (u64, NodeId)) -> Self {
        Self {
            key,
            page_lines: None,
            ordinals: FxHashMap::default(),
        }
    }
}

struct PageCache {
    slots: [Option<PageEntry>; MAX_SLOTS],
    next_victim: usize,
}

impl PageCache {
    const fn new() -> Self {
        Self {
            slots: [None, None],
            next_victim: 0,
        }
    }

    fn entry_mut(&mut self, key: (u64, NodeId)) -> &mut PageEntry {
        if let Some(idx) = self
            .slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|entry| entry.key == key))
        {
            self.next_victim = 1 - idx;
            return self.slots[idx].get_or_insert_with(|| PageEntry::new(key));
        }
        let victim = self.next_victim;
        self.next_victim = 1 - victim;
        self.slots[victim].insert(PageEntry::new(key))
    }
}

rune_core::tls::thread_local! {
    static PAGE_CACHE: RefCell<PageCache> = const { RefCell::new(PageCache::new()) };
}

#[cfg(test)]
rune_core::tls::thread_local! {
    static BACKWARD_STEPS: Cell<usize> = const { Cell::new(0) };
}

#[inline]
fn record_backward_step() {
    #[cfg(test)]
    let _ = BACKWARD_STEPS.try_with(|c| c.set(c.get().saturating_add(1)));
}

#[cfg(test)]
pub(super) fn reset_backward_steps() {
    let _ = BACKWARD_STEPS.try_with(|c| c.set(0));
}

#[cfg(test)]
pub(super) fn backward_steps() -> usize {
    BACKWARD_STEPS.try_with(Cell::get).unwrap_or(0)
}

#[inline]
fn pos_key(pos: &TextPosition<'_>) -> PosKey {
    (pos.inner.node.id(), pos.inner.character_index)
}

/// Computes lines per page for `root` in a single pass over its text runs, preferring the first
/// non-empty run with a positive finite height and falling back to the first empty run with one.
fn compute_page_lines(root: &NodeRef<'_>) -> usize {
    let mut empty_lh = None;
    let mut lh = None;
    for run in root.text_runs() {
        if run_character_len(&run) > 0 {
            if let Some(h) = node::positive_finite_height(&run) {
                lh = Some(h);
                break;
            }
        } else if empty_lh.is_none() {
            empty_lh = node::positive_finite_height(&run);
        }
    }
    node::page_lines_from_bounds(root, lh.or(empty_lh))
}

fn resolve_line_index(
    line_start: TextPosition<'_>,
    cap: usize,
    ordinals: Option<&mut FxHashMap<PosKey, usize>>,
) -> usize {
    let Some(map) = ordinals else {
        let mut cur = line_start;
        let mut idx = 0usize;
        for _ in 0..cap {
            if cur.is_document_start() {
                break;
            }
            let prev = cur.backward_to_line_start();
            record_backward_step();
            if prev == cur {
                break;
            }
            cur = prev;
            idx += 1;
        }
        return idx;
    };

    let start_key = pos_key(&line_start);
    if let Some(&idx) = map.get(&start_key) {
        return idx;
    }

    let mut trail: Vec<PosKey> = Vec::new();
    let mut cur = line_start;
    let mut base = 0usize;
    let mut hit_cap = true;
    for _ in 0..cap {
        if cur.is_document_start() {
            hit_cap = false;
            break;
        }
        let prev = cur.backward_to_line_start();
        record_backward_step();
        if prev == cur {
            hit_cap = false;
            break;
        }
        trail.push(pos_key(&cur));
        cur = prev;
        if let Some(&cached) = map.get(&pos_key(&cur)) {
            base = cached;
            hit_cap = false;
            break;
        }
    }
    if hit_cap && cur.is_document_start() {
        hit_cap = false;
    }

    let total = base.saturating_add(trail.len());
    if !hit_cap && total <= cap {
        let limit = max_ordinals();
        if base == 0 && map.len() < limit {
            map.insert(pos_key(&cur), 0);
        }
        let len = trail.len();
        for (offset, key) in trail.into_iter().rev().enumerate() {
            if map.len() >= limit {
                break;
            }
            let ord = base + offset + 1;
            if ord.is_multiple_of(ORDINAL_STRIDE) || offset + 1 == len {
                map.insert(key, ord);
            }
        }
    }
    total
}

/// Returns the 0-based visual line index of `pos`, memoizing checkpoints per live tree revision.
pub(super) fn line_index(pos: &TextPosition<'_>) -> usize {
    let line_start = if pos.is_line_start() {
        *pos
    } else {
        pos.backward_to_line_start()
    };
    let cap = tree_node_cap(pos.root_node.tree);
    if let Some(rev) = pos.root_node.live_rev() {
        let key = (rev, pos.root_node.id());
        let cached = PAGE_CACHE.try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            let entry = cache.entry_mut(key);
            Some(resolve_line_index(line_start, cap, Some(&mut entry.ordinals)))
        });
        if let Ok(Some(idx)) = cached {
            return idx;
        }
    }
    resolve_line_index(line_start, cap, None)
}

/// Returns `(line_index, page_lines)` for `pos` using a single revision-keyed cache lookup.
pub(super) fn line_index_and_page_lines(pos: &TextPosition<'_>) -> (usize, usize) {
    let line_start = if pos.is_line_start() {
        *pos
    } else {
        pos.backward_to_line_start()
    };
    let cap = tree_node_cap(pos.root_node.tree);
    if let Some(rev) = pos.root_node.live_rev() {
        let key = (rev, pos.root_node.id());
        let cached = PAGE_CACHE.try_with(|cell| {
            let mut cache = cell.try_borrow_mut().ok()?;
            let entry = cache.entry_mut(key);
            let page = *entry
                .page_lines
                .get_or_insert_with(|| compute_page_lines(&pos.root_node));
            let idx = resolve_line_index(line_start, cap, Some(&mut entry.ordinals));
            Some((idx, page))
        });
        if let Ok(Some(res)) = cached {
            return res;
        }
    }
    (
        resolve_line_index(line_start, cap, None),
        compute_page_lines(&pos.root_node),
    )
}
