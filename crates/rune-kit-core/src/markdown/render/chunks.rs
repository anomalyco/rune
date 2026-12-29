//! Two-level hierarchical memo chunking for settled top-level blocks in streaming Markdown.
//!
//! Above [`LEAF_SIZE`] blocks, settled prefixes (`0..blocks.len() - 1`) are grouped into fixed
//! `g{group}` (`1,024`-block) and `c{leaf}` (`32`-block) columns so appending to the trailing
//! block performs `O(N / 1024)` memo lookups in `Markdown::build`, keeps Taffy fan-out `<= 32`
//! per container, and reuses entire `1,024`-block flattened subtrees in `Commit`.
//!
//! Every block keeps its permanent path `g{i / 1024}/c{(i % 1024) / 32}/b{i}` once chunking
//! activates (`blocks.len() > LEAF_SIZE`), whether a group/leaf is memoised whole or rendered
//! child-by-child because it is still growing or holds an un-memoisable block (math, open
//! fence, unkeyed callback, active find highlights).

use std::hash::Hash;

use super::super::*;
use super::{Renderer, collapsed_bottom};
use crate::markdown::memo::PairHasher;

/// Blocks per leaf chunk (`c{leaf}`).
pub(in crate::markdown) const LEAF_SIZE: usize = 32;
/// Leaf chunks per group chunk (`g{group}`).
pub(in crate::markdown) const GROUP_SIZE: usize = 32;
/// Blocks per full group chunk (`32 * 32 = 1,024`).
pub(in crate::markdown) const GROUP_BLOCKS: usize = LEAF_SIZE * GROUP_SIZE;

const CHUNK_OPEN_SOURCE: u8 = 1 << 0;
const CHUNK_MATH_FENCE: u8 = 1 << 1;
const CHUNK_TASK: u8 = 1 << 2;
const CHUNK_LINK: u8 = 1 << 3;
const CHUNK_DEEP_TAIL: u8 = 1 << 4;
const CHUNK_ENDS_HEADING: u8 = 1 << 5;
const CHUNK_TABLE: u8 = 1 << 6;

const LEAF_MEMO_TAG: u8 = 7;
const GROUP_MEMO_TAG: u8 = 8;

#[inline]
fn f32_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// Carried across adjacent top-level blocks and chunk boundaries so collapsed margins and
/// inherited paragraph direction match flat rendering pixel-for-pixel.
#[derive(Clone, Copy)]
pub(super) struct BlockCursor {
    pub(super) prev_mb: f32,
    pub(super) after_heading: bool,
    pub(super) last_dir: Option<rune::Direction>,
}

/// Style-independent summary of a full settled leaf (`32` blocks) or group (`1,024` blocks).
#[derive(Clone, Copy)]
pub(in crate::markdown) struct ChunkSummary {
    content_digest: (u64, u64),
    sources_digest: (u64, u64),
    tasks_digest: (u64, u64),
    flags: u8,
    meta_flags: u8,
    first_dir: Option<rune::Direction>,
    last_dir: Option<rune::Direction>,
    src_n: u32,
    diff_n: u32,
    task_n: u32,
    src_end: u32,
    task_end: u32,
}

/// Incrementally maintained summaries for full settled leaves and groups of a parsed stream.
#[derive(Clone, Default)]
pub(in crate::markdown) struct ChunkIndex {
    leaves: Vec<ChunkSummary>,
    leaf_prefix_hashes: Vec<(u64, u64)>,
    groups: Vec<ChunkSummary>,
}

