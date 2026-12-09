//! Parsed documents kept across commits, and growing a stream's parse from its last block.

use std::collections::VecDeque;

use super::*;

mod ref_def;

pub(super) use ref_def::contains_ref_def;

pub(super) static MARKDOWN_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.markdown");

/// Estimated bytes of parsed documents kept beyond those on screen (see [`budget`]).
const CACHE_BYTES: usize = 8 << 20;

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
    /// Cached sum of `PreBlock::heap_bytes()` across `meta`, updated incrementally on extension.
    pub(super) meta_bytes: usize,
    /// Whether `pulldown-cmark` registered any link reference definition for the parsed source.
    pub(super) has_ref_def: bool,
    /// When `src` ended inside an active [`BlockMap::DeepTail`] at EOF, holds
    /// `(cut_start, min_indent_cols)` so streamed tokens that continue that deep tail update only
    /// the trailing `DeepTail` block without re-parsing the whole prefix.
    pub(super) eof_deep_tail: Option<(usize, usize)>,
}

#[inline]
fn rc_into_vec<T: Clone>(rc: Rc<Vec<T>>) -> Vec<T> {
    Rc::try_unwrap(rc).unwrap_or_else(|r| (*r).clone())
}

#[inline]
fn rc_into_inner<T: Clone>(rc: Rc<T>) -> T {
    Rc::try_unwrap(rc).unwrap_or_else(|r| (*r).clone())
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct CacheKey {
    pub(super) src: Rc<str>,
    pub(super) dialect: Dialect,
    pub(super) transform_id: Option<(u64, u64)>,
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_key().hash(state);
    }
}

pub(super) trait CacheLookup {
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>);
}

impl PartialEq for dyn CacheLookup + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.as_key() == other.as_key()
    }
}

impl Eq for dyn CacheLookup + '_ {}

impl Hash for dyn CacheLookup + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_key().hash(state);
    }
}

impl CacheLookup for CacheKey {
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>) {
        (&self.src, self.dialect, self.transform_id)
    }
}

impl CacheLookup for (&str, Dialect, Option<(u64, u64)>) {
    fn as_key(&self) -> (&str, Dialect, Option<(u64, u64)>) {
        *self
    }
}

impl<'a> std::borrow::Borrow<dyn CacheLookup + 'a> for CacheKey {
    fn borrow(&self) -> &(dyn CacheLookup + 'a) {
        self
    }
}

/// How many recently parsed streams a next string may extend. Two views streaming side by side
/// (a lab's columns, GrowThenShow) alternate strings, so one remembered source would thrash both
/// back to a whole parse on every chunk; four hold each view's last two prefixes.
const RECENT: usize = 4;

pub(super) struct Cache {
    pub(super) docs: Budget<CacheKey, Parsed>,
    /// The sources parsed recently, newest first, which a stream's next string may extend.
    pub(super) recent: VecDeque<CacheKey>,
    /// Upper bound on byte length of any key currently in `docs` so strictly longer stream appends
    /// skip hashing `src` for a guaranteed exact-lookup miss.
    pub(super) max_len: usize,
}

impl Cache {
    fn new(bytes: usize) -> Self {
        rune::register_thread_rest_hook(rest_caches);
        Cache { docs: Budget::with_gauge(bytes, &MARKDOWN_GAUGE), recent: VecDeque::new(), max_len: 0 }
    }

    #[cfg(test)]
    pub(super) fn peek(&self, src: &str, dialect: Dialect) -> Option<&Parsed> {
        self.docs.peek(&(src, dialect, None) as &dyn CacheLookup)
    }

    #[cfg(test)]
    pub(super) fn peek_with_transform(&self, src: &str, dialect: Dialect, transform: &InputTransform) -> Option<&Parsed> {
        self.docs.peek(&(src, dialect, Some(transform.id())) as &dyn CacheLookup)
    }

    fn remember(&mut self, key: CacheKey) {
        self.recent.retain(|k| *k != key);
        self.recent.push_front(key);
        self.recent.truncate(RECENT);
    }

