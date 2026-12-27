//! Two-level hierarchical memo chunking for settled items in long top-level streaming Markdown lists.
//!
//! Mirrors `render/chunks.rs` above [`LEAF_SIZE`] (`32`) items (only for top-level lists where
//! `saved_flow.lists == 0 && !saved_flow.quoted`, avoiding recursive chunking and capping added
//! layout wrappers at `+2`): items `0..n` live at permanent paths
//! `g{k / 1024}/c{(k % 1024) / 32}/i{k}` inside role-less `col().w_full()` wrappers so container
//! fan-out stays `<= 32` per level, `Commit` reuses whole flattened subtrees, and accessibility
//! trees still expose `listitem`s directly under `list`.

use std::borrow::Cow;
use std::hash::Hash;
use std::ops::Range;

use rune::{El, col};

use super::stack::{RenderFrame, item_counts};
use super::{list_item_gap, list_real_count};
use crate::markdown::render::chunks::{GROUP_BLOCKS, GROUP_SIZE, LEAF_SIZE, note_memo_lookup};
use crate::markdown::render::{Flow, Renderer};
use crate::markdown::{Block, BlockMap, bidi, memo, plain};

/// Distinct memo tags (`7..=10` are taken by top-level chunks, windowed blocks, and diff lines).
const LIST_LEAF_MEMO_TAG: u8 = 11;
const LIST_GROUP_MEMO_TAG: u8 = 12;

/// Static list group keys `"g0"`..`"g63"` to avoid `format!("g{g}")` heap allocations when
/// building chunked list containers.
#[rustfmt::skip]
const GROUP_KEYS: [&str; 64] = [
    "g0", "g1", "g2", "g3", "g4", "g5", "g6", "g7",
    "g8", "g9", "g10", "g11", "g12", "g13", "g14", "g15",
    "g16", "g17", "g18", "g19", "g20", "g21", "g22", "g23",
    "g24", "g25", "g26", "g27", "g28", "g29", "g30", "g31",
    "g32", "g33", "g34", "g35", "g36", "g37", "g38", "g39",
    "g40", "g41", "g42", "g43", "g44", "g45", "g46", "g47",
    "g48", "g49", "g50", "g51", "g52", "g53", "g54", "g55",
    "g56", "g57", "g58", "g59", "g60", "g61", "g62", "g63",
];

/// Static list leaf-chunk keys `"c0"`..`"c63"` to avoid `format!("c{c}")` heap allocations when
/// building chunked list leaves (`0..GROUP_SIZE`).
#[rustfmt::skip]
const CHUNK_KEYS: [&str; 64] = [
    "c0", "c1", "c2", "c3", "c4", "c5", "c6", "c7",
    "c8", "c9", "c10", "c11", "c12", "c13", "c14", "c15",
    "c16", "c17", "c18", "c19", "c20", "c21", "c22", "c23",
    "c24", "c25", "c26", "c27", "c28", "c29", "c30", "c31",
    "c32", "c33", "c34", "c35", "c36", "c37", "c38", "c39",
    "c40", "c41", "c42", "c43", "c44", "c45", "c46", "c47",
    "c48", "c49", "c50", "c51", "c52", "c53", "c54", "c55",
    "c56", "c57", "c58", "c59", "c60", "c61", "c62", "c63",
];

#[inline]
fn group_key(g: usize) -> Cow<'static, str> {
    match GROUP_KEYS.get(g) {
        Some(&s) => Cow::Borrowed(s),
        None => Cow::Owned(format!("g{g}")),
    }
}

#[inline]
fn chunk_key(c: usize) -> Cow<'static, str> {
    match CHUNK_KEYS.get(c) {
        Some(&s) => Cow::Borrowed(s),
        None => Cow::Owned(format!("c{c}")),
    }
}

#[derive(Clone, Copy)]
struct ListCtx<'a> {
    start: Option<u64>,
    items: &'a [Vec<Block>],
    pre_items: Option<&'a [memo::PreItem]>,
    item_maps: &'a [Vec<BlockMap>],
    saved_flow: Flow,
    indent: f32,
    open_tail: bool,
    set_size: Option<usize>,
}

#[derive(Clone, Copy)]
struct ListChunkPlan {
    digest: (u64, u64),
    src_n: usize,
    diff_n: usize,
    task_n: usize,
}