impl ChunkIndex {
    /// Truncates summaries invalidated at or after `valid_blocks` and appends summaries for any
    /// newly settled full leaves and groups (`0..blocks.len() - 1`).
    pub(in crate::markdown) fn sync(
        &mut self,
        valid_blocks: usize,
        blocks: &[Block],
        meta: &[Rc<memo::PreBlock>],
        sources: &[Source],
        tasks: &[Option<(TaskState, usize)>],
        maps: &[BlockMap],
    ) {
        let settled = blocks.len().min(meta.len()).saturating_sub(1);
        let keep_leaves = valid_blocks.min(settled) / LEAF_SIZE;
        self.leaves.truncate(keep_leaves);
        self.leaf_prefix_hashes.truncate(keep_leaves);
        let keep_groups = keep_leaves / GROUP_SIZE;
        self.groups.truncate(keep_groups);

        let target_leaves = settled / LEAF_SIZE;
        if target_leaves > self.leaves.len() {
            let add = target_leaves - self.leaves.len();
            self.leaves.reserve(add);
            self.leaf_prefix_hashes.reserve(add);
            let mut acc = self.leaf_prefix_hashes.last().copied().unwrap_or((0, 0));
            for k in self.leaves.len()..target_leaves {
                let start = k * LEAF_SIZE;
                let end = start + LEAF_SIZE;
                let (src_at, task_at) = self
                    .leaves
                    .last()
                    .map_or((0usize, 0usize), |prev| (prev.src_end as usize, prev.task_end as usize));
                let summary = summarize_leaf(
                    &blocks[start..end],
                    &meta[start..end],
                    maps.get(start..end).unwrap_or(&[]),
                    sources,
                    tasks,
                    src_at,
                    task_at,
                );
                let mut h = PairHasher::new();
                (acc, summary.leaf_digest()).hash(&mut h);
                acc = h.finish128();
                self.leaf_prefix_hashes.push(acc);
                self.leaves.push(summary);
            }
        }

        let target_groups = target_leaves / GROUP_SIZE;
        if target_groups > self.groups.len() {
            self.groups.reserve(target_groups - self.groups.len());
            for g in self.groups.len()..target_groups {
                let l0 = g * GROUP_SIZE;
                self.groups.push(summarize_group(&self.leaves[l0..l0 + GROUP_SIZE]));
            }
        }
    }

    /// First strong direction across `meta`, skipping `1,024`-block neutral groups in `O(1)`.
    pub(in crate::markdown) fn root_dir(&self, meta: &[Rc<memo::PreBlock>]) -> Option<rune::Direction> {
        if let Some(d) = self.groups.iter().find_map(|g| g.first_dir) {
            return Some(d);
        }
        let leaf_from = self.groups.len() * GROUP_SIZE;
        if let Some(d) = self.leaves.get(leaf_from..).into_iter().flatten().find_map(|l| l.first_dir) {
            return Some(d);
        }
        let block_from = self.leaves.len() * LEAF_SIZE;
        meta.get(block_from..).into_iter().flatten().find_map(|p| p.dir)
    }

    /// Heap bytes owned by the summary vectors (including spare capacity).
    pub(in crate::markdown) fn heap_bytes(&self) -> usize {
        (self.leaves.capacity() + self.groups.capacity()) * std::mem::size_of::<ChunkSummary>()
            + self.leaf_prefix_hashes.capacity() * std::mem::size_of::<(u64, u64)>()
    }

    /// Releases excess capacity (> 25% slack) from summary vectors while idle.
    pub(in crate::markdown) fn trim_slack(&mut self) {
        if self.leaves.capacity() > self.leaves.len() + self.leaves.len() / 4 {
            self.leaves.shrink_to_fit();
        }
        if self.leaf_prefix_hashes.capacity() > self.leaf_prefix_hashes.len() + self.leaf_prefix_hashes.len() / 4 {
            self.leaf_prefix_hashes.shrink_to_fit();
        }
        if self.groups.capacity() > self.groups.len() + self.groups.len() / 4 {
            self.groups.shrink_to_fit();
        }
    }

    /// Settled 32-block leaf summaries maintained incrementally across streaming appends.
    #[inline]
    pub(in crate::markdown) fn leaves(&self) -> &[ChunkSummary] {
        &self.leaves
    }

    /// Rolling 128-bit digest of `leaves[0..count]` in `O(1)` (`Some((0, 0))` for `count == 0`).
    #[inline]
    pub(super) fn leaf_prefix_hash(&self, count: usize) -> Option<(u64, u64)> {
        if count == 0 {
            Some((0, 0))
        } else {
            self.leaf_prefix_hashes.get(count - 1).copied()
        }
    }
}

