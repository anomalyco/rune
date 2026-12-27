//! Windowed top-level Markdown block rendering (`> 32` blocks) backed by
//! [`El::virtual_rows_erased`], chunked `Rc`-shared block mirroring decoupled from `cache::Parsed`
//! (keeping `Parsed` uniquely owned for zero-clone `O(1)` streaming block appends), zero-shaping
//! height estimation via [`super::estimate`], and endpoint-based [`El::virtual_document_copy`]
//! via [`super::copy`].

use std::borrow::Cow;
use std::cell::RefCell;
use std::hash::Hash;
use std::mem::{size_of, size_of_val};
use std::rc::Rc;

use rune::{El, col, el};

mod keys;
pub(in crate::markdown) mod math;

use keys::{default_block_key_cow, default_block_key_rc};
use super::copy::{block_has_selectable_text, copy_windowed_range};
use super::estimate::{
    estimate_top_block_height, estimates_version_digest, style_estimates_digest, top_level_margin_top,
};
use super::stack::RenderFrame;
use super::{cap_prose_width, is_prose_block};
use crate::budget::Budget;
use crate::markdown::render::{ChunkIndex, Flow, Renderer, VerifiedStream, hash_of, rendered_keys};
use crate::markdown::table::WINDOW_TABLE_MIN_ROWS;
use crate::markdown::{
    Block, BlockMap, CopySourceOwner, Markdown, MarkdownStyle, Source, TaskState, bidi, cache, memo, plain,
};

/// Minimum top-level block count before [`Markdown::windowed`] virtualizes a document's top-level
/// block sequence.
pub(crate) const WINDOW_BLOCKS_MIN: usize = 32;

/// Settled blocks per frozen `Rc` chunk in [`MirroredBlocks`], matching `ChunkIndex`'s 32-block
/// leaf size so streaming verification checks one rolling prefix digest in `O(1)`.
const MIRROR_CHUNK: usize = super::super::LEAF_SIZE;

/// Per-runtime byte budget for [`WindowPlanCache`].
const BLOCK_MIRROR_CACHE_BYTES: usize = 4 << 20;

/// Distinct memo tag for windowed top-level blocks (which apply collapsed top margins as outer
/// `.pt(top)` padding rather than `.mt(top)` so `Node::local.h` matches virtual height estimates).
const WINDOWED_BLOCK_MEMO_TAG: u8 = 9;

fn hash_sources_slice(sources: &[Source]) -> (u64, u64) {
    if sources.is_empty() { return (0, 0); }
    let mut h = memo::PairHasher::new();
    sources.len().hash(&mut h);
    for s in sources { (&s.lang, s.len, s.coloured, s.open).hash(&mut h); }
    h.finish128()
}

fn hash_tasks_slice(tasks: &[Option<(TaskState, usize)>]) -> (u64, u64) {
    if tasks.is_empty() { return (0, 0); }
    let mut h = memo::PairHasher::new();
    tasks.hash(&mut h);
    h.finish128()
}

#[inline]
fn fallback_block_digest(b: &Block, map: &BlockMap) -> (u64, u64) {
    memo::precompute_block(b, Some(map)).digest
}

/// Persistent per-block height estimate cache shared across pure streaming appends (`O(1)`
/// amortized growth) and truncated on edits or style/width changes.
#[derive(Default)]
struct BlockEstCache {
    style_ver: (u64, u64),
    values: Vec<f32>,
}

/// Immutable per-block snapshot shared across commits inside [`MirroredBlocks`].
pub(super) struct MirroredBlock {
    pub(super) block: Block,
    pub(super) map: BlockMap,
    pre: Option<Rc<memo::PreBlock>>,
    key: Rc<str>,
    pub(super) start: usize,
    inherited_dir: Option<rune::Direction>,
    src_at: usize,
    src_n: usize,
    diff_at: usize,
    diff_n: usize,
    task_at: usize,
    task_n: usize,
    sources: Rc<Vec<Source>>,
    pub(super) tasks: Rc<Vec<Option<(TaskState, usize)>>>,
    pre_digest: (u64, u64),
    sources_digest: (u64, u64),
    tasks_digest: (u64, u64),
    verified_stream: Option<VerifiedStream>,
    pub(super) skipped_empty_code: bool,
    has_math: bool,
    heap_bytes: usize,
}

impl MirroredBlock {
    #[allow(clippy::too_many_arguments)]
    fn from_block(
        b: &Block, map: &BlockMap, pre: Option<&Rc<memo::PreBlock>>, retain_pre: bool,
        key: Rc<str>, start: usize, prev_dir: Option<rune::Direction>,
        (src_at, src_n): (usize, usize), (diff_at, diff_n): (usize, usize), (task_at, task_n): (usize, usize),
        all_sources: &[Source], all_tasks: &[Option<(TaskState, usize)>],
        empty_sources: &Rc<Vec<Source>>, empty_tasks: &Rc<Vec<Option<(TaskState, usize)>>>,
        streaming: bool, verified_stream: Option<VerifiedStream>,
    ) -> Self {
        let local_sources = all_sources.get(src_at..src_at.saturating_add(src_n)).unwrap_or(&[]);
        let local_tasks = all_tasks.get(task_at..task_at.saturating_add(task_n)).unwrap_or(&[]);
        let sources = if local_sources.is_empty() { Rc::clone(empty_sources) } else { Rc::new(local_sources.to_vec()) };
        let tasks = if local_tasks.is_empty() { Rc::clone(empty_tasks) } else { Rc::new(local_tasks.to_vec()) };
        let own_dir = pre.map_or_else(|| own_block_dir(b), |p| p.dir);
        let inherited_dir = own_dir.or(prev_dir);
        let pre_digest = pre.map_or_else(|| fallback_block_digest(b, map), |p| p.digest);
        let sources_digest = hash_sources_slice(local_sources);
        let tasks_digest = hash_tasks_slice(local_tasks);
        let skipped_empty_code = streaming
            && matches!(b, Block::Code(c) if c.is_empty())
            && local_sources.first().is_some_and(|s| s.open && s.len == 0);
        let has_math = math::block_has_math(b, pre.map(Rc::as_ref), local_sources);
        let heap_bytes = size_of::<Self>()
            + cache::block_heap_bytes(b)
            + cache::block_map_heap_bytes(map)
            + local_sources.iter().map(cache::source_heap_bytes).sum::<usize>()
            + size_of_val(local_sources)
            + size_of_val(local_tasks)
            + key.len();
        Self {
            block: b.clone(), map: map.clone(), pre: retain_pre.then(|| pre.cloned()).flatten(),
            key, start, inherited_dir, src_at, src_n, diff_at, diff_n, task_at, task_n,
            sources, tasks, pre_digest, sources_digest, tasks_digest, verified_stream, skipped_empty_code, has_math, heap_bytes,
        }
    }
}

