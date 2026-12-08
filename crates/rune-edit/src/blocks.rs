//! Shared immutable metadata slices ([`SharedSlice`]) and sparse run-length-encoded paragraph
//! block storage ([`SparseBlocks`], [`BlockStore`]).
//!
//! Plain documents (every line [`Block::Paragraph`], no marks, no soft breaks) keep `None`
//! internally — zero heap allocations, zero atomic operations on clone/drop, and `O(1)`
//! plain-text checks. Styled documents share immutable `Arc<[T]>` buffers across `TextEdit`
//! clones and undo/redo history entries, only allocating when a metadata slice actually changes.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use crate::Block;

/// Immutable reference-counted slice with zero allocation and zero atomic ops when empty.
///
/// Invariant: `Some(arc)` is always non-empty.
pub(crate) struct SharedSlice<T>(Option<Arc<[T]>>);

impl<T> SharedSlice<T> {
    pub(crate) const EMPTY: Self = Self(None);

    pub(crate) fn from_vec(v: Vec<T>) -> Self {
        if v.is_empty() {
            Self(None)
        } else {
            Self(Some(Arc::from(v)))
        }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[T] {
        self.0.as_deref().unwrap_or(&[])
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.0 = None;
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    #[inline]
    pub(crate) fn data_ptr(&self) -> Option<usize> {
        self.0.as_ref().map(|a| Arc::as_ptr(a).cast::<()>() as usize)
    }

    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        std::mem::size_of_val(self.as_slice())
    }

    pub(crate) fn replace_if_changed(&mut self, v: Vec<T>) -> bool
    where
        T: PartialEq,
    {
        if v.as_slice() == self.as_slice() {
            return false;
        }
        *self = Self::from_vec(v);
        true
    }

    pub(crate) fn to_vec_cloned(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.as_slice().to_vec()
    }

    pub(crate) fn push(&mut self, value: T)
    where
        T: Clone,
    {
        let mut v = Vec::with_capacity(self.len() + 1);
        v.extend_from_slice(self.as_slice());
        v.push(value);
        self.0 = Some(Arc::from(v));
    }

    pub(crate) fn extend_from_iter(&mut self, iter: impl IntoIterator<Item = T>)
    where
        T: Clone,
    {
        let mut iter = iter.into_iter().peekable();
        if iter.peek().is_none() {
            return;
        }
        let (lo, _) = iter.size_hint();
        let mut v = Vec::with_capacity(self.len() + lo);
        v.extend_from_slice(self.as_slice());
        v.extend(iter);
        self.0 = Some(Arc::from(v));
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool)
    where
        T: Clone,
    {
        let s = self.as_slice();
        if s.iter().all(&mut keep) {
            return;
        }
        let v: Vec<T> = s.iter().filter(|item| keep(item)).cloned().collect();
        *self = Self::from_vec(v);
    }
}

impl<T> Default for SharedSlice<T> {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<T> Clone for SharedSlice<T> {
    #[inline]
    fn clone(&self) -> Self {
        Self(self.0.as_ref().map(Arc::clone))
    }
}

impl<T: PartialEq> PartialEq for SharedSlice<T> {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || **a == **b,
            _ => false,
        }
    }
}

impl<T: Eq> Eq for SharedSlice<T> {}

impl<T: Hash> Hash for SharedSlice<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_slice().hash(state);
    }
}

impl<T: fmt::Debug> fmt::Debug for SharedSlice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T> Deref for SharedSlice<T> {
    type Target = [T];

    #[inline]
    fn deref(&self) -> &[T] {
        self.as_slice()
    }
}

impl<'a, T> IntoIterator for &'a SharedSlice<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;

    #[inline]
    fn into_iter(self) -> Self::IntoIter {
        self.as_slice().iter()
    }
}

/// Half-open run of consecutive `\n`-delimited lines `start..end` sharing a non-`Paragraph`
/// [`Block`].
///
/// Invariants inside [`SparseBlocks`]:
/// - `start < end`
/// - `block != Block::Paragraph`
/// - sorted strictly ascending and disjoint (`prev.end <= next.start`)
/// - adjacent runs carry distinct blocks (`prev.end == next.start => prev.block != next.block`)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BlockRun {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) block: Block,
}