impl ChunkSummary {
    /// Combined 128-bit digest of this 32-block leaf's content, sources, tasks, and counts.
    #[inline]
    pub(super) fn leaf_digest(&self) -> (u64, u64) {
        let mut h = PairHasher::new();
        (
            self.content_digest,
            self.sources_digest,
            self.tasks_digest,
            self.src_n,
            self.diff_n,
            self.task_n,
        )
            .hash(&mut h);
        h.finish128()
    }
}

fn summarize_leaf(
    blocks: &[Block],
    meta: &[Rc<memo::PreBlock>],
    maps: &[BlockMap],
    sources: &[Source],
    tasks: &[Option<(TaskState, usize)>],
    src_at: usize,
    task_at: usize,
) -> ChunkSummary {
    let mut ch = PairHasher::new();
    let (mut flags, mut meta_flags) = (0u8, 0u8);
    let (mut first_dir, mut last_dir) = (None, None);
    let (mut src_n, mut diff_n, mut task_n) = (0u32, 0u32, 0u32);
    for (k, pb) in meta.iter().enumerate() {
        pb.digest.hash(&mut ch);
        flags |= pb.flags;
        if pb.has_table() {
            meta_flags |= CHUNK_TABLE;
        }
        if !pb.links().is_empty() {
            meta_flags |= CHUNK_LINK;
        }
        if matches!(maps.get(k), Some(BlockMap::DeepTail { .. })) {
            meta_flags |= CHUNK_DEEP_TAIL;
        }
        if let Some(d) = pb.dir {
            if first_dir.is_none() {
                first_dir = Some(d);
            }
            last_dir = Some(d);
        }
        src_n = src_n.saturating_add(pb.src_n());
        diff_n = diff_n.saturating_add(pb.diff_n());
        task_n = task_n.saturating_add(pb.task_n());
    }
    if matches!(blocks.last(), Some(Block::Heading(..))) {
        meta_flags |= CHUNK_ENDS_HEADING;
    }

    let src_end = src_at.saturating_add(src_n as usize);
    let sources_digest = if src_n == 0 {
        (0, 0)
    } else if let Some(slice) = sources.get(src_at..src_end) {
        let mut sh = PairHasher::new();
        for s in slice {
            if s.open {
                meta_flags |= CHUNK_OPEN_SOURCE;
            }
            if super::super::renderers::is_math_fence(s.lang.as_deref()) {
                meta_flags |= CHUNK_MATH_FENCE;
            }
            (&s.lang, s.len, s.coloured, s.open).hash(&mut sh);
        }
        sh.finish128()
    } else {
        meta_flags |= CHUNK_OPEN_SOURCE;
        (0, 0)
    };

    let task_end = task_at.saturating_add(task_n as usize);
    let tasks_digest = if task_n == 0 {
        (0, 0)
    } else if let Some(slice) = tasks.get(task_at..task_end) {
        if slice.iter().any(Option::is_some) {
            meta_flags |= CHUNK_TASK;
        }
        let mut th = PairHasher::new();
        slice.hash(&mut th);
        th.finish128()
    } else {
        meta_flags |= CHUNK_OPEN_SOURCE;
        (0, 0)
    };

    ChunkSummary {
        content_digest: ch.finish128(),
        sources_digest,
        tasks_digest,
        flags,
        meta_flags,
        first_dir,
        last_dir,
        src_n,
        diff_n,
        task_n,
        src_end: src_end.min(u32::MAX as usize) as u32,
        task_end: task_end.min(u32::MAX as usize) as u32,
    }
}