fn own_block_dir(b: &Block) -> Option<rune::Direction> {
    let mut stack = vec![b];
    while let Some(cur) = stack.pop() {
        match cur {
            Block::Para(inl) | Block::Heading(_, inl) => {
                if let Some(d) = bidi::inline_dir(inl) { return Some(d); }
            }
            Block::Table(t) => {
                if let Some(d) = bidi::table_dir(t) { return Some(d); }
            }
            Block::Quote(inner) => stack.extend(inner.iter().rev()),
            Block::List { items, .. } => {
                for item in items.iter().rev() { stack.extend(item.iter().rev()); }
            }
            _ => {}
        }
    }
    None
}

#[derive(Clone)]
struct MirroredChunk {
    blocks: Rc<[Rc<MirroredBlock>]>,
    leaf_digest: Option<(u64, u64)>,
    /// Rolling 128-bit digest of `chunks[0..=c].leaf_digest` matching `ChunkIndex::leaf_prefix_hash`.
    prefix_leaf_hash: Option<(u64, u64)>,
    first_start: usize,
    last_start: usize,
    /// Cumulative heap bytes of `chunks[0..=c]` so prefix byte accounting is `O(1)`.
    prefix_bytes: usize,
    prefix_has_math: bool,
}

/// Chunked `Rc`-shared top-level block mirror decoupled from `cache::Parsed`.
///
/// Virtual-row closures hold `Rc<MirroredBlocks>` instead of `Parsed`'s `Rc<Vec<_>>` buffers, so
/// `Parsed`'s strong counts stay `1` and streaming block appends mutate `Parsed` in place with
/// zero full-document clones.
pub(super) struct MirroredBlocks {
    chunks: Vec<MirroredChunk>,
    tail: Vec<Rc<MirroredBlock>>,
    pub(super) len: usize,
    settled_blocks: usize,
    has_custom_keys: bool,
    streaming: bool,
    has_math: bool,
    /// Bumps on non-append prefix edits, key changes, or shrinks (staying constant across pure
    /// streaming tail appends and open-tail token growth).
    prefix_epoch: u64,
    /// Bumps whenever any existing block's content changes (same-width edit or open-tail growth),
    /// invalidating `virtual_row_heights_version` while staying constant on pure tail appends.
    est_epoch: u64,
    /// Bumps when any settled prefix block changes or the document shrinks, invalidating stale
    /// `virtual_document_copy` selections while preserving selections across pure streaming appends.
    doc_edit_epoch: u64,
    est_cache: Rc<RefCell<BlockEstCache>>,
    heap_bytes: usize,
}

impl MirroredBlocks {
    #[inline]
    pub(super) fn block(&self, i: usize) -> Option<&MirroredBlock> {
        let chunk_blocks = self.chunks.len() * MIRROR_CHUNK;
        if i < chunk_blocks {
            Some(self.chunks[i / MIRROR_CHUNK].blocks[i % MIRROR_CHUNK].as_ref())
        } else {
            self.tail.get(i - chunk_blocks).map(Rc::as_ref)
        }
    }

    fn prev_non_skipped(&self, i: usize) -> Option<(usize, &Block)> {
        let mut cur = i;
        while cur > 0 {
            cur -= 1;
            if let Some(blk) = self.block(cur) && !blk.skipped_empty_code {
                return Some((cur, &blk.block));
            }
        }
        None
    }

    pub(super) fn first_selectable_block(&self, cfg: &Markdown) -> Option<usize> {
        (0..self.len).find(|&i| self.block(i).is_some_and(|b| block_has_selectable_text(b, cfg)))
    }

    pub(super) fn last_selectable_block(&self, cfg: &Markdown) -> Option<usize> {
        (0..self.len).rev().find(|&i| self.block(i).is_some_and(|b| block_has_selectable_text(b, cfg)))
    }
}

/// Per-runtime budgeted cache of mirrored windowed block-sequence plans.
struct WindowPlanCache {
    docs: Budget<(u64, u64), Rc<MirroredBlocks>>,
}

impl WindowPlanCache {
    fn new() -> Self {
        Self { docs: Budget::per_runtime_with_gauge(BLOCK_MIRROR_CACHE_BYTES, &cache::MARKDOWN_GAUGE) }
    }
    fn rest(&mut self, commit_gen: u64) { self.docs.rest_at(commit_gen); }
    fn trim_unused(&mut self, commit_gen: u64) { self.docs.trim_unused_at(commit_gen); }
}