fn push_run(out: &mut Vec<BlockRun>, start: usize, end: usize, block: Block) {
    let start = u32::try_from(start).unwrap_or(u32::MAX);
    let end = u32::try_from(end).unwrap_or(u32::MAX);
    if start >= end || block == Block::Paragraph {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.end == start
        && last.block == block
    {
        last.end = end;
    } else {
        out.push(BlockRun { start, end, block });
    }
}

/// Immutable, shared sparse representation of per-line [`Block`] attributes.
///
/// Empty (`None`) whenever every line in the document is [`Block::Paragraph`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct SparseBlocks(SharedSlice<BlockRun>);

impl SparseBlocks {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[inline]
    pub(crate) fn runs(&self) -> &[BlockRun] {
        self.0.as_slice()
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        self.0.ptr_eq(&other.0)
    }

    #[inline]
    pub(crate) fn data_ptr(&self) -> Option<usize> {
        self.0.data_ptr()
    }

    #[inline]
    pub(crate) fn bytes(&self) -> usize {
        self.0.bytes()
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// Block attribute for 0-based `line` (`Block::Paragraph` if unstyled or past the last run).
    #[inline]
    pub(crate) fn get(&self, line: usize) -> Block {
        let runs = self.0.as_slice();
        if runs.is_empty() {
            return Block::Paragraph;
        }
        let Ok(line) = u32::try_from(line) else {
            return Block::Paragraph;
        };
        let idx = runs.partition_point(|r| r.end <= line);
        match runs.get(idx) {
            Some(r) if r.start <= line => r.block,
            _ => Block::Paragraph,
        }
    }

    /// Whether any non-paragraph line equals `block` (`block` must not be `Block::Paragraph`).
    #[inline]
    pub(crate) fn contains(&self, block: Block) -> bool {
        debug_assert_ne!(block, Block::Paragraph);
        self.0.iter().any(|r| r.block == block)
    }

    /// Whether any non-paragraph run matches `f`.
    #[inline]
    pub(crate) fn any(&self, f: impl Fn(Block) -> bool) -> bool {
        self.0.iter().any(|r| f(r.block))
    }

    /// Build canonical sparse runs from a dense slice, normalizing each block value.
    pub(crate) fn from_dense(blocks: &[Block]) -> Self {
        let mut out = Vec::new();
        for (i, &b) in blocks.iter().enumerate() {
            push_run(&mut out, i, i + 1, b.normalize());
        }
        Self(SharedSlice::from_vec(out))
    }

    /// Materialize a dense per-line vector of length `line_count`.
    pub(crate) fn to_dense(&self, line_count: usize) -> Vec<Block> {
        let mut out = vec![Block::Paragraph; line_count];
        for r in self.0.as_slice() {
            let s = (r.start as usize).min(line_count);
            let e = (r.end as usize).min(line_count);
            if s < e {
                out[s..e].fill(r.block);
            }
        }
        out
    }

    /// Whether every stored run ends at or before `line_count`.
    pub(crate) fn fits_lines(&self, line_count: usize) -> bool {
        self.0.last().is_none_or(|r| (r.end as usize) <= line_count)
    }

    /// Smallest line `l` in `(after_line + 1)..line_count` whose block differs from `excluded`.
    pub(crate) fn find_next_not(
        &self,
        after_line: usize,
        line_count: usize,
        excluded: Block,
    ) -> Option<usize> {
        debug_assert_ne!(excluded, Block::Paragraph);
        let start = after_line.saturating_add(1);
        if start >= line_count {
            return None;
        }
        let runs = self.0.as_slice();
        let mut cur = start;
        let mut idx = runs.partition_point(|r| (r.end as usize) <= cur);
        while cur < line_count {
            match runs.get(idx) {
                Some(r) if (r.start as usize) <= cur && r.block == excluded => {
                    cur = r.end as usize;
                    idx += 1;
                }
                _ => return Some(cur),
            }
        }
        None
    }

    /// Largest line `l` in `0..before_line` whose block differs from `excluded`.
    pub(crate) fn find_prev_not(&self, before_line: usize, excluded: Block) -> Option<usize> {
        debug_assert_ne!(excluded, Block::Paragraph);
        if before_line == 0 {
            return None;
        }
        let runs = self.0.as_slice();
        let mut cur = before_line - 1;
        let mut idx = runs.partition_point(|r| (r.start as usize) <= cur);
        loop {
            if idx > 0 {
                let r = runs[idx - 1];
                if (r.start as usize) <= cur && cur < (r.end as usize) && r.block == excluded {
                    if r.start == 0 {
                        return None;
                    }
                    cur = r.start as usize - 1;
                    idx -= 1;
                    continue;
                }
            }
            return Some(cur);
        }
    }

    pub(crate) fn set(&mut self, line: usize, block: Block) -> bool {
        let block = block.normalize();
        if self.get(line) == block {
            return false;
        }
        self.update_range(line, line, |_| block)
    }

    /// Apply pure block transform `f` to every line in `first..=last`.
    pub(crate) fn update_range(
        &mut self,
        first: usize,
        last: usize,
        mut f: impl FnMut(Block) -> Block,
    ) -> bool {
        if first > last {
            return false;
        }
        let end = last.saturating_add(1);
        let runs = self.0.as_slice();
        if runs.is_empty() {
            let b = f(Block::Paragraph).normalize();
            if b == Block::Paragraph {
                return false;
            }
            let mut out = Vec::with_capacity(1);
            push_run(&mut out, first, end, b);
            return self.0.replace_if_changed(out);
        }
        let mut out = Vec::with_capacity(runs.len() + 2);
        let mut cur = first;
        for &r in runs {
            let rs = r.start as usize;
            let re = r.end as usize;
            if re <= first {
                push_run(&mut out, rs, re, r.block);
                continue;
            }
            if rs >= end {
                if cur < end {
                    push_run(&mut out, cur, end, f(Block::Paragraph).normalize());
                    cur = end;
                }
                push_run(&mut out, rs, re, r.block);
                continue;
            }
            if rs < first {
                push_run(&mut out, rs, first, r.block);
            }
            let ov_s = rs.max(cur);
            if cur < ov_s {
                push_run(&mut out, cur, ov_s, f(Block::Paragraph).normalize());
            }
            let ov_e = re.min(end);
            if ov_s < ov_e {
                push_run(&mut out, ov_s, ov_e, f(r.block).normalize());
                cur = ov_e;
            }
            if re > end {
                push_run(&mut out, end, re, r.block);
            }
        }
        if cur < end {
            push_run(&mut out, cur, end, f(Block::Paragraph).normalize());
        }
        self.0.replace_if_changed(out)
    }

    /// Merge lines `line_a..=line_b` into `merged`, insert `added` copies of `next_blk` after
    /// `line_a`, and shift all runs after `line_b` by `added - (line_b - line_a)`.
    pub(crate) fn splice_lines(
        &mut self,
        line_a: usize,
        line_b: usize,
        merged: Block,
        added: usize,
        next_blk: Block,
    ) -> bool {
        let merged = merged.normalize();
        let next_blk = next_blk.normalize();
        let removed = line_b - line_a;
        let runs = self.0.as_slice();
        if runs.is_empty()
            && merged == Block::Paragraph
            && (added == 0 || next_blk == Block::Paragraph)
        {
            return false;
        }
        if removed == 0 && added == 0 {
            return self.set(line_a, merged);
        }
        if runs.last().is_some_and(|r| (r.end as usize) <= line_a)
            && merged == Block::Paragraph
            && (added == 0 || next_blk == Block::Paragraph)
        {
            return false;
        }
        let mut out = Vec::with_capacity(runs.len() + 2);
        for &r in runs {
            if (r.start as usize) < line_a {
                push_run(&mut out, r.start as usize, (r.end as usize).min(line_a), r.block);
            }
        }
        push_run(&mut out, line_a, line_a + 1, merged);
        if added > 0 {
            push_run(&mut out, line_a + 1, line_a + 1 + added, next_blk);
        }
        let tail = line_b + 1;
        for &r in runs {
            if (r.end as usize) > tail {
                let s = (r.start as usize).max(tail) - removed + added;
                let e = (r.end as usize) - removed + added;
                push_run(&mut out, s, e, r.block);
            }
        }
        self.0.replace_if_changed(out)
    }

    /// Overwrite `dst_start..dst_start + (src_end - src_start)` with `src[src_start..src_end]`.
    pub(crate) fn overlay_from(
        &mut self,
        dst_start: usize,
        src: &SparseBlocks,
        src_start: usize,
        src_end: usize,
    ) -> bool {
        if src_start >= src_end {
            return false;
        }
        let dst_end = dst_start + (src_end - src_start);
        let runs = self.0.as_slice();
        if runs.is_empty() && src.is_empty() {
            return false;
        }
        let mut out = Vec::with_capacity(runs.len() + src.runs().len() + 1);
        for &r in runs {
            if (r.start as usize) < dst_start {
                push_run(&mut out, r.start as usize, (r.end as usize).min(dst_start), r.block);
            }
        }
        for &r in src.runs() {
            let s = (r.start as usize).max(src_start);
            let e = (r.end as usize).min(src_end);
            if s < e {
                push_run(
                    &mut out,
                    dst_start + (s - src_start),
                    dst_start + (e - src_start),
                    r.block,
                );
            }
        }
        for &r in runs {
            if (r.end as usize) > dst_end {
                push_run(&mut out, (r.start as usize).max(dst_end), r.end as usize, r.block);
            }
        }
        self.0.replace_if_changed(out)
    }

    /// Truncate runs past `line_count`, normalize values, drop disallowed kinds, and demote any
    /// non-empty [`Block::Rule`] line to [`Block::Paragraph`].
    pub(crate) fn sync(
        &mut self,
        line_count: usize,
        allowed_blocks: Option<u16>,
        text: &str,
    ) -> bool {
        let runs = self.0.as_slice();
        if runs.is_empty() {
            return false;
        }
        let has_rule = runs.iter().any(|r| r.block == Block::Rule);
        let all_ok = runs.iter().all(|r| {
            (r.end as usize) <= line_count
                && r.block.normalize() == r.block
                && allowed_blocks.is_none_or(|bits| bits & r.block.kind_bit() != 0)
        });
        if all_ok && (!has_rule || !any_non_empty_rule(runs, text)) {
            return false;
        }
        let bad_rules = if has_rule {
            collect_non_empty_rules(runs, text)
        } else {
            Vec::new()
        };
        let mut out = Vec::with_capacity(runs.len());
        let mut bad_idx = 0;
        for &r in runs {
            let s = (r.start as usize).min(line_count);
            let e = (r.end as usize).min(line_count);
            if s >= e {
                continue;
            }
            let mut blk = r.block.normalize();
            if let Some(bits) = allowed_blocks
                && bits & blk.kind_bit() == 0
            {
                blk = Block::Paragraph;
            }
            if blk == Block::Rule && !bad_rules.is_empty() {
                while bad_idx < bad_rules.len() && bad_rules[bad_idx] < s {
                    bad_idx += 1;
                }
                let mut cur = s;
                while bad_idx < bad_rules.len() && bad_rules[bad_idx] < e {
                    let bad = bad_rules[bad_idx];
                    push_run(&mut out, cur, bad, Block::Rule);
                    cur = bad + 1;
                    bad_idx += 1;
                }
                push_run(&mut out, cur, e, Block::Rule);
            } else {
                push_run(&mut out, s, e, blk);
            }
        }
        self.0.replace_if_changed(out)
    }
}

fn is_rule_at(runs: &[BlockRun], cursor: &mut usize, line: usize) -> bool {
    while *cursor < runs.len() && (runs[*cursor].end as usize) <= line {
        *cursor += 1;
    }
    runs.get(*cursor)
        .is_some_and(|r| (r.start as usize) <= line && r.block == Block::Rule)
}

fn any_non_empty_rule(runs: &[BlockRun], text: &str) -> bool {
    let mut cursor = 0;
    let mut line_start = 0;
    let mut idx = 0;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            if line_start < i && is_rule_at(runs, &mut cursor, idx) {
                return true;
            }
            line_start = i + 1;
            idx += 1;
        }
    }
    line_start < text.len() && is_rule_at(runs, &mut cursor, idx)
}

fn collect_non_empty_rules(runs: &[BlockRun], text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    let mut cursor = 0;
    let mut line_start = 0;
    let mut idx = 0;
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' {
            if line_start < i && is_rule_at(runs, &mut cursor, idx) {
                out.push(idx);
            }
            line_start = i + 1;
            idx += 1;
        }
    }
    if line_start < text.len() && is_rule_at(runs, &mut cursor, idx) {
        out.push(idx);
    }
    out
}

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
        if self.cache.get().is_some() {
            self.cache = OnceLock::new();
        }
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
        let changed = self.runs.splice_lines(line_a, line_b, merged, added, next_blk);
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
        let cached = self.cache.get_or_init(|| Arc::from(self.runs.to_dense(line_count)));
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
