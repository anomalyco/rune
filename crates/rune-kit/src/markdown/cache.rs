//! Parsed documents kept across commits, and growing a stream's parse from its last block.

use std::collections::VecDeque;
use std::collections::hash_map::{DefaultHasher, RandomState};
use std::hash::BuildHasher;

use super::*;

mod bytes;
mod deep_tail;
mod key;
mod lists;
mod ref_def;
mod table_tail;

#[cfg(test)]
use key::HASHED_SRC_BYTES;
use key::{
    CacheKey, CacheLookup, CandidateSlot, Candidates, LookupKey, RECENT, RecentEntry, finish_key_hash,
    prefix_spot_match, write_src_bytes,
};
pub(super) use ref_def::contains_ref_def;

pub(super) static MARKDOWN_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.markdown");

/// Accurate heap bytes of parsed documents kept beyond those on screen (see [`Budget`]).
const CACHE_BYTES: usize = 6 << 20;
/// Accurate heap bytes of streaming parsed documents kept beyond those on screen.
const STREAM_BYTES: usize = 1 << 20;

pub(super) type Doc = (
    Rc<Vec<Block>>,
    Rc<Vec<Source>>,
    Rc<Vec<Option<(TaskState, usize)>>>,
    Rc<Vec<usize>>,
    Rc<Vec<BlockMap>>,
);

pub(super) type Meta = Rc<Vec<Rc<super::memo::PreBlock>>>;

pub(super) type Chunks = Rc<super::render::ChunkIndex>;

#[derive(Clone)]
pub(super) struct Parsed {
    pub(super) doc: Doc,
    pub(super) cuts: Rc<Vec<Cut>>,
    pub(super) meta: Meta,
    /// Incrementally maintained 2-level summaries of full settled top-level block chunks (populated
    /// for streaming parses; empty for static documents cached whole at the root).
    pub(super) chunks: Chunks,
    /// Cached sum of owned AST + `BlockMap` + `Source` heap bytes beneath `doc`, updated incrementally.
    pub(super) ast_bytes: usize,
    /// Cached sum of `PreBlock::heap_bytes()` across `meta`, updated incrementally on extension.
    pub(super) meta_bytes: usize,
    /// Whether `pulldown-cmark` recorded any CommonMark §4.7 link reference definition for `src`.
    pub(super) has_ref_def: bool,
    /// Resumable fence/label scanner state at EOF (maintained while `!has_ref_def`) so streaming
    /// appends inspect only `base_len..src.len()` in `O(delta)`.
    eof_scan: ref_def::ScanState,
    /// Byte offset of the final `\n` in `src`, maintained in `O(delta)` so cut selection and
    /// `DeepTail` checks avoid re-scanning earlier lines.
    last_nl: Option<usize>,
    /// When `src` ended inside an active [`BlockMap::DeepTail`] at EOF, holds
    /// `(cut_start, min_indent_cols)` so streamed tokens that continue that deep tail update only
    /// the trailing `DeepTail` block without re-parsing the whole prefix.
    pub(super) eof_deep_tail: Option<(usize, usize)>,
    /// Explicit state machine tracking whether `src` ended inside a settled top-level GFM table
    /// eligible for incremental row-append parsing.
    table_tail: table_tail::TableTail,
}

#[inline]
pub(super) fn last_newline_after(bytes: &[u8], base_len: usize, prev: Option<usize>) -> Option<usize> {
    bytes[base_len..].iter().rposition(|&b| b == b'\n').map(|rel| base_len + rel).or(prev)
}

#[inline]
pub(super) fn rc_into_vec<T: Clone>(rc: Rc<Vec<T>>) -> (Vec<T>, bool) {
    match Rc::try_unwrap(rc) {
        Ok(v) => (v, false),
        Err(r) => ((*r).clone(), true),
    }
}

#[inline]
pub(super) fn rc_into_inner<T: Clone>(rc: Rc<T>) -> T {
    Rc::try_unwrap(rc).unwrap_or_else(|r| (*r).clone())
}

pub(super) struct Cache {
    pub(super) docs: Budget<CacheKey, Parsed>,
    /// The sources parsed recently, newest first, which a stream's next string may extend.
    recent: VecDeque<RecentEntry>,
    /// Upper bound on byte length of any key currently in `docs` so strictly longer stream appends
    /// skip hashing `src` for a guaranteed exact-lookup miss.
    pub(super) max_len: usize,
    /// Per-cache randomized seed for precomputed `CacheKey::hash` and incremental stream hashes.
    hash_builder: RandomState,
}

impl Cache {
    fn new(bytes: usize) -> Self {
        rune::register_thread_rest_hook(rest_caches);
        Cache {
            docs: Budget::with_gauge(bytes, &MARKDOWN_GAUGE),
            recent: VecDeque::new(),
            max_len: 0,
            hash_builder: RandomState::new(),
        }
    }