fn window_plan_cache_slot() -> Rc<RefCell<WindowPlanCache>> {
    rune::runtime_slot_with_trim(
        WindowPlanCache::new,
        Some(WindowPlanCache::rest),
        Some(WindowPlanCache::trim_unused),
    )
}

#[allow(clippy::too_many_arguments)]
fn block_matches_prev(
    prev: &MirroredBlock, b: &Block, map: &BlockMap, pre: Option<&Rc<memo::PreBlock>>,
    start: usize, key: &str,
    (src_at, src_n): (usize, usize), (diff_at, diff_n): (usize, usize), (task_at, task_n): (usize, usize),
    sources: &[Source], tasks: &[Option<(TaskState, usize)>], streaming: bool,
) -> bool {
    if prev.start != start || prev.key.as_ref() != key
        || prev.src_at != src_at || prev.src_n != src_n
        || prev.diff_at != diff_at || prev.diff_n != diff_n
        || prev.task_at != task_at || prev.task_n != task_n
    {
        return false;
    }
    if prev.pre_digest != pre.map_or_else(|| fallback_block_digest(b, map), |p| p.digest) {
        return false;
    }
    let local_sources = sources.get(src_at..src_at.saturating_add(src_n)).unwrap_or(&[]);
    let local_tasks = tasks.get(task_at..task_at.saturating_add(task_n)).unwrap_or(&[]);
    let skipped = streaming
        && matches!(b, Block::Code(c) if c.is_empty())
        && local_sources.first().is_some_and(|s| s.open && s.len == 0);
    prev.skipped_empty_code == skipped
        && prev.sources_digest == hash_sources_slice(local_sources)
        && prev.tasks_digest == hash_tasks_slice(local_tasks)
}

fn freeze_tail_chunk(
    out_chunks: &mut Vec<MirroredChunk>,
    tail: &mut Vec<Rc<MirroredBlock>>,
    tail_bytes: &mut usize,
    settled_blocks: usize,
    leaves: &[super::super::chunks::ChunkSummary],
) {
    if tail.len() != MIRROR_CHUNK || (out_chunks.len() + 1) * MIRROR_CHUNK > settled_blocks {
        return;
    }
    let frozen = std::mem::replace(tail, Vec::with_capacity(MIRROR_CHUNK));
    let chunk_idx = out_chunks.len();
    let first_start = frozen.first().map_or(0, |b| b.start);
    let last_start = frozen.last().map_or(0, |b| b.start);
    let cbytes = *tail_bytes;
    *tail_bytes = 0;
    let prev_prefix_bytes = out_chunks.last().map_or(0, |c| c.prefix_bytes);
    let prefix_has_math = out_chunks.last().is_some_and(|c| c.prefix_has_math) || frozen.iter().any(|b| b.has_math);
    let leaf_digest = leaves.get(chunk_idx).map(|l| l.leaf_digest());
    let prev_leaf_hash = out_chunks.last().and_then(|c| c.prefix_leaf_hash);
    let prefix_leaf_hash = match (out_chunks.is_empty(), prev_leaf_hash, leaf_digest) {
        (true, _, Some(ld)) => {
            let mut h = memo::PairHasher::new();
            ((0u64, 0u64), ld).hash(&mut h);
            Some(h.finish128())
        }
        (false, Some(prev_h), Some(ld)) => {
            let mut h = memo::PairHasher::new();
            (prev_h, ld).hash(&mut h);
            Some(h.finish128())
        }
        _ => None,
    };
    out_chunks.push(MirroredChunk {
        blocks: Rc::from(frozen.into_boxed_slice()),
        leaf_digest,
        prefix_leaf_hash,
        first_start,
        last_start,
        prefix_bytes: prev_prefix_bytes + cbytes,
        prefix_has_math,
    });
}