fn summarize_group(leaves: &[ChunkSummary]) -> ChunkSummary {
    let mut ch = PairHasher::new();
    let (mut flags, mut meta_flags) = (0u8, 0u8);
    let (mut first_dir, mut last_dir) = (None, None);
    let (mut src_n, mut diff_n, mut task_n) = (0u32, 0u32, 0u32);
    for l in leaves {
        l.content_digest.hash(&mut ch);
        flags |= l.flags;
        meta_flags |= l.meta_flags & !CHUNK_ENDS_HEADING;
        if first_dir.is_none() {
            first_dir = l.first_dir;
        }
        if l.last_dir.is_some() {
            last_dir = l.last_dir;
        }
        src_n = src_n.saturating_add(l.src_n);
        diff_n = diff_n.saturating_add(l.diff_n);
        task_n = task_n.saturating_add(l.task_n);
    }
    if leaves.last().is_some_and(|l| l.meta_flags & CHUNK_ENDS_HEADING != 0) {
        meta_flags |= CHUNK_ENDS_HEADING;
    }

    let sources_digest = if src_n == 0 {
        (0, 0)
    } else {
        let mut sh = PairHasher::new();
        for l in leaves {
            (l.src_n, l.sources_digest).hash(&mut sh);
        }
        sh.finish128()
    };
    let tasks_digest = if task_n == 0 {
        (0, 0)
    } else {
        let mut th = PairHasher::new();
        for l in leaves {
            (l.task_n, l.tasks_digest).hash(&mut th);
        }
        th.finish128()
    };
    let (src_end, task_end) = leaves.last().map_or((0, 0), |l| (l.src_end, l.task_end));

    ChunkSummary {
        content_digest: ch.finish128(),
        sources_digest,
        tasks_digest,
        flags,
        meta_flags,
        first_dir,
        last_dir,
        src_n,
        diff_n,
        task_n,
        src_end,
        task_end,
    }
}