    fn rest(&mut self) {
        self.docs.rest();
        let docs = &self.docs;
        self.recent.retain(|k| docs.peek(k as &dyn CacheLookup).is_some());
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
    pub(super) static STREAMS: RefCell<Cache> = RefCell::new(Cache::new(CACHE_BYTES / 4));
}

#[cfg(test)]
thread_local! {
    /// (whole documents parsed, streams parsed from their last block).
    pub(super) static PARSES: Cell<(usize, usize)> = const { Cell::new((0, 0)) };
    /// Top-level blocks parsed across whole and incremental parses (for stream-cost tests).
    pub(super) static REPARSED_BLOCKS: Cell<usize> = const { Cell::new(0) };
}

fn detect_eof_deep_tail(src: &str, blocks: &[Block], maps: &[BlockMap]) -> Option<(usize, usize)> {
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
                let first_src = &map.0.first()?.0;
                let last_src = &map.0.last()?.0;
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

fn replace_eof_deep_tail(blocks: &mut [Block], maps: &mut [BlockMap], nb: Block, nm: BlockMap) -> bool {
    let (Some(mut b), Some(mut m)) = (blocks.last_mut(), maps.last_mut()) else { return false };
    loop {
        match (b, m) {
            (Block::List { items, .. }, BlockMap::List(imaps)) => {
                let (Some(ib), Some(im)) = (items.last_mut().and_then(|v| v.last_mut()), imaps.last_mut().and_then(|v| v.last_mut())) else {
                    return false;
                };
                b = ib;
                m = im;
            }
            (Block::Quote(inner), BlockMap::Quote(imaps)) => {
                let (Some(ib), Some(im)) = (inner.last_mut(), imaps.last_mut()) else { return false };
                b = ib;
                m = im;
            }
            (b_leaf @ Block::Para(_), m_leaf @ BlockMap::DeepTail { .. }) => {
                *b_leaf = nb;
                *m_leaf = nm;
                return true;
            }
            _ => return false,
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
    let check_from = src[..base_len].rfind('\n').map_or(cut_start, |i| (i + 1).max(cut_start));
    if src[check_from..].contains("]:") {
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

fn extend_eof_deep_tail_owned(base: Parsed, (cut_start, min_cols): (usize, usize), src: &str, streaming: bool) -> Parsed {
    let (nb, nm) = super::parser::build_deep_tail(src, cut_start..src.len());
    let Parsed { doc: (blocks_rc, sources, tasks, starts, maps_rc), cuts, meta: meta_rc, chunks: chunks_rc, mut meta_bytes, has_ref_def, .. } = base;
    let mut new_blocks = rc_into_vec(blocks_rc);
    let mut new_maps = rc_into_vec(maps_rc);
    let ok = replace_eof_deep_tail(&mut new_blocks, &mut new_maps, nb, nm);
    debug_assert!(ok, "can_extend_eof_deep_tail validated trailing DeepTail");
    let last = new_blocks.len().saturating_sub(1);
    let updated_last = replace_eof_deep_tail_last_meta(&meta_rc, &new_blocks, &new_maps);
    let new_meta = match updated_last {
        Some(cur) => {
            let mut m = rc_into_vec(meta_rc);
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
        meta_bytes,
        has_ref_def,
        eof_deep_tail: Some((cut_start, min_cols)),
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
    DeepTail(usize, usize),
    Cut(usize, Cut),
}

enum CacheStep {
    Hit((Doc, Meta, Chunks)),
    Miss {
        candidates: Vec<CacheKey>,
        extend: Option<(Parsed, ExtendPlan)>,
    },
}

fn plan_extend(base: &Parsed, base_len: usize, src: &str, allow_deep_tail: bool) -> Option<ExtendPlan> {
    if allow_deep_tail && let Some((cut_start, min_cols)) = can_extend_eof_deep_tail(base, base_len, src) {
        return Some(ExtendPlan::DeepTail(cut_start, min_cols));
    }
    find_extend_cut(base, base_len, src).map(|(i, cut)| ExtendPlan::Cut(i, cut))
}

fn cached_in(
    tls: &'static std::thread::LocalKey<RefCell<Cache>>,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> (Doc, Meta, Chunks) {
    let transform_id = transform.map(InputTransform::id);
    let step = tls.with_borrow_mut(|c| {
        if src.len() <= c.max_len
            && let Some(hit) = c.docs.get(&(src, dialect, transform_id) as &dyn CacheLookup)
        {
            return CacheStep::Hit((hit.doc.clone(), hit.meta.clone(), hit.chunks.clone()));
        }
        // The longest recent prefix `src` grows, trying shorter ones in turn if the longest was
        // evicted from the budget: two views streaming at once each keep their own prefix.
        let mut candidates: Vec<CacheKey> = c.recent.iter()
            .filter(|k| {
                k.dialect == dialect
                    && k.transform_id == transform_id
                    && src.len() > k.src.len()
                    && (k.src.is_empty() || src.as_bytes()[k.src.len() - 1] == k.src.as_bytes()[k.src.len() - 1])
                    && src.starts_with(&*k.src)
            })
            .cloned()
            .collect();
        candidates.sort_unstable_by_key(|k| std::cmp::Reverse(k.src.len()));
        let mut extend = None;
        let allow_deep_tail = streaming && transform.is_none();
        for last in &candidates {
            let Some(base) = c.docs.peek(last) else { continue };
            let Some(plan) = plan_extend(base, last.src.len(), src, allow_deep_tail) else { continue };
            let owned = base.clone();
            // Drop the superseded prefix *before* extending when nothing drew it this commit, so every
            // `Rc<Vec<_>>` inside `owned` drops to strong count 1 and truncates/extends in place with
            // zero cloning of settled prefix blocks.
            if !c.docs.used_now(last) {
                c.docs.remove(last);
                c.recent.retain(|k| k != last);
            }
            extend = Some((owned, plan));
            break;
        }
        CacheStep::Miss { candidates, extend }
    });
    let (candidates, extend) = match step {
        CacheStep::Hit(hit) => return hit,
        CacheStep::Miss { candidates, extend } => (candidates, extend),
    };
    // Run any user-supplied transform and parsing outside the TLS `RefCell` borrow so re-entrant
    // cache reads inside a transform closure cannot panic on double-borrow.
    let parsed = extend
        .and_then(|(owned, plan)| match plan {
            ExtendPlan::DeepTail(cut_start, min_cols) => {
                #[cfg(test)]
                REPARSED_BLOCKS.with(|n| n.set(n.get() + 1));
                Some(extend_eof_deep_tail_owned(owned, (cut_start, min_cols), src, streaming))
            }
            ExtendPlan::Cut(i, cut) => extend_owned(owned, i, cut, src, parse, streaming, dialect, transform),
        })
        .unwrap_or_else(|| parse_full(src, parse, streaming, dialect, transform));
    tls.with_borrow_mut(|c| {
        // A stream's earlier strings are dead once it grows, unless something drew one this
        // commit; left in, a long stream would fill the budget with its prefixes.
        for last in &candidates {
            if !c.docs.used_now(last) {
                c.docs.remove(last);
                c.recent.retain(|k| k != last);
            }
        }
        let key = CacheKey { src: src.into(), dialect, transform_id };
        // Parsed text is about as long as its source, plus each block's bookkeeping and nested digests.
        let bytes = 2 * src.len() + 64 * parsed.cuts.len() + parsed.meta_bytes + parsed.chunks.heap_bytes() + 128;
        let key_len = key.src.len();
        let evicted = c.docs.insert(key.clone(), parsed.clone(), bytes);
        if evicted {
            let docs = &c.docs;
            c.recent.retain(|k| docs.peek(k as &dyn CacheLookup).is_some());
        }
        if !evicted || c.docs.peek(&key as &dyn CacheLookup).is_some() {
            c.max_len = c.max_len.max(key_len);
            c.remember(key);
        }
    });
    (parsed.doc, parsed.meta, parsed.chunks)
}

fn parse_full(
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Parsed {
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0 + 1, p.get().1)));
    let ((blocks, sources, tasks, cuts, starts, maps), has_ref_def) =
        super::transform::parse_slice(src, 0, dialect, parse, transform, false)
            .unwrap_or_else(|| parse(src, dialect));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + blocks.len()));
    let meta: Vec<Rc<super::memo::PreBlock>> =
        blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, maps.get(i))).collect();
    let meta_bytes: usize = meta.iter().map(|p| p.heap_bytes()).sum();
    let mut chunks = super::render::ChunkIndex::default();
    if streaming {
        chunks.sync(0, &blocks, &meta, &sources, &tasks, &maps);
    }
    let eof_deep_tail = if transform.is_none() { detect_eof_deep_tail(src, &blocks, &maps) } else { None };
    Parsed {
        doc: (Rc::new(blocks), Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(maps)),
        cuts: Rc::new(cuts),
        meta: Rc::new(meta),
        chunks: Rc::new(chunks),
        meta_bytes,
        has_ref_def,
        eof_deep_tail,
    }
}

/// Finds the last top-level block boundary on a finished line at or before `base_len`. A reference
/// definition (`[x]: url`) can change links anywhere, so a source that may hold one parses whole;
/// scanning from `cut.at` preserves top-level fence/container state and catches definitions split
/// across chunk boundaries without rescanning the settled prefix.
fn find_extend_cut(base: &Parsed, base_len: usize, src: &str) -> Option<(usize, Cut)> {
    if base.has_ref_def {
        return None;
    }
    let i = base.cuts.iter().rposition(|c| c.at <= base_len && src[c.at..base_len].contains('\n'))?;
    let cut = base.cuts[i];
    if cut.at == 0 || cut.blocks >= base.doc.0.len() {
        return None;
    }
    if contains_ref_def(&src.as_bytes()[cut.at..]) {
        return None;
    }
    Some((i, cut))
}

/// Extends `base` in place (when uniquely owned) from `cut`, reusing every settled top-level
/// block, map, precomputed digest, and chunk summary before `cut.blocks`.
///
/// Returns `None` if `transform` synthesizes a reference definition candidate or `pulldown-cmark`
/// registers one inside the tail so the caller falls back cleanly to a whole-document parse.
#[allow(clippy::too_many_arguments)]
fn extend_owned(
    base: Parsed,
    cut_idx: usize,
    cut: Cut,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
) -> Option<Parsed> {
    let tail_src = &src[cut.at..];
    let ((tail, tail_sources, tail_tasks, tail_cuts, tail_starts, shifted_maps), _) =
        super::transform::parse_slice(tail_src, cut.at, dialect, parse, transform, true)?;
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + tail.len()));
    let tail_meta: Vec<Rc<super::memo::PreBlock>> =
        tail.iter().enumerate().map(|(k, b)| super::memo::precompute_block(b, shifted_maps.get(k))).collect();
    let added_meta_bytes: usize = tail_meta.iter().map(|p| p.heap_bytes()).sum();

