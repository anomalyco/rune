use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use super::SparseBlocks;
use crate::Block;

const STATIC_PARAGRAPHS_LEN: usize = 1024;
static STATIC_PARAGRAPHS: [Block; STATIC_PARAGRAPHS_LEN] =
    [Block::Paragraph; STATIC_PARAGRAPHS_LEN];

#[inline]
pub(crate) fn single_paragraph_slice() -> &'static [Block] {
    &STATIC_PARAGRAPHS[..1]
}

/// [`SparseBlocks`] paired with a lazy materialized dense slice cache for [`crate::TextEdit::blocks`].
///
/// The cache stays unpopulated during construction, editing, rendering clones, and `blocks()`
/// calls on plain documents of up to 1,024 lines. `PartialEq` and `Hash` compare only `runs`.
#[derive(Clone, Default)]
pub(crate) struct BlockStore {
    runs: SparseBlocks,
    cache: OnceLock<Arc<[Block]>>,
}

impl BlockStore {
    #[inline]
    pub(crate) fn has_cache(&self) -> bool {
        self.cache.get().is_some()
    }

    #[inline]
    pub(crate) fn invalidate_cache(&mut self) {
        self.cache.take();
    }

    #[inline]
    pub(crate) fn forget_cache_if_stale(&mut self, line_count: usize) {
        if self.cache.get().is_some_and(|c| c.len() != line_count) {
            self.cache = OnceLock::new();
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.runs.clear();
        self.invalidate_cache();
    }

    pub(crate) fn set_dense(&mut self, blocks: &[Block]) {
        self.runs = SparseBlocks::from_dense(blocks);
        self.invalidate_cache();
    }

    #[inline]
    pub(crate) fn snapshot_sparse(&self) -> SparseBlocks {
        self.runs.clone()
    }

    #[inline]
    pub(crate) fn restore_sparse(&mut self, runs: SparseBlocks) {
        if !self.runs.ptr_eq(&runs) {
            self.runs = runs;
        }
        self.invalidate_cache();
    }

    pub(crate) fn set(&mut self, line: usize, block: Block) {
        if self.runs.set(line, block) {
            self.invalidate_cache();
        }
    }

    pub(crate) fn update_range(
        &mut self,
        first: usize,
        last: usize,
        f: impl FnMut(Block) -> Block,
    ) {
        if self.runs.update_range(first, last, f) {
            self.invalidate_cache();
        }
    }

    pub(crate) fn splice_lines(
        &mut self,
        line_a: usize,
        line_b: usize,
        merged: Block,
        added: usize,
        next_blk: Block,
    ) {
        let changed = self
            .runs
            .splice_lines(line_a, line_b, merged, added, next_blk);
        if changed || added != line_b - line_a {
            self.invalidate_cache();
        }
    }

    pub(crate) fn overlay_from(
        &mut self,
        dst_start: usize,
        src: &SparseBlocks,
        src_start: usize,
        src_end: usize,
    ) {
        if self.runs.overlay_from(dst_start, src, src_start, src_end) {
            self.invalidate_cache();
        }
    }

    pub(crate) fn sync(&mut self, line_count: usize, allowed_blocks: Option<u16>, text: &str) {
        if self.runs.sync(line_count, allowed_blocks, text) {
            self.invalidate_cache();
        } else {
            self.forget_cache_if_stale(line_count);
        }
    }

    /// Borrow a dense `&[Block]` slice of length `line_count` (`>= 1`).
    pub(crate) fn as_dense_slice(&self, line_count: usize) -> &[Block] {
        let line_count = line_count.max(1);
        if self.runs.is_empty() && line_count <= STATIC_PARAGRAPHS_LEN {
            return &STATIC_PARAGRAPHS[..line_count];
        }
        let cached = self
            .cache
            .get_or_init(|| Arc::from(self.runs.to_dense(line_count)));
        &cached[..line_count.min(cached.len())]
    }
}

impl Deref for BlockStore {
    type Target = SparseBlocks;

    #[inline]
    fn deref(&self) -> &SparseBlocks {
        &self.runs
    }
}

impl PartialEq for BlockStore {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.runs == other.runs
    }
}

impl Eq for BlockStore {}

impl Hash for BlockStore {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.runs.hash(state);
    }
}

impl fmt::Debug for BlockStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.runs.fmt(f)
    }
}