#[cfg(test)]
thread_local! {
    static MEMO_LOOKUPS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(in crate::markdown) fn reset_memo_lookups() {
    MEMO_LOOKUPS.set(0);
}

#[cfg(test)]
pub(in crate::markdown) fn memo_lookups() -> usize {
    MEMO_LOOKUPS.get()
}

#[inline]
pub(super) fn note_memo_lookup() {
    #[cfg(test)]
    MEMO_LOOKUPS.set(MEMO_LOOKUPS.get() + 1);
}

impl Renderer<'_> {
    fn settled_chunk_digest(
        &self,
        tag: u8,
        start: usize,
        end: usize,
        cursor: BlockCursor,
        summary: &ChunkSummary,
        src_at: usize,
        task_at: usize,
    ) -> Option<(u64, u64)> {
        if !self.highlights.is_empty() || self.emoji.is_some() || !self.can_memo_inline_text() {
            return None;
        }
        if summary.meta_flags & (CHUNK_OPEN_SOURCE | CHUNK_MATH_FENCE | CHUNK_DEEP_TAIL) != 0 {
            return None;
        }
        if self.on_task.is_some() && !self.tasks_read_only && summary.meta_flags & CHUNK_TASK != 0 {
            return None;
        }
        if self.code_link.is_some() && summary.flags & memo::HAS_INLINE_CODE != 0 {
            return None;
        }
        let has_link = summary.meta_flags & CHUNK_LINK != 0;
        if has_link && (self.link_targets.is_some() || self.has_unkeyed_link_url_callbacks()) {
            return None;
        }
        if !self.can_memo_flags(summary.flags) || !self.can_memo_links(has_link) {
            return None;
        }
        if src_at.checked_add(summary.src_n as usize).is_none_or(|e| e > self.sources.len())
            || task_at.checked_add(summary.task_n as usize).is_none_or(|e| e > self.tasks.len())
        {
            return None;
        }
        let mut h = PairHasher::new();
        (
            tag,
            self.base_hash(),
            start,
            end,
            f32_bits(cursor.prev_mb),
            cursor.after_heading,
            cursor.last_dir,
            summary.content_digest,
        )
            .hash(&mut h);
        if start == 0 {
            self.stable_block_paths.hash(&mut h);
        }
        if summary.meta_flags & CHUNK_TABLE != 0 {
            if self.s.table_shrink == crate::markdown::TableShrink::Optimal && self.scroll_wide {
                if self.streaming || !self.hash_optimal_table_memo(&mut h) {
                    return None;
                }
            }
            if let Some(w) = &self.table_wire {
                if w.any_unkeyed() { return None; }
                w.keys().hash(&mut h);
            }
        }
        if self.block_reads_text_width(summary.flags, summary.meta_flags & CHUNK_TABLE != 0) {
            self.s.text_width.map(f32_bits).hash(&mut h);
        }
        if has_link {
            self.hash_link_keys(&mut h);
        }
        if summary.flags & memo::HAS_CODE != 0 {
            if summary.src_n > 0 {
                let srcs = &self.sources[src_at..src_at + summary.src_n as usize];
                if srcs.iter().any(|s| super::super::renderers::has_global_code_hook(s.lang.as_deref())) {
                    return None;
                }
                for s in srcs {
                    super::super::renderers::lang_generation(s.lang.as_deref()).hash(&mut h);
                }
            }
            let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
            (self.wrap_code_default(), keys).hash(&mut h);
        }
        if summary.flags & memo::HAS_MERMAID != 0 {
            (self.diagram_frame_key, super::super::renderers::diagram_generation()).hash(&mut h);
            #[cfg(feature = "mermaid")]
            {
                let ready_gen = crate::mermaid::web_ready_generation();
                if ready_gen != 0 {
                    ready_gen.hash(&mut h);
                }
            }
        }
        if summary.flags & memo::HAS_QUOTE != 0 {
            self.alert_title.as_ref().map(|w| (w.type_id, self.alert_title_key)).hash(&mut h);
        }
        if summary.src_n > 0 {
            (src_at, summary.sources_digest).hash(&mut h);
        }
        if summary.task_n > 0 {
            (task_at, summary.tasks_digest).hash(&mut h);
        }
        Some(h.finish128())
    }

    fn advance_chunk_state(&self, blocks: &[Block], end: usize, summary: &ChunkSummary, cursor: &mut BlockCursor, src_at: usize, diff_at: usize, task_at: usize) {
        self.next_source.set(src_at + summary.src_n as usize);
        self.next_diff.set(diff_at + summary.diff_n as usize);
        self.next_task.set(task_at + summary.task_n as usize);
        cursor.prev_mb = collapsed_bottom(&blocks[end - 1], self.s, end - 1, false);
        cursor.after_heading = summary.meta_flags & CHUNK_ENDS_HEADING != 0;
        if let Some(d) = summary.last_dir {
            cursor.last_dir = Some(d);
        }
    }

    pub(super) fn chunked_top_level_blocks(
        &self,
        blocks: &[Block],
        pre: &[Rc<memo::PreBlock>],
        maps: &[BlockMap],
        dirs: &bidi::Dirs,
        chunks: &ChunkIndex,
    ) -> El {
        let n = blocks.len();
        let settled = n.saturating_sub(1);
        let group_count = n.div_ceil(GROUP_BLOCKS);
        let mut cursor = BlockCursor { prev_mb: 0.0, after_heading: false, last_dir: self.tentative };
        let promote_quiet_prefix = self.streaming && !self.stable_block_paths;
        let finish_leaf = |leaf: El, g: usize, c: usize| {
            let e = leaf.key(format!("c{c}"));
            if promote_quiet_prefix && g == 0 && c == 0 { e.mount_whole() } else { e }
        };
        let mut root = if promote_quiet_prefix { col().w_full().child_exit(rune::Transition::none()) } else { col().w_full() };
        let mut quote_plain_cache = plain::QuotePlainCache::default();

        for g in 0..group_count {
            let g_start = g * GROUP_BLOCKS;
            let g_end = (g_start + GROUP_BLOCKS).min(n);
            if g_end <= settled
                && let Some(summary) = chunks.groups.get(g)
            {
                let (src_at, diff_at, task_at) = (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                if let Some(digest) = self.settled_chunk_digest(GROUP_MEMO_TAG, g_start, g_end, cursor, summary, src_at, task_at) {
                    let entry_cursor = cursor;
                    note_memo_lookup();
                    let group_el = rune::memo::cached(digest, || {
                        memo::note_block_builds(g_end - g_start);
                        self.next_source.set(src_at);
                        self.next_diff.set(diff_at);
                        self.next_task.set(task_at);
                        let mut sub = entry_cursor;
                        let mut sub_qpc = plain::QuotePlainCache::default();
                        let mut g_col = col().key(format!("g{g}")).w_full();
                        for c in 0..GROUP_SIZE {
                            let l_start = g_start + c * LEAF_SIZE;
                            let l_end = l_start + LEAF_SIZE;
                            let leaf = self.render_top_range(
                                blocks, pre, maps, dirs, &mut sub_qpc,
                                l_start..l_end, false, false, &mut sub,
                            );
                            g_col = g_col.child(finish_leaf(leaf, g, c));
                        }
                        debug_assert_eq!(self.next_source.get(), src_at + summary.src_n as usize);
                        debug_assert_eq!(self.next_diff.get(), diff_at + summary.diff_n as usize);
                        debug_assert_eq!(self.next_task.get(), task_at + summary.task_n as usize);
                        debug_assert_eq!(f32_bits(sub.prev_mb), f32_bits(collapsed_bottom(&blocks[g_end - 1], self.s, g_end - 1, false)));
                        debug_assert_eq!(sub.after_heading, summary.meta_flags & CHUNK_ENDS_HEADING != 0);
                        debug_assert_eq!(sub.last_dir, summary.last_dir.or(entry_cursor.last_dir));
                        g_col
                    });
                    self.advance_chunk_state(blocks, g_end, summary, &mut cursor, src_at, diff_at, task_at);
                    root = root.child(group_el);
                    continue;
                }
            }

            let leaf_count = (g_end - g_start).div_ceil(LEAF_SIZE);
            let mut g_col = col().key(format!("g{g}")).w_full();
            for c in 0..leaf_count {
                let leaf_idx = g * GROUP_SIZE + c;
                let l_start = g_start + c * LEAF_SIZE;
                let l_end = (l_start + LEAF_SIZE).min(g_end);
                if l_end <= settled
                    && let Some(summary) = chunks.leaves.get(leaf_idx)
                {
                    let (src_at, diff_at, task_at) = (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                    if let Some(digest) = self.settled_chunk_digest(LEAF_MEMO_TAG, l_start, l_end, cursor, summary, src_at, task_at) {
                        let entry_cursor = cursor;
                        note_memo_lookup();
                        let leaf_el = rune::memo::cached(digest, || {
                            memo::note_block_builds(l_end - l_start);
                            self.next_source.set(src_at);
                            self.next_diff.set(diff_at);
                            self.next_task.set(task_at);
                            let mut sub = entry_cursor;
                            let mut sub_qpc = plain::QuotePlainCache::default();
                            let leaf = self.render_top_range(
                                blocks, pre, maps, dirs, &mut sub_qpc,
                                l_start..l_end, false, false, &mut sub,
                            );
                            debug_assert_eq!(self.next_source.get(), src_at + summary.src_n as usize);
                            debug_assert_eq!(self.next_diff.get(), diff_at + summary.diff_n as usize);
                            debug_assert_eq!(self.next_task.get(), task_at + summary.task_n as usize);
                            debug_assert_eq!(f32_bits(sub.prev_mb), f32_bits(collapsed_bottom(&blocks[l_end - 1], self.s, l_end - 1, false)));
                            debug_assert_eq!(sub.after_heading, summary.meta_flags & CHUNK_ENDS_HEADING != 0);
                            debug_assert_eq!(sub.last_dir, summary.last_dir.or(entry_cursor.last_dir));
                            finish_leaf(leaf, g, c)
                        });
                        self.advance_chunk_state(blocks, l_end, summary, &mut cursor, src_at, diff_at, task_at);
                        g_col = g_col.child(leaf_el);
                        continue;
                    }
                }
                let is_final = l_end == n;
                let leaf = self.render_top_range(
                    blocks, pre, maps, dirs, &mut quote_plain_cache,
                    l_start..l_end, true, is_final, &mut cursor,
                );
                g_col = g_col.child(finish_leaf(leaf, g, c));
            }
            root = root.child(g_col);
        }

        self.append_unattached_trailing(root, blocks)
    }
}