    fn lookup_key<'a>(&self, src: &'a str, dialect: Dialect, transform_id: Option<(u64, u64)>) -> LookupKey<'a> {
        LookupKey::build(&self.hash_builder, src, dialect, transform_id)
    }

    #[cfg(test)]
    pub(super) fn peek(&self, src: &str, dialect: Dialect) -> Option<&Parsed> {
        let key = self.lookup_key(src, dialect, None);
        self.docs.peek(&key as &dyn CacheLookup)
    }

    #[cfg(test)]
    pub(super) fn expected_bytes(&self, src: &str, dialect: Dialect) -> Option<usize> {
        let lookup = self.lookup_key(src, dialect, None);
        let parsed = self.docs.peek(&lookup as &dyn CacheLookup)?;
        let key = CacheKey::new(src.into(), dialect, None, 0);
        Some(bytes::parsed_heap_bytes(&key, parsed))
    }

    #[cfg(test)]
    pub(super) fn peek_with_transform(&self, src: &str, dialect: Dialect, transform: &InputTransform) -> Option<&Parsed> {
        let key = self.lookup_key(src, dialect, Some(transform.id()));
        self.docs.peek(&key as &dyn CacheLookup)
    }

    fn remember(&mut self, entry: RecentEntry) {
        self.recent.retain(|e| e.key != entry.key);
        self.recent.push_front(entry);
        self.recent.truncate(RECENT);
    }

    fn rest(&mut self) {
        self.docs.rest();
        let docs = &self.docs;
        self.recent.retain(|e| docs.peek(&e.key as &dyn CacheLookup).is_some());
        self.max_len = self.docs.keys().map(|k| k.src.len()).max().unwrap_or(0);
    }
}

fn rest_caches() {
    CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
    STREAMS.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() { c.rest(); }
    }).ok();
}

thread_local! {
    // Pure font-independent parsed-document caches shared across windows; rested once all runtimes rest.
    pub(super) static CACHE: RefCell<Cache> = RefCell::new(Cache::new(CACHE_BYTES));
    /// Sources drawn while still arriving ([`Markdown::streaming`]), parsed with their tail
    /// settled (see [`super::stream`]); kept apart, since the same string parses differently.
    pub(super) static STREAMS: RefCell<Cache> = RefCell::new(Cache::new(STREAM_BYTES));
}