impl Renderer<'_> {
    fn prepare_list_leaf(
        &self,
        ctx: ListCtx<'_>,
        range: Range<usize>,
        src_at: usize,
        diff_at: usize,
        task_at: usize,
        dirs: &bidi::Dirs,
    ) -> Option<ListChunkPlan> {
        let (mut src_cur, mut diff_cur, mut task_cur) = (src_at, diff_at, task_at);
        let mut h = memo::PairHasher::new();
        (LIST_LEAF_MEMO_TAG, range.start, range.end, ctx.set_size, ctx.indent.to_bits(), ctx.start)
            .hash(&mut h);
        for k in range {
            let item = &ctx.items[k];
            let ipre = ctx.pre_items.and_then(|ps| ps.get(k));
            let imap = ctx.item_maps.get(k).map_or(&[][..], Vec::as_slice);
            if matches!(imap, [BlockMap::DeepTail { .. }]) {
                return None;
            }
            let item_task_idx = task_cur;
            let inner_task_at = item_task_idx + 1;
            let task = self.task_at(item_task_idx).flatten();
            if task.is_some() && self.on_task.is_some() && !self.tasks_read_only {
                return None;
            }
            let (src_n, diff_n, inner_task_n) = item_counts(item, ipre);
            let item_num = self.list_item_number(ctx.start, k, item_task_idx);
            self.flow.set(self.list_item_flow(ctx.saved_flow, ctx.indent, item_num, k, task, false));
            let gap_mt = list_item_gap(self.s, ctx.items, k);
            let item_dir = ipre.map_or_else(|| dirs.of_slice(item), memo::PreItem::dir);
            let row_digest = self.settled_list_item_digest(
                item,
                ipre,
                imap,
                (src_cur, src_n),
                (inner_task_at, inner_task_n),
                k,
                gap_mt,
                ctx.indent,
                item_dir,
                item_num,
                task.map(|(state, _)| state),
                ctx.set_size,
            )?;
            row_digest.hash(&mut h);
            src_cur += src_n;
            diff_cur += diff_n;
            task_cur = inner_task_at + inner_task_n;
        }
        let src_n = src_cur - src_at;
        let diff_n = diff_cur - diff_at;
        let task_n = task_cur - task_at;
        if src_n > 0 {
            src_at.hash(&mut h);
        }
        if task_n > 0 {
            task_at.hash(&mut h);
        }
        Some(ListChunkPlan { digest: h.finish128(), src_n, diff_n, task_n })
    }

    fn prepare_list_group(
        &self,
        ctx: ListCtx<'_>,
        g_start: usize,
        g_end: usize,
        src_at: usize,
        diff_at: usize,
        task_at: usize,
        dirs: &bidi::Dirs,
    ) -> Option<ListChunkPlan> {
        let (mut src_cur, mut diff_cur, mut task_cur) = (src_at, diff_at, task_at);
        let mut h = memo::PairHasher::new();
        (LIST_GROUP_MEMO_TAG, g_start, g_end, ctx.set_size, ctx.indent.to_bits(), ctx.start)
            .hash(&mut h);
        for c in 0..GROUP_SIZE {
            let l_start = g_start + c * LEAF_SIZE;
            let leaf = self.prepare_list_leaf(
                ctx,
                l_start..l_start + LEAF_SIZE,
                src_cur,
                diff_cur,
                task_cur,
                dirs,
            )?;
            leaf.digest.hash(&mut h);
            src_cur += leaf.src_n;
            diff_cur += leaf.diff_n;
            task_cur += leaf.task_n;
        }
        Some(ListChunkPlan {
            digest: h.finish128(),
            src_n: src_cur - src_at,
            diff_n: diff_cur - diff_at,
            task_n: task_cur - task_at,
        })
    }

    fn render_list_item_range(
        &self,
        ctx: ListCtx<'_>,
        range: Range<usize>,
        allow_memo: bool,
        space: &mut Option<f32>,
        dirs: &bidi::Dirs,
        quote_plain_cache: &mut plain::QuotePlainCache,
    ) -> El {
        let n = ctx.items.len();
        let mut leaf = col().w_full();
        for k in range {
            let item = &ctx.items[k];
            let ipre = ctx.pre_items.and_then(|ps| ps.get(k));
            let imap = ctx.item_maps.get(k).map_or(&[][..], Vec::as_slice);
            let is_deep_tail = matches!(imap, [BlockMap::DeepTail { .. }]);
            let item_open_tail = ctx.open_tail && k + 1 == n;
            let gap_mt = list_item_gap(self.s, ctx.items, k);
            let task_idx = self.next_task.get();
            self.next_task.set(task_idx + 1);
            let task = if is_deep_tail { None } else { self.task_at(task_idx).flatten() };
            let item_num = if is_deep_tail { None } else { self.list_item_number(ctx.start, k, task_idx) };
            let flow = self.list_item_flow(ctx.saved_flow, ctx.indent, item_num, k, task, is_deep_tail);
            self.flow.set(flow);
            let item_dir = ipre.map_or_else(|| dirs.of_slice(item), memo::PreItem::dir);
            let task_memo_ok = task.is_none() || self.on_task.is_none() || self.tasks_read_only;
            if !is_deep_tail && task_memo_ok && allow_memo && !item_open_tail {
                let (src_n, diff_n, task_n) = item_counts(item, ipre);
                let (src_at, diff_at, task_at) =
                    (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                if let Some(row_digest) = self.settled_list_item_digest(
                    item,
                    ipre,
                    imap,
                    (src_at, src_n),
                    (task_at, task_n),
                    k,
                    gap_mt,
                    ctx.indent,
                    item_dir,
                    item_num,
                    task.map(|(state, _)| state),
                    ctx.set_size,
                ) {
                    let mut local_space = *space;
                    let item_el = rune::memo::cached(row_digest, || {
                        memo::note_block_build();
                        self.next_source.set(src_at);
                        self.next_diff.set(diff_at);
                        self.next_task.set(task_at);
                        self.flow.set(flow);
                        let mut sub_qpc = plain::QuotePlainCache::default();
                        let body = self.run_frames(
                            vec![RenderFrame::blocks(
                                item,
                                ipre.map(|p| &*p.inner),
                                imap,
                                false,
                                true,
                                false,
                                false,
                                col().w_full(),
                            )],
                            dirs,
                            &mut sub_qpc,
                            None,
                        );
                        debug_assert_eq!(self.next_source.get(), src_at + src_n);
                        debug_assert_eq!(self.next_diff.get(), diff_at + diff_n);
                        debug_assert_eq!(self.next_task.get(), task_at + task_n);
                        self.finish_list_item(
                            item_num, k, ctx.indent, &mut local_space, gap_mt, item, body,
                            item_dir, task, false, ctx.set_size,
                        )
                    });
                    *space = local_space;
                    self.next_source.set(src_at + src_n);
                    self.next_diff.set(diff_at + diff_n);
                    self.next_task.set(task_at + task_n);
                    leaf = leaf.child(item_el);
                    continue;
                }
            }
            let body = self.run_frames(
                vec![RenderFrame::blocks(
                    item,
                    ipre.map(|p| &*p.inner),
                    imap,
                    false,
                    true,
                    item_open_tail,
                    !is_deep_tail && allow_memo,
                    col().w_full(),
                )],
                dirs,
                quote_plain_cache,
                None,
            );
            let item_el = self.finish_list_item(
                item_num, k, ctx.indent, space, gap_mt, item, body, item_dir, task, is_deep_tail,
                ctx.set_size,
            );
            leaf = leaf.child(item_el);
        }
        leaf
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn render_chunked_list(
        &self,
        start: Option<u64>,
        items: &[Vec<Block>],
        pre_items: Option<&[memo::PreItem]>,
        item_maps: &[Vec<BlockMap>],
        saved_flow: Flow,
        indent: f32,
        space: &mut Option<f32>,
        open_tail: bool,
        mut root: El,
        dirs: &bidi::Dirs,
        quote_plain_cache: &mut plain::QuotePlainCache,
    ) -> El {
        let finish_leaf = |leaf: El, g: usize, c: usize| {
            let e = leaf.key(chunk_key(c));
            if g == 0 && c == 0 { e.mount_whole() } else { e }
        };
        root = root.child_exit(rune::Transition::none());
        let n = items.len();
        let real_n = list_real_count(n, item_maps);
        let set_size = (!(self.streaming && open_tail)).then_some(real_n);
        let settled_end = if open_tail { n.saturating_sub(1) } else { n };
        let ctx = ListCtx { start, items, pre_items, item_maps, saved_flow, indent, open_tail, set_size };
        let group_count = n.div_ceil(GROUP_BLOCKS);

        for g in 0..group_count {
            let g_start = g * GROUP_BLOCKS;
            let g_end = (g_start + GROUP_BLOCKS).min(n);
            if g_end <= settled_end && g_end - g_start == GROUP_BLOCKS {
                let (src_at, diff_at, task_at) =
                    (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                if let Some(plan) =
                    self.prepare_list_group(ctx, g_start, g_end, src_at, diff_at, task_at, dirs)
                {
                    note_memo_lookup();
                    let space_init = *space;
                    let group_el = rune::memo::cached(plan.digest, || {
                        memo::note_block_builds(g_end - g_start);
                        self.next_source.set(src_at);
                        self.next_diff.set(diff_at);
                        self.next_task.set(task_at);
                        let mut local_space = space_init;
                        let mut sub_qpc = plain::QuotePlainCache::default();
                        let mut g_col = col().key(group_key(g)).w_full();
                        for c in 0..GROUP_SIZE {
                            let l_start = g_start + c * LEAF_SIZE;
                            let leaf = self.render_list_item_range(
                                ctx,
                                l_start..l_start + LEAF_SIZE,
                                false,
                                &mut local_space,
                                dirs,
                                &mut sub_qpc,
                            );
                            g_col = g_col.child(finish_leaf(leaf, g, c));
                        }
                        debug_assert_eq!(self.next_source.get(), src_at + plan.src_n);
                        debug_assert_eq!(self.next_diff.get(), diff_at + plan.diff_n);
                        debug_assert_eq!(self.next_task.get(), task_at + plan.task_n);
                        g_col
                    });
                    self.next_source.set(src_at + plan.src_n);
                    self.next_diff.set(diff_at + plan.diff_n);
                    self.next_task.set(task_at + plan.task_n);
                    root = root.child(group_el);
                    continue;
                }
            }

            let leaf_count = (g_end - g_start).div_ceil(LEAF_SIZE);
            let mut g_col = col().key(group_key(g)).w_full();
            for c in 0..leaf_count {
                let l_start = g_start + c * LEAF_SIZE;
                let l_end = (l_start + LEAF_SIZE).min(g_end);
                if l_end <= settled_end && l_end - l_start == LEAF_SIZE {
                    let (src_at, diff_at, task_at) =
                        (self.next_source.get(), self.next_diff.get(), self.next_task.get());
                    if let Some(plan) =
                        self.prepare_list_leaf(ctx, l_start..l_end, src_at, diff_at, task_at, dirs)
                    {
                        note_memo_lookup();
                        let space_init = *space;
                        let leaf_el = rune::memo::cached(plan.digest, || {
                            memo::note_block_builds(l_end - l_start);
                            self.next_source.set(src_at);
                            self.next_diff.set(diff_at);
                            self.next_task.set(task_at);
                            let mut local_space = space_init;
                            let mut sub_qpc = plain::QuotePlainCache::default();
                            let leaf = self.render_list_item_range(
                                ctx,
                                l_start..l_end,
                                false,
                                &mut local_space,
                                dirs,
                                &mut sub_qpc,
                            );
                            debug_assert_eq!(self.next_source.get(), src_at + plan.src_n);
                            debug_assert_eq!(self.next_diff.get(), diff_at + plan.diff_n);
                            debug_assert_eq!(self.next_task.get(), task_at + plan.task_n);
                            finish_leaf(leaf, g, c)
                        });
                        self.next_source.set(src_at + plan.src_n);
                        self.next_diff.set(diff_at + plan.diff_n);
                        self.next_task.set(task_at + plan.task_n);
                        g_col = g_col.child(leaf_el);
                        continue;
                    }
                }
                let leaf = self.render_list_item_range(
                    ctx, l_start..l_end, true, space, dirs, quote_plain_cache,
                );
                g_col = g_col.child(finish_leaf(leaf, g, c));
            }
            root = root.child(g_col);
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{chunk_key, group_key};

    #[test]
    fn list_group_and_chunk_keys_match_formatted_strings() {
        for i in 0..=70 {
            let g = group_key(i);
            let expected_g = format!("g{i}");
            assert_eq!(&*g, expected_g);
            assert_eq!(matches!(g, Cow::Borrowed(_)), i < 64);

            let c = chunk_key(i);
            let expected_c = format!("c{i}");
            assert_eq!(&*c, expected_c);
            assert_eq!(matches!(c, Cow::Borrowed(_)), i < 64);
        }
    }
}