#[allow(clippy::too_many_arguments)]
fn sync_mirrored_blocks(
    slot_key: Option<(u64, u64)>, blocks: &[Block], pre: Option<&[Rc<memo::PreBlock>]>,
    chunks: Option<&ChunkIndex>, sources: &[Source], tasks: &[Option<(TaskState, usize)>],
    starts: &[usize], maps: &[BlockMap], keys: &[String], streaming: bool, verified_stream: Option<VerifiedStream>,
) -> Rc<MirroredBlocks> {
    const EMPTY_MAP: &BlockMap = &BlockMap::None;
    let has_custom_keys = !keys.is_empty();
    let custom_names = if has_custom_keys { rendered_keys(blocks.len(), keys) } else { Vec::new() };
    let key_str = |i: usize| -> Cow<'_, str> {
        if has_custom_keys { Cow::Borrowed(custom_names[i].as_str()) } else { default_block_key_cow(i) }
    };

    let settled_blocks = if streaming { blocks.len().saturating_sub(1) } else { blocks.len() };
    let cache = slot_key.map(|_| window_plan_cache_slot());
    let prev = slot_key.and_then(|k| cache.as_ref()?.borrow_mut().docs.get(&k).cloned());

    let mut reuse_count = 0usize;
    let mut keys_unchanged = false;
    if let Some(p) = &prev {
        let common = p.len.min(blocks.len());
        let mut cursor_i = 0usize;

        // O(1) streaming prefix verification via `ChunkIndex`'s rolling leaf prefix hash, falling
        // back to per-chunk scan only when an earlier settled chunk diverged.
        if streaming && !has_custom_keys && !p.has_custom_keys && let Some(ci) = chunks {
            let leaves = ci.leaves();
            let max_chunks = p.chunks.len().min(leaves.len()).min(common / MIRROR_CHUNK);
            if max_chunks > 0
                && let Some(prev_ph) = p.chunks[max_chunks - 1].prefix_leaf_hash
                && ci.leaf_prefix_hash(max_chunks) == Some(prev_ph)
                && starts.get(max_chunks * MIRROR_CHUNK - 1) == Some(&p.chunks[max_chunks - 1].last_start)
                && starts.first() == Some(&p.chunks[0].first_start)
            {
                cursor_i = max_chunks * MIRROR_CHUNK;
            } else {
                let mut matched_chunks = 0usize;
                for c in 0..max_chunks {
                    let first_i = c * MIRROR_CHUNK;
                    let last_i = first_i + MIRROR_CHUNK - 1;
                    if p.chunks[c].leaf_digest == Some(leaves[c].leaf_digest())
                        && starts.get(first_i) == Some(&p.chunks[c].first_start)
                        && starts.get(last_i) == Some(&p.chunks[c].last_start)
                    {
                        matched_chunks += 1;
                    } else {
                        break;
                    }
                }
                cursor_i = matched_chunks * MIRROR_CHUNK;
            }
        }

        let (mut src_at, mut diff_at, mut task_at) = if cursor_i > 0 {
            let last = p.block(cursor_i - 1).expect("matched chunk end");
            (last.src_at + last.src_n, last.diff_at + last.diff_n, last.task_at + last.task_n)
        } else {
            (0, 0, 0)
        };

        while cursor_i < common {
            let Some(prev_blk) = p.block(cursor_i) else { break };
            let b = &blocks[cursor_i];
            let m = maps.get(cursor_i).unwrap_or(EMPTY_MAP);
            let pb = pre.and_then(|ps| ps.get(cursor_i));
            let src_n = pb.map_or_else(|| memo::source_count(b), |x| x.src_n() as usize);
            let diff_n = pb.map_or_else(|| memo::diff_count(b), |x| x.diff_n() as usize);
            let task_n = pb.map_or_else(|| memo::task_count(b), |x| x.task_n() as usize);
            let st = starts.get(cursor_i).copied().unwrap_or(0);
            let k = key_str(cursor_i);
            if !block_matches_prev(
                prev_blk, b, m, pb, st, &k,
                (src_at, src_n), (diff_at, diff_n), (task_at, task_n),
                sources, tasks, streaming,
            ) {
                break;
            }
            src_at += src_n;
            diff_at += diff_n;
            task_at += task_n;
            cursor_i += 1;
        }
        reuse_count = cursor_i;

        if reuse_count == p.len
            && blocks.len() == p.len
            && streaming == p.streaming
            && has_custom_keys == p.has_custom_keys
        {
            return Rc::clone(p);
        }

        keys_unchanged = blocks.len() >= p.len
            && ((!has_custom_keys && !p.has_custom_keys)
                || (0..p.len).all(|i| p.block(i).is_some_and(|b| b.key.as_ref() == key_str(i).as_ref())));
    }

    let (prefix_epoch, est_epoch, doc_edit_epoch, mut out_chunks, mut tail, mut tail_bytes, est_cache) = match &prev {
        Some(p) => {
            let full_prev_unchanged = blocks.len() >= p.len && reuse_count >= p.len;
            let settled_unchanged = blocks.len() >= p.len && reuse_count >= p.settled_blocks;
            let pe = if keys_unchanged && settled_unchanged { p.prefix_epoch } else { p.prefix_epoch.wrapping_add(1) };
            let ee = if full_prev_unchanged { p.est_epoch } else { p.est_epoch.wrapping_add(1) };
            let de = if settled_unchanged { p.doc_edit_epoch } else { p.doc_edit_epoch.wrapping_add(1) };
            let keep_chunks = (reuse_count / MIRROR_CHUNK).min(p.chunks.len());
            let tail_keep = reuse_count.saturating_sub(keep_chunks * MIRROR_CHUNK);
            let kept_chunks = p.chunks[..keep_chunks].to_vec();
            let kept_tail = if tail_keep == 0 {
                Vec::with_capacity(MIRROR_CHUNK)
            } else if keep_chunks < p.chunks.len() {
                // `reuse_count` diverged inside frozen chunk `keep_chunks`: slice its leading blocks.
                p.chunks[keep_chunks].blocks[..tail_keep].to_vec()
            } else {
                p.tail[..tail_keep.min(p.tail.len())].to_vec()
            };
            let tbytes = kept_tail.iter().map(|b| size_of::<Rc<MirroredBlock>>() + b.heap_bytes).sum();
            let next_est = if full_prev_unchanged {
                Rc::clone(&p.est_cache)
            } else {
                let old = p.est_cache.borrow();
                let keep_est = reuse_count.min(old.values.len());
                Rc::new(RefCell::new(BlockEstCache {
                    style_ver: old.style_ver,
                    values: old.values[..keep_est].to_vec(),
                }))
            };
            (pe, ee, de, kept_chunks, kept_tail, tbytes, next_est)
        }
        None => (
            1, 1, 1,
            Vec::with_capacity(blocks.len() / MIRROR_CHUNK),
            Vec::with_capacity(MIRROR_CHUNK),
            0usize,
            Rc::new(RefCell::new(BlockEstCache::default())),
        ),
    };

    let leaves = chunks.map(ChunkIndex::leaves).unwrap_or(&[]);
    freeze_tail_chunk(&mut out_chunks, &mut tail, &mut tail_bytes, settled_blocks, leaves);

    let start_idx = out_chunks.len() * MIRROR_CHUNK + tail.len();
    let (mut src_at, mut diff_at, mut task_at, mut prev_dir) = if start_idx > 0 {
        let last = if let Some(b) = tail.last() {
            b.as_ref()
        } else {
            out_chunks.last().expect("chunk").blocks.last().expect("block").as_ref()
        };
        (last.src_at + last.src_n, last.diff_at + last.diff_n, last.task_at + last.task_n, last.inherited_dir)
    } else {
        (0, 0, 0, None)
    };

    let empty_sources = Rc::new(Vec::new());
    let empty_tasks = Rc::new(Vec::new());

    for i in start_idx..blocks.len() {
        let b = &blocks[i];
        let m = maps.get(i).unwrap_or(EMPTY_MAP);
        let pb = pre.and_then(|ps| ps.get(i));
        let src_n = pb.map_or_else(|| memo::source_count(b), |x| x.src_n() as usize);
        let diff_n = pb.map_or_else(|| memo::diff_count(b), |x| x.diff_n() as usize);
        let task_n = pb.map_or_else(|| memo::task_count(b), |x| x.task_n() as usize);
        let st = starts.get(i).copied().unwrap_or(0);
        let key = if has_custom_keys { Rc::from(custom_names[i].as_str()) } else { default_block_key_rc(i) };
        let retain_pre = i < settled_blocks
            || !streaming
            || matches!(b, Block::Table(t) if t.rows.len() > WINDOW_TABLE_MIN_ROWS);
        let blk = Rc::new(MirroredBlock::from_block(
            b, m, pb, retain_pre, key, st, prev_dir,
            (src_at, src_n), (diff_at, diff_n), (task_at, task_n),
            sources, tasks, &empty_sources, &empty_tasks, streaming, verified_stream,
        ));
        src_at += src_n;
        diff_at += diff_n;
        task_at += task_n;
        prev_dir = blk.inherited_dir;
        tail_bytes += size_of::<Rc<MirroredBlock>>() + blk.heap_bytes;
        tail.push(blk);
        freeze_tail_chunk(&mut out_chunks, &mut tail, &mut tail_bytes, settled_blocks, leaves);
    }

    let heap_bytes = size_of::<MirroredBlocks>()
        + out_chunks.last().map_or(0, |c| c.prefix_bytes)
        + tail_bytes;

    let has_math = out_chunks.last().is_some_and(|c| c.prefix_has_math) || tail.iter().any(|b| b.has_math);
    let mirrored = Rc::new(MirroredBlocks {
        chunks: out_chunks, tail, len: blocks.len(), settled_blocks, has_custom_keys, streaming, has_math,
        prefix_epoch, est_epoch, doc_edit_epoch, est_cache, heap_bytes,
    });
    if let (Some(k), Some(cache)) = (slot_key, cache) {
        cache.borrow_mut().docs.insert(k, Rc::clone(&mirrored), mirrored.heap_bytes);
    }
    mirrored
}