#[cfg(test)]
thread_local! {
    /// (whole documents parsed, streams parsed from their last block).
    pub(super) static PARSES: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    /// Top-level blocks parsed across whole and incremental parses (for stream-cost tests).
    pub(super) static REPARSED_BLOCKS: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn detect_eof_deep_tail(src: &str, blocks: &[Block], maps: &[BlockMap]) -> Option<(usize, usize)> {
    let mut b = blocks.last()?;
    let mut m = maps.last()?;
    loop {
        match (b, m) {
            (Block::List { items, .. }, BlockMap::List(imaps)) => {
                b = items.last()?.last()?;
                m = imaps.last()?.last()?;
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                b = inner.last()?;
                m = imaps.last()?;
            }
            (Block::Para(_), BlockMap::DeepTail { map, .. }) => {
                let first_src = map.0.first()?.src();
                let last_src = map.0.last()?.src();
                if src[last_src.end..].bytes().any(|c| !c.is_ascii_whitespace()) {
                    return None;
                }
                let cut_start = src[..first_src.start].rfind('\n').map_or(0, |i| i + 1);
                let nl = src[cut_start..].find('\n').map_or(src.len(), |d| cut_start + d);
                let (cols, blank, fence) = super::parser::line_indent_cols(&src.as_bytes()[cut_start..nl]);
                return (!blank && !fence && cols >= 4).then_some((cut_start, cols));
            }
            _ => return None,
        }
    }
}

fn replace_eof_deep_tail(blocks: &mut [Block], maps: &mut [BlockMap], nb: Block, nm: BlockMap) -> Option<(usize, usize)> {
    let (Some(mut b), Some(mut m)) = (blocks.last_mut(), maps.last_mut()) else { return None };
    loop {
        match (b, m) {
            (Block::List { items, .. }, BlockMap::List(imaps)) => {
                let (Some(ib), Some(im)) = (items.last_mut().and_then(|v| v.last_mut()), imaps.last_mut().and_then(|v| v.last_mut())) else {
                    return None;
                };
                b = ib;
                m = im;
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                let (Some(ib), Some(im)) = (inner.last_mut(), imaps.last_mut()) else { return None };
                b = ib;
                m = im;
            }
            (b_leaf @ Block::Para(_), m_leaf @ BlockMap::DeepTail { .. }) => {
                let old_bytes = bytes::block_heap_bytes(b_leaf) + bytes::block_map_heap_bytes(m_leaf);
                let new_bytes = bytes::block_heap_bytes(&nb) + bytes::block_map_heap_bytes(&nm);
                *b_leaf = nb;
                *m_leaf = nm;
                return Some((old_bytes, new_bytes));
            }
            _ => return None,
        }
    }
}

/// Invalidates and rebuilds `base_meta`'s trailing `PreBlock` / `PreItem` chain along the spine
/// whose leaf `DeepTail` block was replaced by `extend_eof_deep_tail`, keeping settled earlier
/// top-level `Rc<PreBlock>`s (`0..last`) and settled sibling `PreItem`s (`0..k-1`) untouched.
fn replace_eof_deep_tail_last_meta(base_meta: &Meta, blocks: &[Block], maps: &[BlockMap]) -> Option<Rc<super::memo::PreBlock>> {
    enum Spine<'a> {
        Quote(&'a super::memo::PreBlock),
        List(Option<u64>, &'a super::memo::PreBlock, &'a super::memo::PreItem),
    }
    if blocks.is_empty() || base_meta.len() != blocks.len() || maps.len() != blocks.len() {
        return None;
    }
    let last = blocks.len() - 1;
    let (mut b, mut m, mut pb) = (&blocks[last], &maps[last], base_meta[last].as_ref());
    let mut spine = Vec::new();
    let mut cur = loop {
        match (b, m) {
            (Block::List { start, items }, BlockMap::List(imaps)) => {
                if pb.items.len() != items.len() {
                    return None;
                }
                let item_pb = pb.items.last()?;
                let item_blocks = items.last()?;
                let item_maps = imaps.last()?;
                if item_pb.inner.len() != item_blocks.len() {
                    return None;
                }
                spine.push(Spine::List(*start, pb, item_pb));
                b = item_blocks.last()?;
                m = item_maps.last()?;
                pb = item_pb.inner.last()?.as_ref();
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                if pb.inner.len() != inner.len() {
                    return None;
                }
                spine.push(Spine::Quote(pb));
                b = inner.last()?;
                m = imaps.last()?;
                pb = pb.inner.last()?.as_ref();
            }
            (Block::Para(_), BlockMap::DeepTail { .. }) => break super::memo::precompute_block(b, Some(m)),
            _ => return None,
        }
    };
    while let Some(step) = spine.pop() {
        cur = match step {
            Spine::Quote(old_q) => {
                let mut children: Vec<_> = old_q.inner[..old_q.inner.len() - 1].to_vec();
                children.push(cur);
                super::memo::rebuild_quote_meta(children.into_boxed_slice())
            }
            Spine::List(start, old_l, old_it) => {
                let mut item_children: Vec<_> = old_it.inner[..old_it.inner.len() - 1].to_vec();
                item_children.push(cur);
                let new_item = super::memo::rebuild_item_meta(item_children.into_boxed_slice());
                let mut items: Vec<_> = old_l.items[..old_l.items.len() - 1].to_vec();
                items.push(new_item);
                super::memo::rebuild_list_meta(start, items.into_boxed_slice())
            }
        };
    }
    Some(cur)
}

fn can_extend_eof_deep_tail(base: &Parsed, base_len: usize, src: &str) -> Option<(usize, usize)> {
    let (cut_start, min_cols) = base.eof_deep_tail?;
    if cut_start > base_len || base_len > src.len() {
        return None;
    }
    let check_from = base.last_nl.map_or(cut_start, |i| (i + 1).max(cut_start));
    if deep_tail::deep_tail_may_have_ref_def(src.as_bytes(), cut_start, check_from) {
        return None;
    }
    let bytes = src.as_bytes();
    let mut pos = check_from;
    while pos < bytes.len() {
        if let Some(rel_nl) = bytes[pos..].iter().position(|&b| b == b'\n') {
            let nl = pos + rel_nl;
            let (cols, _, fence) = super::parser::line_indent_cols(&bytes[pos..nl]);
            if fence || cols < min_cols {
                return None;
            }
            pos = nl + 1;
        } else {
            let (cols, blank, fence) = super::parser::line_indent_cols(&bytes[pos..]);
            if !blank && (fence || cols < min_cols) {
                return None;
            }
            break;
        }
    }
    let (mut b, mut m) = (base.doc.0.last()?, base.doc.4.last()?);
    loop {
        match (b, m) {
            (Block::List { items, .. }, BlockMap::List(imaps)) => {
                b = items.last()?.last()?;
                m = imaps.last()?.last()?;
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                b = inner.last()?;
                m = imaps.last()?;
            }
            (Block::Para(_), BlockMap::DeepTail { .. }) => return Some((cut_start, min_cols)),
            _ => return None,
        }
    }
}

fn extend_eof_deep_tail_owned(
    base: Parsed,
    base_len: usize,
    (cut_start, min_cols): (usize, usize),
    src: &str,
    streaming: bool,
) -> Parsed {
    let (nb, nm) = super::parser::build_deep_tail(src, cut_start..src.len());
    let Parsed {
        doc: (blocks_rc, sources, tasks, starts, maps_rc),
        cuts,
        meta: meta_rc,
        chunks: chunks_rc,
        mut ast_bytes,
        mut meta_bytes,
        has_ref_def,
        eof_scan,
        last_nl,
        ..
    } = base;
    let (mut new_blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let (mut new_maps, maps_cloned) = rc_into_vec(maps_rc);
    let delta = replace_eof_deep_tail(&mut new_blocks, &mut new_maps, nb, nm);
    debug_assert!(delta.is_some(), "can_extend_eof_deep_tail validated trailing DeepTail");
    if blocks_cloned || maps_cloned {
        ast_bytes = bytes::doc_ast_bytes(&new_blocks, &new_maps, &sources);
    } else if let Some((old_b, new_b)) = delta {
        ast_bytes = ast_bytes.saturating_sub(old_b) + new_b;
    }
    let last = new_blocks.len().saturating_sub(1);
    let updated_last = replace_eof_deep_tail_last_meta(&meta_rc, &new_blocks, &new_maps);
    let new_meta = match updated_last {
        Some(cur) => {
            let (mut m, _) = rc_into_vec(meta_rc);
            if let Some(slot) = m.get_mut(last) {
                meta_bytes = meta_bytes.saturating_sub(slot.heap_bytes()) + cur.heap_bytes();
                *slot = cur;
            }
            m
        }
        None => {
            let m: Vec<_> = new_blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, new_maps.get(i))).collect();
            meta_bytes = m.iter().map(|p| p.heap_bytes()).sum();
            m
        }
    };
    let mut chunks = rc_into_inner(chunks_rc);
    if streaming {
        chunks.sync(last, &new_blocks, &new_meta, &sources, &tasks, &new_maps);
    }
    Parsed {
        doc: (Rc::new(new_blocks), sources, tasks, starts, Rc::new(new_maps)),
        cuts,
        meta: Rc::new(new_meta),
        chunks: Rc::new(chunks),
        ast_bytes,
        meta_bytes,
        has_ref_def,
        eof_scan: if has_ref_def { eof_scan } else { ref_def::scan_from(eof_scan, &src.as_bytes()[base_len..]).0 },
        last_nl: last_newline_after(src.as_bytes(), base_len, last_nl),
        eof_deep_tail: Some((cut_start, min_cols)),
        table_tail: table_tail::TableTail::None,
    }
}

