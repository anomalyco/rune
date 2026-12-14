//! Shared immutable metadata slices ([`SharedSlice`]) and sparse run-length-encoded paragraph
//! block storage ([`SparseBlocks`], [`BlockStore`]).
//!
//! Plain documents (every line [`Block::Paragraph`], no marks, no soft breaks) keep `None`
//! internally — zero heap allocations, zero atomic operations on clone/drop, and `O(1)`
//! plain-text checks. Styled documents share immutable `Arc<[T]>` buffers across `TextEdit`
//! clones and undo/redo history entries, only allocating when a metadata slice actually changes.

mod shared;
mod store;

use crate::Block;

pub(crate) use shared::SharedSlice;
pub(crate) use store::{BlockStore, single_paragraph_slice};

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

/// Pushes the parts of `runs` that lie before line `before`.
fn push_runs_before(out: &mut Vec<BlockRun>, runs: &[BlockRun], before: usize) {
    for &r in runs {
        if (r.start as usize) < before {
            push_run(out, r.start as usize, (r.end as usize).min(before), r.block);
        }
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
        let Ok(line) = u32::try_from(line) else {
            return Block::Paragraph;
        };
        let runs = self.0.as_slice();
        match runs.get(runs.partition_point(|r| r.end <= line)) {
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
            let e = (r.end as usize).min(line_count);
            if let Some(lines) = out.get_mut(r.start as usize..e) {
                lines.fill(r.block);
            }
        }
        out
    }

    /// Whether every stored run ends at or before `line_count`.
    #[cfg(feature = "json")]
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
        let runs = self.0.as_slice();
        let mut cur = after_line.saturating_add(1);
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
        while idx > 0 {
            let r = runs[idx - 1];
            if (r.start as usize) > cur || cur >= (r.end as usize) || r.block != excluded {
                break;
            }
            if r.start == 0 {
                return None;
            }
            cur = r.start as usize - 1;
            idx -= 1;
        }
        Some(cur)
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
            // `push_run` adds at most one run.
            let mut out = Vec::with_capacity(1);
            push_run(&mut out, first, end, f(Block::Paragraph).normalize());
            return self.0.replace_if_changed(out);
        }
        let mut out = Vec::with_capacity(runs.len() + 2);
        let mut cur = first;
        for &r in runs {
            let (rs, re) = (r.start as usize, r.end as usize);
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
        let plain_insert =
            merged == Block::Paragraph && (added == 0 || next_blk == Block::Paragraph);
        if runs.is_empty() && plain_insert {
            return false;
        }
        if removed == 0 && added == 0 {
            return self.set(line_a, merged);
        }
        if plain_insert && runs.last().is_some_and(|r| (r.end as usize) <= line_a) {
            return false;
        }
        let mut out = Vec::with_capacity(runs.len() + 2);
        push_runs_before(&mut out, runs, line_a);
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
        push_runs_before(&mut out, runs, dst_start);
        for &r in src.runs() {
            // Offsets into `src_start..src_end`; runs outside it come out empty.
            let s = (r.start as usize).max(src_start) - src_start;
            let e = (r.end as usize).min(src_end).saturating_sub(src_start);
            push_run(&mut out, dst_start + s, dst_start + e, r.block);
        }
        for &r in runs {
            if (r.end as usize) > dst_end {
                let s = (r.start as usize).max(dst_end);
                push_run(&mut out, s, r.end as usize, r.block);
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
        if all_ok && (!has_rule || non_empty_rules(runs, text).next().is_none()) {
            return false;
        }
        let bad_rules: Vec<usize> = if has_rule {
            non_empty_rules(runs, text).collect()
        } else {
            Vec::new()
        };
        let mut bad_rules = bad_rules.into_iter().peekable();
        let mut out = Vec::with_capacity(runs.len());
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
            if blk == Block::Rule {
                // Split the rule run around every non-empty line in `s..e`.
                let mut cur = s;
                while let Some(bad) = bad_rules.next_if(|&bad| bad < e) {
                    if bad >= s {
                        push_run(&mut out, cur, bad, Block::Rule);
                        cur = bad + 1;
                    }
                }
                push_run(&mut out, cur, e, Block::Rule);
            } else {
                push_run(&mut out, s, e, blk);
            }
        }
        self.0.replace_if_changed(out)
    }
}

/// Ascending indices of `text` lines that are non-empty and covered by a [`Block::Rule`] run.
fn non_empty_rules<'a>(runs: &'a [BlockRun], text: &'a str) -> impl Iterator<Item = usize> + 'a {
    let mut cursor = 0;
    text.split('\n').enumerate().filter_map(move |(line, s)| {
        if s.is_empty() {
            return None;
        }
        while cursor < runs.len() && (runs[cursor].end as usize) <= line {
            cursor += 1;
        }
        let r = runs.get(cursor)?;
        ((r.start as usize) <= line && r.block == Block::Rule).then_some(line)
    })
}