fn finish_windowed_block_el(
    child_el: El, dir: Option<rune::Direction>, s: &MarkdownStyle, capped: bool, prose: bool, top: f32,
) -> El {
    let drawn = if child_el.key_ref().is_some() { col().w_full().child(child_el) } else { child_el };
    let drawn = bidi::directed(drawn, dir);
    let inner = cap_prose_width(drawn, s, capped, prose);
    // Apply collapsed inter-block margin as outer `.pt(top)` padding rather than `.mt(top)` so
    // `Node::local.h` includes the spacing and virtual row measurement stays drift-free.
    if top > 0.0 { col().w_full().pt(top).child(inner) } else { inner }
}

struct WindowedBlocks {
    cfg: Markdown,
    style: MarkdownStyle,
    blocks: Rc<MirroredBlocks>,
    style_est_ver: (u64, u64),
    doc_id: Option<u64>,
    fence_doc: Option<u64>,
    verified_stream: Option<VerifiedStream>,
    tail_para_closed: bool,
    settled_greedy_tail: bool,
    copy_src: Option<Rc<CopySourceOwner>>,
    list_numbers: Option<Rc<Vec<Option<u64>>>>,
    math: math::WindowMathScope,
}

impl WindowedBlocks {
    fn block_key(&self, i: usize) -> Cow<'static, str> {
        if !self.blocks.has_custom_keys {
            return default_block_key_cow(i);
        }
        self.blocks.block(i).map_or_else(|| default_block_key_cow(i), |b| Cow::Owned(b.key.to_string()))
    }

    fn renderer_for<'a>(&'a self, blk: &MirroredBlock, i: usize) -> Renderer<'a> {
        let mut r = self.cfg.renderer(&self.style, Rc::clone(&blk.sources), Rc::clone(&blk.tasks));
        r.source_base = blk.src_at;
        r.task_base = blk.task_at;
        r.next_source.set(blk.src_at);
        r.next_diff.set(blk.diff_at);
        r.next_task.set(blk.task_at);
        r.current_top_block.set(i);
        r.current_block_key.replace(Rc::clone(&blk.key));
        r.block_tables.set(0);
        r.doc_id = self.doc_id;
        r.fence_doc = self.fence_doc;
        // Expose `verified_stream` only when this snapshot (its `map` and `sources`) came from the
        // same epoch; blocks reused across epochs via an explicit `Markdown::key` fall back to hashing.
        r.verified_stream = blk.verified_stream.filter(|&s| Some(s) == self.verified_stream);
        r.tail_para_closed = self.tail_para_closed;
        r.settled_greedy_tail = self.settled_greedy_tail;
        r.list_numbers = self.list_numbers.clone();
        r
    }

    fn estimate_block(&self, i: usize) -> Option<f32> {
        let blk = self.blocks.block(i)?;
        {
            let cache = self.blocks.est_cache.borrow();
            if cache.style_ver == self.style_est_ver
                && let Some(&cached) = cache.values.get(i)
                && cached.is_finite()
            {
                return Some(cached);
            }
        }
        let prev = self.blocks.prev_non_skipped(i);
        let top = if blk.skipped_empty_code { 0.0 } else { top_level_margin_top(&blk.block, i, prev, &self.style) };
        let h = estimate_top_block_height(&blk.block, &blk.map, top, blk.skipped_empty_code, &self.cfg, &self.style);
        let mut cache = self.blocks.est_cache.borrow_mut();
        if cache.style_ver != self.style_est_ver {
            cache.values.clear();
            cache.style_ver = self.style_est_ver;
        }
        if cache.values.len() <= i {
            cache.values.resize(i + 1, f32::NAN);
        }
        cache.values[i] = h;
        Some(h)
    }

    fn build_block(&self, i: usize) -> El {
        let Some(blk) = self.blocks.block(i) else { return el().w_full() };
        if blk.skipped_empty_code {
            return el().w_full().h(0.0);
        }
        let prev = self.blocks.prev_non_skipped(i);
        let top = top_level_margin_top(&blk.block, i, prev, &self.style);
        let r = self.renderer_for(blk, i);
        let dirs = bidi::Dirs::default();
        self.math.run(|| memo::with_renderer(&r, || {
            let (b, map, pb) = (&blk.block, &blk.map, blk.pre.as_deref());
            let prose = !matches!(b, Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Image { .. } | Block::Rule);
            let cap_prose = is_prose_block(b) || (r.s.prose_center && !matches!(b, Block::Table(_)));
            let dir = prose.then(|| blk.inherited_dir.or(r.tentative)).flatten();
            let is_last = i + 1 == self.blocks.len;
            let child_open_tail = is_last && (r.streaming || r.reveal_lines.is_some() || r.settled_greedy_tail);
            let is_deep_tail = matches!((b, map), (Block::Para(_), BlockMap::DeepTail { .. }));
            let can_memo_here = !child_open_tail && !(r.streaming && is_deep_tail);

            if can_memo_here
                && let Some(digest) = r.settled_block_digest(
                    b, pb, map, &blk.key, top, dir, cap_prose,
                    (blk.src_at, blk.src_n), (blk.task_at, blk.task_n),
                )
            {
                let win_digest = rune::memo::digest(&(WINDOWED_BLOCK_MEMO_TAG, digest));
                return rune::memo::cached(win_digest, || {
                    memo::note_block_build();
                    r.next_source.set(blk.src_at);
                    r.next_diff.set(blk.diff_at);
                    r.next_task.set(blk.task_at);
                    r.block_tables.set(0);
                    let mut sub_qpc = plain::QuotePlainCache::default();
                    let child_el = r.unmemoised_block(b, pb, map, &dirs, &mut sub_qpc, true);
                    finish_windowed_block_el(child_el, dir, r.s, cap_prose, is_prose_block(b), top)
                });
            }

            let mut qpc = plain::QuotePlainCache::default();
            let child_el = match b {
                Block::Quote(inner) => {
                    let (inner_maps, meta) = match map { BlockMap::Quote(m, qm) => (m.as_slice(), qm), _ => (&[][..], &crate::markdown::parser::QuoteMeta::PLAIN) };
                    let (q, saved, first_task) = (r.s.quote, r.flow.get(), r.next_task.get());
                    let own = pb.map_or_else(|| own_block_dir(b), |p| p.dir);
                    if !matches!(meta, crate::markdown::parser::QuoteMeta::Details(_)) { r.flow.set(Flow { ink: q.text.or(saved.ink), inset: saved.inset + q.width + q.pad, quoted: true, ..saved }); }
                    r.run_frames(
                        vec![
                            RenderFrame::quote(b, own, inner, inner_maps, meta, saved, first_task),
                            RenderFrame::blocks(inner, pb.map(memo::PreBlock::inner), inner_maps, false, false, child_open_tail, true, col().w_full()),
                        ],
                        &dirs, &mut qpc, None,
                    )
                }
                Block::List { start, items } => {
                    let item_maps = match map { BlockMap::List(m) => m.as_slice(), _ => &[][..] };
                    let saved = r.flow.get();
                    let own = pb.map_or_else(|| own_block_dir(b), |p| p.dir);
                    r.run_frames(
                        vec![RenderFrame::list(r.s, own, *start, items, pb.map(memo::PreBlock::items), item_maps, saved, child_open_tail, true)],
                        &dirs, &mut qpc, None,
                    )
                }
                _ => {
                    let mut el = r.leaf_block(b, pb, map, true, child_open_tail, &blk.key);
                    if let (true, Block::Para(_), Some(lines)) = (child_open_tail, b, r.reveal_lines) {
                        el = r.revealing(el, lines);
                    }
                    el
                }
            };
            finish_windowed_block_el(child_el, dir, r.s, cap_prose, is_prose_block(b), top)
        }))
    }

    fn build_block_with_trailing(&self, i: usize, gap: f32, trailing_child: El) -> El {
        let Some(blk) = self.blocks.block(i) else { return el() };
        let prev = self.blocks.prev_non_skipped(i);
        let top = top_level_margin_top(&blk.block, i, prev, &self.style);
        let r = self.renderer_for(blk, i);
        memo::with_renderer(&r, || {
            let (b, map, pb) = (&blk.block, &blk.map, blk.pre.as_deref());
            let cap_prose = is_prose_block(b) || r.s.prose_center;
            let dir = blk.inherited_dir.or(r.tentative);
            let child_el = r.leaf_block(b, pb, map, true, false, &blk.key).trailing_on_last_line(gap, trailing_child);
            finish_windowed_block_el(child_el, dir, r.s, cap_prose, is_prose_block(b), top)
        })
    }

    fn copy_range(&self, range: &rune::VirtualDocumentCopyRange) -> Option<String> {
        copy_windowed_range(&self.blocks, &self.cfg, &self.style, self.copy_src.as_deref(), range)
    }
}