/// [`parse`] memoised by source on this thread. Every document the last two commits drew stays
/// cached however many there are; past a memory budget the least recently drawn of the rest go.
pub fn parse_cached(src: &str) -> Rc<Vec<Block>> {
    doc_cached(src).0
}

/// [`parse_with`] memoised by `(src, dialect)` on this thread, sharing the parse cache with
/// [`Markdown`], [`find_with`], and [`Rendered::new_with`].
pub fn parse_cached_with(src: &str, dialect: Dialect) -> Rc<Vec<Block>> {
    doc_cached_with_meta(src, dialect).0.0
}

/// [`parse_with_transform`] memoised by `(src, dialect, transform)` on this thread, sharing the
/// parse cache with [`Markdown`], [`find_with_transform`], and [`Rendered::new_with_transform`].
pub fn parse_cached_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Rc<Vec<Block>> {
    doc_cached_with_transform(src, dialect, Some(transform)).0.0
}

pub(super) fn doc_cached(src: &str) -> Doc {
    doc_cached_with_meta(src, Dialect::default()).0
}

pub(super) fn doc_cached_with_meta(src: &str, dialect: Dialect) -> (Doc, Meta) {
    doc_cached_with_transform(src, dialect, None)
}

pub(super) fn doc_cached_with_transform(
    src: &str,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> (Doc, Meta) {
    let (doc, meta, _) = cached_in(&CACHE, src, super::parser::parse_doc_with_refs, false, dialect, transform);
    (doc, meta)
}

/// [`doc_cached`] for a source still arriving.
#[cfg(test)]
pub(super) fn stream_cached(src: &str) -> Doc {
    stream_cached_with_meta(src, Dialect::default()).0
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn stream_cached_with_meta(src: &str, dialect: Dialect) -> (Doc, Meta) {
    let (doc, meta, _) = stream_cached_with_chunks(src, dialect);
    (doc, meta)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn stream_cached_with_chunks(src: &str, dialect: Dialect) -> (Doc, Meta, Chunks) {
    stream_cached_with_transform(src, dialect, None)
}

pub(super) fn stream_cached_with_transform(
    src: &str,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> (Doc, Meta, Chunks) {
    cached_in(&STREAMS, src, super::stream::parse_streaming_with_refs, true, dialect, transform)
}

enum ExtendPlan {
    DeepTail {
        base_len: usize,
        cut_start: usize,
        min_cols: usize,
        cut_fallback: Option<(usize, Cut, ref_def::ScanState)>,
    },
    TableTail { base_len: usize, open: table_tail::OpenTableTail, eof_scan: ref_def::ScanState },
    Cut { base_len: usize, cut_idx: usize, cut: Cut, eof_scan: ref_def::ScanState },
}

fn plan_extend(
    base: &Parsed,
    base_len: usize,
    src: &str,
    allow_deep_tail: bool,
    allow_table_tail: bool,
    has_transform: bool,
) -> Option<ExtendPlan> {
    if allow_deep_tail && let Some((cut_start, min_cols)) = can_extend_eof_deep_tail(base, base_len, src) {
        let cut_fallback = if has_transform { find_extend_cut(base, base_len, src) } else { None };
        return Some(ExtendPlan::DeepTail { base_len, cut_start, min_cols, cut_fallback });
    }
    if allow_table_tail && let Some((open, eof_scan)) = table_tail::plan_table_tail(base, base_len, src) {
        return Some(ExtendPlan::TableTail { base_len, open, eof_scan });
    }
    find_extend_cut(base, base_len, src)
        .map(|(cut_idx, cut, eof_scan)| ExtendPlan::Cut { base_len, cut_idx, cut, eof_scan })
}

fn cached_in(
    tls: &'static std::thread::LocalKey<RefCell<Cache>>,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> (Doc, Meta, Chunks) {
    let transform_id = transform.map(InputTransform::id);
    let mut candidates = Candidates::new();
    let mut prefix_hasher: Option<(usize, DefaultHasher)> = None;
    let mut extend: Option<(Parsed, ExtendPlan)> = None;
    let hit = tls.with_borrow_mut(|c| {
        if src.len() <= c.max_len {
            let lookup = c.lookup_key(src, dialect, transform_id);
            if let Some(hit) = c.docs.get(&lookup as &dyn CacheLookup) {
                return Some((hit.doc.clone(), hit.meta.clone(), hit.chunks.clone()));
            }
        }
        // Sort matching recent indices by descending length before verifying `starts_with`.
        let mut order = [0usize; RECENT];
        let mut order_len = 0usize;
        let src_bytes = src.as_bytes();
        for (idx, entry) in c.recent.iter().enumerate().take(RECENT) {
            let k = &entry.key;
            if k.dialect == dialect
                && k.transform_id == transform_id
                && src.len() > k.src.len()
                && prefix_spot_match(src_bytes, k.src.as_bytes())
            {
                order[order_len] = idx;
                order_len += 1;
            }
        }
        order[..order_len].sort_unstable_by_key(|&idx| std::cmp::Reverse(c.recent[idx].key.src.len()));
        for &idx in &order[..order_len] {
            let entry = &c.recent[idx];
            if src.starts_with(&*entry.key.src) {
                if prefix_hasher.is_none() {
                    prefix_hasher = Some((entry.key.src.len(), entry.src_hasher.clone()));
                }
                candidates.push(entry.key.clone());
            }
        }
        let allow_deep_tail = streaming;
        let allow_table_tail = transform.is_none();
        let has_transform = transform.is_some();
        for slot in &mut candidates.slots[..candidates.len] {
            let CandidateSlot::Pending(last) = slot else { continue };
            let Some(base) = c.docs.peek(last) else { continue };
            let Some(plan) = plan_extend(base, last.src.len(), src, allow_deep_tail, allow_table_tail, has_transform) else { continue };
            let owned = base.clone();
            // Drop the superseded prefix *before* extending when nothing drew it this commit, so every
            // `Rc<Vec<_>>` inside `owned` drops to strong count 1 and truncates/extends in place with
            // zero cloning of settled prefix blocks.
            if !c.docs.used_now(last) {
                c.docs.remove(last);
                c.recent.retain(|e| e.key != *last);
                *slot = CandidateSlot::Removed;
            }
            extend = Some((owned, plan));
            break;
        }
        None
    });
    if let Some(hit) = hit {
        return hit;
    }
    // Run any user-supplied transform and parsing outside the TLS `RefCell` borrow so re-entrant
    // cache reads inside a transform closure cannot panic on double-borrow.
    let parsed = extend
        .and_then(|(owned, plan)| match plan {
            ExtendPlan::DeepTail { base_len, cut_start, min_cols, cut_fallback } => {
                if transform.is_some_and(|t| !t.is_identity(&src[cut_start..])) {
                    let (cut_idx, cut, eof_scan) = cut_fallback?;
                    extend_owned(owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform)
                } else {
                    #[cfg(test)]
                    REPARSED_BLOCKS.with(|n| n.set(n.get() + 1));
                    Some(extend_eof_deep_tail_owned(owned, base_len, (cut_start, min_cols), src, streaming))
                }
            }
            ExtendPlan::TableTail { base_len, open, eof_scan } => {
                table_tail::extend_table_tail_owned(owned, base_len, open, eof_scan, src, parse, streaming, dialect)
            }
            ExtendPlan::Cut { base_len, cut_idx, cut, eof_scan } => {
                extend_owned(owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform)
            }
        })
        .unwrap_or_else(|| parse_full(src, parse, streaming, dialect, transform));
    tls.with_borrow_mut(|c| {
        // A stream's earlier strings are dead once it grows, unless something drew one this
        // commit; skip entries already dropped above to avoid redundant lookups.
        for slot in &candidates.slots[..candidates.len] {
            let CandidateSlot::Pending(last) = slot else { continue };
            if !c.docs.used_now(last) {
                c.docs.remove(last);
                c.recent.retain(|e| e.key != *last);
            }
        }
        let src_hasher = match prefix_hasher {
            Some((prefix_len, mut h)) => {
                write_src_bytes(&mut h, &src.as_bytes()[prefix_len..]);
                h
            }
            None => {
                let mut h = c.hash_builder.build_hasher();
                write_src_bytes(&mut h, src.as_bytes());
                h
            }
        };
        let hash = finish_key_hash(src_hasher.clone(), dialect, transform_id);
        let key = CacheKey::new(src.into(), dialect, transform_id, hash);
        let bytes = bytes::parsed_heap_bytes(&key, &parsed);
        let key_len = key.src.len();
        let evicted = c.docs.insert(key.clone(), parsed.clone(), bytes);
        if evicted {
            let docs = &c.docs;
            c.recent.retain(|e| docs.peek(&e.key as &dyn CacheLookup).is_some());
        }
        if !evicted || c.docs.peek(&key as &dyn CacheLookup).is_some() {
            c.max_len = c.max_len.max(key_len);
            c.remember(RecentEntry { key, src_hasher });
        }
    });
    (parsed.doc, parsed.meta, parsed.chunks)
}

fn parse_full(
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Parsed {
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0 + 1, p.get().1)));
    let ((mut blocks, mut sources, mut tasks, mut cuts, mut starts, mut maps), has_ref_def, edited, patch_start) =
        super::transform::parse_slice(src, 0, dialect, parse, transform, false)
            .unwrap_or_else(|| {
                let (doc, refs, patch_start) = parse(src, dialect);
                (doc, refs, false, patch_start)
            });
    fn trim_vec<T>(v: &mut Vec<T>, streaming: bool) {
        if !streaming {
            if v.capacity() > v.len() + v.len() / 4 { v.shrink_to_fit(); }
        } else if v.capacity() > v.len() + 64 {
            v.shrink_to(v.len() + 32);
        }
    }
    trim_vec(&mut blocks, streaming);
    trim_vec(&mut sources, streaming);
    trim_vec(&mut tasks, streaming);
    trim_vec(&mut cuts, streaming);
    trim_vec(&mut starts, streaming);
    trim_vec(&mut maps, streaming);
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + blocks.len()));
    let meta: Vec<Rc<super::memo::PreBlock>> =
        blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, maps.get(i))).collect();
    let ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    let meta_bytes: usize = meta.iter().map(|p| p.heap_bytes()).sum();
    let mut chunks = super::render::ChunkIndex::default();
    if streaming {
        chunks.sync(0, &blocks, &meta, &sources, &tasks, &maps);
    }
    let eof_deep_tail = if !edited { detect_eof_deep_tail(src, &blocks, &maps) } else { None };
    let table_tail = table_tail::detect_table_tail(src, &blocks, &cuts, &starts, &maps, has_ref_def, edited, patch_start, streaming, dialect);
    let last_nl = src.as_bytes().iter().rposition(|&b| b == b'\n');
    let eof_scan = if has_ref_def {
        ref_def::ScanState::default()
    } else {
        let scan_from = match table_tail {
            table_tail::TableTail::Open(open) => open.tail_start.min(src.len()),
            table_tail::TableTail::None => cuts.last().map_or(0, |c| c.at.min(src.len())),
        };
        ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[scan_from..]).0
    };
    Parsed {
        doc: (Rc::new(blocks), Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(maps)),
        cuts: Rc::new(cuts),
        meta: Rc::new(meta),
        chunks: Rc::new(chunks),
        ast_bytes,
        meta_bytes,
        has_ref_def,
        eof_scan,
        last_nl,
        eof_deep_tail,
        table_tail,
    }
}