    let Parsed {
        doc: (blocks_rc, sources_rc, tasks_rc, starts_rc, maps_rc),
        cuts: cuts_rc,
        meta: meta_rc,
        chunks: chunks_rc,
        mut meta_bytes,
        ..
    } = base;

    let mut blocks = rc_into_vec(blocks_rc);
    blocks.truncate(cut.blocks);
    blocks.extend(tail);

    let mut meta = rc_into_vec(meta_rc);
    let dropped_meta_bytes: usize = meta[cut.blocks..].iter().map(|p| p.heap_bytes()).sum();
    meta.truncate(cut.blocks);
    meta.extend(tail_meta);
    meta_bytes = meta_bytes.saturating_sub(dropped_meta_bytes) + added_meta_bytes;

    let mut sources = rc_into_vec(sources_rc);
    sources.truncate(cut.sources);
    sources.extend(tail_sources);

    let mut tasks = rc_into_vec(tasks_rc);
    tasks.truncate(cut.tasks);
    tasks.extend(tail_tasks);

    let mut starts = rc_into_vec(starts_rc);
    starts.truncate(cut.blocks);
    starts.extend(tail_starts);

    let mut maps = rc_into_vec(maps_rc);
    maps.truncate(cut.blocks);
    maps.extend(shifted_maps);

    let mut cuts = rc_into_vec(cuts_rc);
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
    let eof_deep_tail = if transform.is_none() { detect_eof_deep_tail(src, &blocks, &maps) } else { None };
    Some(Parsed {
        doc: (Rc::new(blocks), Rc::new(sources), Rc::new(tasks), Rc::new(starts), Rc::new(maps)),
        cuts: Rc::new(cuts),
        meta: Rc::new(meta),
        chunks: Rc::new(chunks),
        meta_bytes,
        has_ref_def: false,
        eof_deep_tail,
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
            assert!(c.recent[0].src.len() >= c.recent[1].src.len());
        });
    }

    #[test]
    fn the_recent_ring_keeps_only_the_newest_four_sources() {
        for i in 0..7 {
            stream_cached_with_meta(&format!("document {i}\n\n- item"), Dialect::default());
        }
        STREAMS.with_borrow(|c| {
            assert_eq!(c.recent.len(), 4);
            assert_eq!(&*c.recent[0].src, "document 6\n\n- item");
            assert_eq!(&*c.recent[3].src, "document 3\n\n- item");
        });
    }
}