impl Renderer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn windowed_top_level_blocks(
        &self, blocks: &[Block], pre: Option<&[Rc<memo::PreBlock>]>, chunks: Option<&ChunkIndex>,
        maps: &[BlockMap], starts: &[usize], keys: &[String], copy_src: Option<Rc<CopySourceOwner>>,
    ) -> El {
        let slot_key = (rune::current_runtime_id() != 0).then(|| {
            let mut h = memo::PairHasher::new();
            (self.doc_id.or(self.fence_doc), 0xB10Cu32).hash(&mut h);
            h.finish128()
        });
        let mirrored = sync_mirrored_blocks(
            slot_key, blocks, pre, chunks, &self.sources, &self.tasks, starts, maps, keys, self.streaming, self.verified_stream,
        );
        let can_attach_trailing = mirrored.len > 0 && !self.streaming && self.reveal_lines.is_none()
            && blocks.last().is_some_and(|b| matches!(b, Block::Para(_)));
        let trailing_para = can_attach_trailing.then(|| self.trailing_last_line.borrow_mut().take()).flatten();
        let has_trailing = trailing_para.is_some();
        let (trailing_in_list, trailing_after) = if self.on_visible_blocks.is_some() { (trailing_para, None) } else { (None, trailing_para) };
        let block_count = if trailing_after.is_some() { mirrored.len - 1 } else { mirrored.len };
        let uniform_est = (self.s.body.line_px() * 2.0 + self.s.paragraph_margin[1]).max(1.0);
        let (math_scope, math_ver) = math::WindowMathScope::capture(mirrored.has_math);
        let prefix_ver = (self.doc_id.or(self.fence_doc), mirrored.prefix_epoch, has_trailing, math_ver, self.word_break);
        let style_est_ver = style_estimates_digest(self.cfg, self.s);
        let est_ver = estimates_version_digest(mirrored.est_epoch, mirrored.prefix_epoch, style_est_ver);
        let copy_rev = hash_of((
            8u8, self.doc_id.or(self.fence_doc), mirrored.prefix_epoch, mirrored.doc_edit_epoch, self.copy_source, has_trailing,
        )).max(1);

        let snap = Rc::new(WindowedBlocks {
            cfg: self.cfg.clone_for_virtual(),
            style: self.s.clone(),
            blocks: mirrored,
            style_est_ver,
            doc_id: self.doc_id,
            fence_doc: self.fence_doc,
            verified_stream: self.verified_stream,
            tail_para_closed: self.tail_para_closed,
            settled_greedy_tail: self.settled_greedy_tail,
            copy_src,
            list_numbers: self.list_numbers.clone(),
            math: math_scope,
        });
        let key_snap = Rc::clone(&snap);
        let build_snap = Rc::clone(&snap);
        let est_snap = Rc::clone(&snap);
        let tail_snap = trailing_after.is_some().then(|| Rc::clone(&snap));
        let copy_snap = snap;

        // Use `virtual_row_heights_erased` + `virtual_row_heights_version` paired with
        // `virtual_rows_append_only` + `virtual_rows_prefix_version`:
        // - Pure streaming tail appends keep `prefix_ver` and `est_ver` unchanged, querying only
        //   newly appended suffix heights in O(1) while preserving all measured prefix heights.
        // - Width/style changes and same-width edits to previously measured off-screen blocks bump
        //   `est_ver` (and `prefix_ver` on settled edits), clearing stale off-screen measured
        //   heights for every block whose height changed while leaving untouched rows measured.
        // Capture `RowSource::tracked = true` even when built inside a plain `rune::memo` (whose
        // `Paused` guard suppresses raw reads). The closures ignore `StateRef` and read immutable
        // `Rc` snapshots, while `Deferred::record(_, true, _)` still records any `Tracked` read in
        // unmemoized block builders/callbacks so live and parked nested reuse stay sound.
        let mut vblocks = {
            let _tracked = rune_core::tracked::ReadScope::new();
            col()
                .key("vblocks")
                .w_full()
                .transition(rune::Transition::none())
                .growth(rune::GrowthSpec::default())
                .exact_rows()
                .virtual_selection_skip_eager(true)
                .virtual_rows_erased(
                    block_count,
                    uniform_est,
                    move |_, i| key_snap.block_key(i),
                    move |_, i| match &trailing_in_list {
                        Some((gap, child)) if i + 1 == block_count => build_snap.build_block_with_trailing(i, *gap, child.clone()),
                        _ => build_snap.build_block(i),
                    },
                )
        }
            .virtual_rows_version(prefix_ver)
            .virtual_rows_prefix_version(prefix_ver)
            .virtual_rows_append_only()
            .virtual_initial_quiet_prefix(if self.streaming { WINDOW_BLOCKS_MIN.min(block_count) } else { 0 })
            .virtual_row_heights_erased(move |_, i| est_snap.estimate_block(i))
            .virtual_row_heights_version(est_ver);

        if self.selectable && self.windowed && blocks.len() > WINDOW_BLOCKS_MIN {
            vblocks = vblocks.virtual_document_copy(copy_rev, move |range| copy_snap.copy_range(range));
        }
        if let Some(vis) = &self.on_visible_blocks {
            vblocks = vblocks.virtual_keep_mounted_up_to(if self.windowed { WINDOW_BLOCKS_MIN } else { usize::MAX }).on_visible_rows_handler(vis.handler.clone());
        }

        // Plain non-growth wrapper prevents `RemountBlocker::DirectInGrowth` even when an
        // enclosing growth container wraps the Markdown document.
        let mut wrapper = col()
            .w_full()
            .transition(rune::Transition::none())
            .child_exit(rune::Transition::none())
            .child(vblocks);
        if let (Some((gap, trailing_child)), Some(tail_snap)) = (trailing_after, tail_snap) {
            let tail_key = tail_snap.block_key(block_count);
            let tail_el = tail_snap.build_block_with_trailing(block_count, gap, trailing_child).key(tail_key.into_owned());
            wrapper = wrapper.child(tail_el);
        }
        self.append_unattached_trailing(wrapper, blocks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::markdown::{Dialect, parser::parse_doc_with};

    fn windowed(blocks: Rc<MirroredBlocks>, verified_stream: Option<VerifiedStream>) -> WindowedBlocks {
        WindowedBlocks {
            cfg: Markdown::new(""),
            style: MarkdownStyle::neutral(true),
            blocks,
            style_est_ver: (0, 0),
            doc_id: None,
            fence_doc: None,
            verified_stream,
            tail_para_closed: false,
            settled_greedy_tail: false,
            copy_src: None,
            list_numbers: None,
            math: math::WindowMathScope::default(),
        }
    }

    #[test]
    fn reused_mirrored_blocks_do_not_inherit_new_verified_stream_epoch() {
        let e1 = VerifiedStream { source_id: 77, epoch: 1, dialect: Dialect::default(), streaming: true };
        let e2 = VerifiedStream { epoch: 2, ..e1 };

        // 1. Full-plan hit and `block_matches_prev` reuse when the fence info string shortens
        //    across epochs while keeping identical code and block start offset.
        let slot = Some((0x57A1_E001, 0x57A1_E002));
        let s1 = "```rust title=long_info\nabc\nz\n```\n";
        let s2 = "```rust\nabc\nz\n```                \n";
        let s3 = "```rust\nabc\nz\n```                \n\ntail\n";
        let (b1, src1, t1, _, st1, m1) = parse_doc_with(s1, Dialect::default());
        let (b2, src2, t2, _, st2, m2) = parse_doc_with(s2, Dialect::default());
        let (b3, src3, t3, _, st3, m3) = parse_doc_with(s3, Dialect::default());
        let mir1 = sync_mirrored_blocks(slot, &b1, None, None, &src1, &t1, &st1, &m1, &[], true, Some(e1));
        assert_eq!(windowed(Rc::clone(&mir1), Some(e1)).renderer_for(mir1.block(0).unwrap(), 0).verified_stream, Some(e1));
        let mir2 = sync_mirrored_blocks(slot, &b2, None, None, &src2, &t2, &st2, &m2, &[], true, Some(e2));
        assert!(Rc::ptr_eq(&mir1, &mir2));
        assert_eq!(windowed(Rc::clone(&mir2), Some(e2)).renderer_for(mir2.block(0).unwrap(), 0).verified_stream, None);
        let mir3 = sync_mirrored_blocks(slot, &b3, None, None, &src3, &t3, &st3, &m3, &[], true, Some(e2));
        let wb3 = windowed(Rc::clone(&mir3), Some(e2));
        assert_eq!(wb3.renderer_for(mir3.block(0).unwrap(), 0).verified_stream, None);
        assert_eq!(wb3.renderer_for(mir3.block(1).unwrap(), 1).verified_stream, Some(e2));

        // 2. Frozen 32-block chunk reused via `ChunkIndex` leaf prefix hash retains `e1` on its
        //    reused blocks (so `renderer_for` yields `None` under `e2`), while a fresh tail gets `e2`.
        let mut big1 = String::from("```rust title=long_info\nabc\nz\n```\n\n");
        let mut big2 = String::from("```rust\nabc\nz\n```                \n\n");
        assert_eq!(big1.len(), big2.len());
        for i in 1..=MIRROR_CHUNK {
            let line = format!("paragraph {i}\n\n");
            big1.push_str(&line);
            big2.push_str(&line);
        }
        big2.push_str("fresh tail\n");
        let (bb1, bs1, bt1, _, bst1, bm1) = parse_doc_with(&big1, Dialect::default());
        let (bb2, bs2, bt2, _, bst2, bm2) = parse_doc_with(&big2, Dialect::default());
        let pre1: Vec<_> = bb1.iter().enumerate().map(|(i, b)| memo::precompute_block(b, bm1.get(i))).collect();
        let pre2: Vec<_> = bb2.iter().enumerate().map(|(i, b)| memo::precompute_block(b, bm2.get(i))).collect();
        let (mut ci1, mut ci2) = (ChunkIndex::default(), ChunkIndex::default());
        ci1.sync(0, &bb1, &pre1, &bs1, &bt1, &bm1);
        ci2.sync(0, &bb2, &pre2, &bs2, &bt2, &bm2);
        let chunk_slot = Some((0x57A1_E003, 0x57A1_E004));
        let cm1 = sync_mirrored_blocks(chunk_slot, &bb1, Some(&pre1), Some(&ci1), &bs1, &bt1, &bst1, &bm1, &[], true, Some(e1));
        let cm2 = sync_mirrored_blocks(chunk_slot, &bb2, Some(&pre2), Some(&ci2), &bs2, &bt2, &bst2, &bm2, &[], true, Some(e2));
        assert!(Rc::ptr_eq(&cm1.chunks[0].blocks, &cm2.chunks[0].blocks));
        let wb_chunk = windowed(Rc::clone(&cm2), Some(e2));
        assert_eq!(wb_chunk.renderer_for(cm2.block(0).unwrap(), 0).verified_stream, None);
        assert_eq!(wb_chunk.renderer_for(cm2.block(bb2.len() - 1).unwrap(), bb2.len() - 1).verified_stream, Some(e2));
        window_plan_cache_slot().borrow_mut().docs.rest();
    }
}