/// Finds the last top-level block boundary on a finished line at or before `base_len`, advancing
/// `base.eof_scan` over only `base_len..src.len()` (`O(delta)`). A real reference definition
/// (`[x]: url`) can change links anywhere, so a source that has or may complete one parses whole.
fn find_extend_cut(base: &Parsed, base_len: usize, src: &str) -> Option<(usize, Cut, ref_def::ScanState)> {
    if base.has_ref_def {
        return None;
    }
    let last_nl = base.last_nl?;
    let i = base.cuts.iter().rposition(|c| c.at <= last_nl)?;
    let cut = base.cuts[i];
    if !(cut.at > 0 && cut.blocks <= base.doc.0.len()) {
        return None;
    }
    let (next_scan, may_have_ref_def) = ref_def::scan_from(base.eof_scan, &src.as_bytes()[base_len..]);
    if may_have_ref_def {
        return None;
    }
    Some((i, cut, next_scan))
}

/// Extends `base` in place (when uniquely owned) from `cut`, reusing every settled top-level
/// block, map, precomputed digest, and chunk summary before `cut.blocks`.
///
/// Returns `None` if `transform` synthesizes a reference definition or `pulldown-cmark` records
/// any real CommonMark §4.7 reference definition inside the tail so the caller falls back cleanly
/// to a whole-document parse.
#[allow(clippy::too_many_arguments)]
fn extend_owned(
    base: Parsed,
    base_len: usize,
    cut_idx: usize,
    cut: Cut,
    eof_scan: ref_def::ScanState,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Option<Parsed> {
    let tail_src = &src[cut.at..];
    let ((tail, tail_sources, tail_tasks, tail_cuts, tail_starts, shifted_maps), _, edited, patch_start) =
        super::transform::parse_slice(tail_src, cut.at, dialect, parse, transform, true)?;
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + tail.len()));
    let tail_meta: Vec<Rc<super::memo::PreBlock>> =
        tail.iter().enumerate().map(|(k, b)| super::memo::precompute_block(b, shifted_maps.get(k))).collect();
    let added_ast_bytes: usize = tail.iter().map(bytes::block_heap_bytes).sum::<usize>()
        + shifted_maps.iter().map(bytes::block_map_heap_bytes).sum::<usize>()
        + tail_sources.iter().map(bytes::source_heap_bytes).sum::<usize>();
    let added_meta_bytes: usize = tail_meta.iter().map(|p| p.heap_bytes()).sum();

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc,
        meta: meta_rc,
        chunks: chunks_rc,
        mut ast_bytes,
        mut meta_bytes,
        last_nl: base_last_nl,
        ..
    } = base;

    let (mut blocks, blocks_cloned) = rc_into_vec(blocks_rc);
    let dropped_blocks_bytes: usize = if blocks_cloned { 0 } else { blocks[cut.blocks..].iter().map(bytes::block_heap_bytes).sum() };
    blocks.truncate(cut.blocks);
    blocks.extend(tail);

    let (mut meta, _) = rc_into_vec(meta_rc);
    let dropped_meta_bytes: usize = meta[cut.blocks..].iter().map(|p| p.heap_bytes()).sum();
    meta.truncate(cut.blocks);
    meta.extend(tail_meta);
    meta_bytes = meta_bytes.saturating_sub(dropped_meta_bytes) + added_meta_bytes;

    let (mut sources, sources_cloned) = rc_into_vec(sources_rc);
    let dropped_sources_bytes: usize = if sources_cloned { 0 } else { sources[cut.sources..].iter().map(bytes::source_heap_bytes).sum() };
    sources.truncate(cut.sources);
    sources.extend(tail_sources);

    let (mut tasks, _) = rc_into_vec(tasks_rc);
    tasks.truncate(cut.tasks);
    tasks.extend(tail_tasks);

    let (mut starts, _) = rc_into_vec(starts_rc);
    starts.truncate(cut.blocks);
    starts.extend(tail_starts);

    let (mut maps, maps_cloned) = rc_into_vec(maps_rc);
    let dropped_maps_bytes: usize = if maps_cloned { 0 } else { maps[cut.blocks..].iter().map(bytes::block_map_heap_bytes).sum() };
    maps.truncate(cut.blocks);
    maps.extend(shifted_maps);
    if blocks_cloned || sources_cloned || maps_cloned {
        ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    } else {
        ast_bytes = ast_bytes
            .saturating_sub(dropped_blocks_bytes + dropped_maps_bytes + dropped_sources_bytes)
            + added_ast_bytes;
    }

    let prev_last_cut_at = cuts_rc.last().map_or(0, |c| c.at);
    let (mut cuts, _) = rc_into_vec(cuts_rc);
    cuts.truncate(cut_idx);
    cuts.extend(tail_cuts.into_iter().map(|c| Cut {
        at: c.at,
        blocks: c.blocks + cut.blocks,
        sources: c.sources + cut.sources,
        tasks: c.tasks + cut.tasks,
    }));

    let mut chunks = rc_into_inner(chunks_rc);
    if streaming {
        chunks.sync(cut.blocks, &blocks, &meta, &sources, &tasks, &maps);
    }
    let eof_deep_tail = if !edited { detect_eof_deep_tail(src, &blocks, &maps) } else { None };
    let table_tail = table_tail::detect_table_tail(src, &blocks, &cuts, &starts, &maps, false, edited, patch_start, streaming, dialect);
    let eof_scan = match table_tail {
        table_tail::TableTail::Open(open) => {
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[open.tail_start.min(src.len())..]).0
        }
        table_tail::TableTail::None
            if eof_scan.in_fence()
                && let Some(last_cut) = cuts.last()
                && last_cut.at > prev_last_cut_at.max(cut.at)
                && !deep_tail::tail_ends_in_open_code(&sources, &maps) =>
        {
            let scan_from = last_cut.at.min(src.len());
            ref_def::scan_from(ref_def::ScanState::default(), &src.as_bytes()[scan_from..]).0
        }
        table_tail::TableTail::None => eof_scan,
    };
    Some(Parsed {
        doc: (Rc::new(blocks), Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(maps)),
        cuts: Rc::new(cuts),
        meta: Rc::new(meta),
        chunks: Rc::new(chunks),
        ast_bytes,
        meta_bytes,
        has_ref_def: false,
        eof_scan,
        last_nl: last_newline_after(src.as_bytes(), base_len, base_last_nl),
        eof_deep_tail,
        table_tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parses() -> (usize, usize) {
        PARSES.with(Cell::get)
    }

    fn doc(prefix: &str) -> String {
        (0..60).map(|i| format!("{prefix} line {i} with **bold** and `code`.\n\n")).collect()
    }

    /// Two streams growing in turn each extend their own last block instead of making the other
    /// one parse whole: a recent ring of four holds both views' prefixes.
    #[test]
    fn two_concurrent_streams_each_keep_extending_their_own_parse() {
        let (a, b) = (doc("alpha"), doc("beta"));
        let before = parses();
        let step = 40;
        let mut at = 0;
        while at < a.len().max(b.len()) {
            at = (at + step).min(a.len().max(b.len()));
            let ea = at.min(a.len());
            let eb = at.min(b.len());
            let (ap, _) = stream_cached_with_meta(&a[..ea], Dialect::default());
            let (bp, _) = stream_cached_with_meta(&b[..eb], Dialect::default());
            if at >= a.len() {
                assert_eq!(*ap.0, super::super::parser::parse_doc(&a, true).0, "alpha matches its whole parse");
            }
            if at >= b.len() {
                assert_eq!(*bp.0, super::super::parser::parse_doc(&b, true).0, "beta matches its whole parse");
            }
        }
        let (whole, tail) = (parses().0 - before.0, parses().1 - before.1);
        assert!(whole <= 4, "a few strings parse whole, not one per chunk: {whole} of 90");
        assert!(tail > 40, "both streams extend their own parse: {tail} tail parses");
        STREAMS.with_borrow(|c| {
            assert!((2..=4).contains(&c.recent.len()), "both streams keep a live prefix");
            assert!(c.recent[0].key.src.len() >= c.recent[1].key.src.len());
        });
    }

    #[test]
    fn the_recent_ring_keeps_only_the_newest_four_sources() {
        for i in 0..7 {
            stream_cached_with_meta(&format!("document {i}\n\n- item"), Dialect::default());
        }
        STREAMS.with_borrow(|c| {
            assert_eq!(c.recent.len(), 4);
            assert_eq!(&*c.recent[0].key.src, "document 6\n\n- item");
            assert_eq!(&*c.recent[3].key.src, "document 3\n\n- item");
        });
    }

    #[test]
    fn span_map_u32_round_trip_and_overflow_guard() {
        assert_eq!(std::mem::size_of::<super::parser::SpanMapEntry>(), 16);
        assert_eq!(std::mem::size_of::<(u32, u32, Style)>(), 12);

        let mut map = SpanMap::default();
        // Contiguous 1:1 entries coalesce cleanly.
        map.push(0..5, 0..5);
        map.push(5..11, 5..11);
        assert_eq!(map.0.len(), 1);
        assert_eq!(map.0[0].src(), 0..11);
        assert_eq!(map.0[0].out(), 0..11);

        // Shift and truncate round-trip exact byte coordinates.
        map.shift_src(100);
        assert_eq!(map.0[0].src(), 100..111);
        map.truncate_out(8);
        assert_eq!(map.0[0].src(), 100..108);
        assert_eq!(map.0[0].out(), 0..8);
        assert_eq!(map.map_ranges(&[102..106], "hello wo"), vec![2..6]);

        // Image alt-text ranges pack into u32 and truncate safely.
        map.set_images(&[(2, 7), (9, 12)]);
        map.truncate_out(5);
        assert_eq!(&*map.1, &[(2u32, 5u32)]);

        // Offsets past u32::MAX fail safely without panicking or wrapping.
        let huge = usize::try_from(u32::MAX).unwrap();
        let mut overflow = SpanMap::default();
        overflow.push(huge..huge.saturating_add(4), 0..4);
        assert!(overflow.0.is_empty(), "u32 overflow entry must be skipped safely");
        overflow.push(0..4, 0..4);
        overflow.shift_src(huge);
        assert!(overflow.0.is_empty(), "shift_src past u32::MAX must drop entry without wrapping");
    }

    #[test]
    fn cache_budget_counts_actual_ast_heap_bytes_and_enforces_cap() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut commit = || { rt.invalidate(); rt.frame(0.01); };
        commit();

        // A styled document with many spans and links allocates well over 2 * src.len() on the
        // heap; the cache budget must reflect the real AST + map + meta footprint.
        let rich: String = (0..120)
            .map(|i| format!("- Item **{i}** with `code_{i}` and [link {i}](https://example.com/{i})\n"))
            .collect();
        let before = CACHE.with_borrow(|c| c.docs.bytes());
        doc_cached(&rich);
        let (charged, expected) = CACHE.with_borrow(|c| {
            let exp = c.expected_bytes(&rich, Dialect::default()).expect("cached");
            (c.docs.bytes().saturating_sub(before), exp)
        });
        assert_eq!(charged, expected);
        assert!(
            expected > 2 * rich.len(),
            "accurate AST accounting ({expected} B) must exceed the old 2 * src.len() ({} B) underestimate",
            2 * rich.len(),
        );

        // Verify CACHE_BYTES (6 MiB) and STREAM_BYTES (1 MiB) budgets are tightened and enforced.
        assert_eq!(CACHE_BYTES, 6 << 20);
        assert_eq!(STREAM_BYTES, 1 << 20);
        let mut evict_test = Cache::new(16 * 1024);
        for i in 0..8 {
            commit();
            let s: String = (0..60).map(|j| format!("doc {i} para {j} **bold** `x`\n\n")).collect();
            let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, Dialect::default(), None);
            let key = CacheKey::new(s.into(), Dialect::default(), None, i as u64);
            let b = bytes::parsed_heap_bytes(&key, &parsed);
            evict_test.docs.insert(key, parsed, b);
        }
        assert!(
            evict_test.docs.bytes() <= 16 * 1024 + 64 * 1024,
            "budget must evict cold entries rather than growing unboundedly: {}",
            evict_test.docs.bytes(),
        );
    }
}
