//! Parsed documents kept across commits, and growing a stream's parse from its last block.

use std::collections::VecDeque;

use super::*;

mod bytes;
mod code_tail;
mod deep_tail;
mod extend;
mod key;
mod lists;
mod ref_def;
mod source;
mod table_tail;
pub(super) use bytes::{block_heap_bytes, block_map_heap_bytes, source_heap_bytes};
#[cfg(test)]
pub(super) use extend::{block_extend_clones, reset_block_extend_clones};
#[cfg(test)]
pub(super) use table_tail::{reset_table_tail_clones, table_tail_clones};
mod verified;

pub(super) use code_tail::is_unclosed_top_level_fence;
use deep_tail::detect_eof_deep_tail;
use extend::{ExtendPlan, extend_eof_deep_tail_owned, extend_owned, plan_extend};
#[cfg(test)]
use key::HASHED_SRC_BYTES;
pub(super) use key::copy_src_string;
use key::{
    CacheKey, CacheLookup, CandidateSlot, Candidates, FxStreamHasher, LookupKey, RECENT, RecentEntry,
    copy_src_rc, finish_key_hash, hash_bytes_fx, prefix_spot_match, starts_with_counted, write_src_bytes,
};
pub(super) use ref_def::contains_ref_def;
pub use source::{AppendableSource, MarkdownSource, StreamSourceKey};
pub(super) use source::CopySourceOwner;
pub(super) use verified::{doc_cached_verified, stream_cached_verified};

pub(super) static MARKDOWN_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.kit.markdown");

/// Accurate heap bytes of parsed documents kept beyond those on screen (see [`Budget`]).
const CACHE_BYTES: usize = 4 << 20;
/// Accurate heap bytes of streaming parsed documents kept beyond those on screen.
const STREAM_BYTES: usize = 1 << 20;

/// Set-associative source-hints and 128-bit digest cache (`64 × 4 = 256` entries), keyed by
/// `FxStreamHasher` and verified byte-for-byte against the owned `Box<str>` snapshot.
pub(super) const SRC_HINTS_SETS: usize = 64;
pub(super) const SRC_HINTS_WAYS: usize = 4;
pub(super) const SRC_HINTS_MAX_LEN: usize = 64 * 1024;
const SRC_HINTS_MAX_BYTES: usize = 2 << 20;

struct SrcHintsEntry {
    hash: u64,
    src: Box<str>,
    hints: renderers::SourceHints,
    digest: (u64, u64),
    stamp: u64,
}

#[derive(Default)]
pub(super) struct SrcHintsCache {
    sets: Vec<[Option<SrcHintsEntry>; SRC_HINTS_WAYS]>,
    bytes: usize,
    clock: u64,
}

impl SrcHintsCache {
    #[inline]
    pub(super) fn get(&mut self, src: &str, hash: u64) -> Option<(renderers::SourceHints, (u64, u64))> {
        if self.sets.is_empty() {
            return None;
        }
        let set = &mut self.sets[(hash as usize) & (SRC_HINTS_SETS - 1)];
        for slot in set.iter_mut() {
            if let Some(entry) = slot
                && entry.hash == hash
                && entry.src.len() == src.len()
                && entry.src.as_ref() == src
            {
                self.clock = self.clock.wrapping_add(1);
                entry.stamp = self.clock;
                return Some((entry.hints, entry.digest));
            }
        }
        None
    }

    pub(super) fn insert(&mut self, src: &str, hash: u64, hints: renderers::SourceHints, digest: (u64, u64)) {
        let len = src.len();
        if len > SRC_HINTS_MAX_LEN {
            return;
        }
        if self.sets.is_empty() {
            self.sets.resize_with(SRC_HINTS_SETS, || [const { None }; SRC_HINTS_WAYS]);
        }
        let set_idx = (hash as usize) & (SRC_HINTS_SETS - 1);
        let mut empty = None;
        let mut victim = 0usize;
        let mut oldest = u64::MAX;
        for (way, slot) in self.sets[set_idx].iter_mut().enumerate() {
            match slot {
                Some(entry) if entry.hash == hash && entry.src.len() == len && entry.src.as_ref() == src => {
                    self.clock = self.clock.wrapping_add(1);
                    entry.hints = hints;
                    entry.digest = digest;
                    entry.stamp = self.clock;
                    return;
                }
                Some(entry) if entry.stamp <= oldest => {
                    oldest = entry.stamp;
                    victim = way;
                }
                Some(_) => {}
                None if empty.is_none() => empty = Some(way),
                None => {}
            }
        }
        let victim = empty.unwrap_or(victim);
        if let Some(old) = self.sets[set_idx][victim].take() {
            self.bytes -= old.src.len();
        }
        while self.bytes + len > SRC_HINTS_MAX_BYTES {
            let Some((si, wi)) = self
                .sets
                .iter()
                .enumerate()
                .flat_map(|(si, s)| {
                    s.iter().enumerate().filter_map(move |(wi, e)| e.as_ref().map(|e| (si, wi, e.stamp)))
                })
                .min_by_key(|&(_, _, stamp)| stamp)
                .map(|(si, wi, _)| (si, wi))
            else {
                break;
            };
            if let Some(old) = self.sets[si][wi].take() {
                self.bytes -= old.src.len();
            }
        }
        self.clock = self.clock.wrapping_add(1);
        self.bytes += len;
        self.sets[set_idx][victim] = Some(SrcHintsEntry { hash, src: src.into(), hints, digest, stamp: self.clock });
    }

    pub(super) fn clear(&mut self) {
        self.sets = Vec::new();
        self.bytes = 0;
        self.clock = 0;
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize { self.bytes }
}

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
    /// for streaming and verified-key parses; empty for unkeyed static documents cached whole).
    pub(super) chunks: Chunks,
    /// Cached sum of owned AST + `BlockMap` + `Source` heap bytes beneath `doc`, updated incrementally.
    pub(super) ast_bytes: usize,
    /// Cached sum of `PreBlock::heap_bytes()` across `meta`, updated incrementally on extension.
    pub(super) meta_bytes: usize,
    /// Whether `pulldown-cmark` recorded any CommonMark §4.7 link reference definition for `src`.
    pub(super) has_ref_def: bool,
    /// Whether a non-identity [`InputTransform`] edited the input that produced this parse.
    pub(super) edited: bool,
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

#[inline]
fn trim_rc_vec_slack<T>(rc: &mut Rc<Vec<T>>) {
    if let Some(v) = Rc::get_mut(rc)
        && v.capacity() > v.len() + v.len() / 4
    {
        v.shrink_to_fit();
    }
}

fn build_meta(blocks: &[Block], maps: &[BlockMap]) -> (Vec<Rc<super::memo::PreBlock>>, usize) {
    let meta: Vec<Rc<super::memo::PreBlock>> =
        blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, maps.get(i))).collect();
    let meta_bytes: usize = meta.iter().map(|p| p.heap_bytes()).sum();
    (meta, meta_bytes)
}

impl Parsed {
    /// Materializes precomputed [`PreBlock`](super::memo::PreBlock) metadata when it was omitted
    /// by a `need_meta = false` parse. Returns `true` if metadata was populated.
    pub(super) fn ensure_meta(&mut self) -> bool {
        let (blocks, _, _, _, maps) = &self.doc;
        if self.meta.len() == blocks.len() {
            return false;
        }
        let (meta, meta_bytes) = build_meta(blocks, maps);
        self.meta = Rc::new(meta);
        self.meta_bytes = meta_bytes;
        true
    }

    /// Releases excess capacity (> 25% slack) on uniquely owned top-level vectors while idle
    /// without cloning shared `Rc`s or invalidating cached content.
    pub(super) fn trim_slack(&mut self) {
        trim_rc_vec_slack(&mut self.doc.0);
        trim_rc_vec_slack(&mut self.doc.1);
        trim_rc_vec_slack(&mut self.doc.2);
        trim_rc_vec_slack(&mut self.doc.3);
        trim_rc_vec_slack(&mut self.doc.4);
        trim_rc_vec_slack(&mut self.cuts);
        trim_rc_vec_slack(&mut self.meta);
        if let Some(chunks) = Rc::get_mut(&mut self.chunks) {
            chunks.trim_slack();
        }
    }
}

pub(super) struct Cache {
    pub(super) docs: Budget<CacheKey, Parsed>,
    /// Hot verified-append streaming entries keyed by `(source_id, dialect, transform_id)`.
    verified: verified::VerifiedCache,
    /// The sources parsed recently, newest first, which a stream's next string may extend.
    recent: VecDeque<RecentEntry>,
    code_tails: code_tail::CodeTailCache,
    /// Upper bound on byte length of any key currently in `docs` so strictly longer stream appends
    /// skip hashing `src` for a guaranteed exact-lookup miss.
    pub(super) max_len: usize,
    /// Content-verified `SourceHints` + 128-bit `PairHasher` digest cache for `Markdown::render`.
    pub(super) src_hints: SrcHintsCache,
}

impl Cache {
    fn new(bytes: usize) -> Self {
        rune::register_thread_rest_hook(rest_caches);
        rune::register_thread_trim_hook(trim_unused);
        let verified_bytes = (bytes / 4).clamp(1, STREAM_BYTES);
        let docs_bytes = bytes.saturating_sub(verified_bytes).max(1);
        Cache {
            docs: Budget::with_gauge(docs_bytes, &MARKDOWN_GAUGE),
            verified: verified::VerifiedCache::new(verified::MAX_VERIFIED_ENTRIES, verified_bytes),
            recent: VecDeque::new(),
            code_tails: code_tail::CodeTailCache::default(),
            max_len: 0,
            src_hints: SrcHintsCache::default(),
        }
    }

    fn lookup_key<'a>(&self, src: &'a str, dialect: Dialect, transform_id: Option<(u64, u64)>) -> LookupKey<'a> {
        LookupKey::build(src, dialect, transform_id)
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
        while self.recent.len() >= RECENT {
            self.recent.pop_back();
        }
        self.recent.push_front(entry);
    }

    fn drop_unused(&mut self, key: &CacheKey) -> bool {
        if self.docs.used_now(key) { return false; }
        self.docs.remove(key);
        self.recent.retain(|e| e.key != *key);
        self.code_tails.remove(key);
        true
    }

    fn trim_recent(&mut self) {
        let docs = &self.docs;
        self.recent.retain(|e| docs.peek(&e.key as &dyn CacheLookup).is_some());
        self.code_tails.retain(|k| docs.peek(k as &dyn CacheLookup).is_some(), true);
        if self.recent.is_empty() {
            if self.recent.capacity() > 0 {
                self.recent = VecDeque::new();
            }
        } else if self.recent.capacity() > RECENT {
            self.recent.shrink_to(RECENT);
        }
        self.max_len = self.docs.keys().map(|k| k.src.len()).max().unwrap_or(0);
    }

    pub(super) fn rest(&mut self) {
        self.docs.rest_evict_oversized();
        self.verified.rest();
        self.src_hints.clear();
        self.code_tails.clear();
        self.trim_recent();
    }

    fn trim_unused(&mut self) {
        self.docs.trim_unused();
        self.verified.trim_unused();
        self.trim_recent();
    }
}

fn rest_caches() {
    // Drop `text_links`'s `Weak` document handles first so `Rc::get_mut` succeeds inside
    // `Parsed::trim_slack()` when `VerifiedCache::rest()` runs below.
    super::text_links::rest_cache();
    CACHE.try_with(|c| { if let Ok(mut c) = c.try_borrow_mut() { c.rest(); } }).ok();
    STREAMS.try_with(|c| { if let Ok(mut c) = c.try_borrow_mut() { c.rest(); } }).ok();
}

/// Soft-trims Markdown parse, streaming, and text-link caches on this thread: sweeps stale entries
/// and shrinks sparse hash-table capacity with hysteresis while keeping warm entries intact.
pub fn trim_unused() {
    CACHE.try_with(|c| { if let Ok(mut c) = c.try_borrow_mut() { c.trim_unused(); } }).ok();
    STREAMS.try_with(|c| { if let Ok(mut c) = c.try_borrow_mut() { c.trim_unused(); } }).ok();
    super::text_links::trim_unused();
}

rune_core::tls::thread_local! {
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

#[inline]
pub(super) fn compute_src_digest(src: &str) -> (u64, u64) {
    let mut h = memo::PairHasher::new();
    src.hash(&mut h);
    h.finish128()
}

/// Looks up cached `(SourceHints, digest)` for `src`, returning `(None, None)` when `src` exceeds
/// [`SRC_HINTS_MAX_LEN`] so huge sources skip `FxStreamHasher` and the TLS borrow.
#[inline]
pub(super) fn lookup_src_hints(src: &str) -> (Option<u64>, Option<(renderers::SourceHints, (u64, u64))>) {
    if src.len() > SRC_HINTS_MAX_LEN {
        return (None, None);
    }
    let fx = hash_bytes_fx(src.as_bytes());
    let hit = CACHE
        .try_with(|c| c.try_borrow_mut().ok().and_then(|mut c| c.src_hints.get(src, fx)))
        .ok()
        .flatten();
    (Some(fx), hit)
}

#[inline]
pub(super) fn insert_src_hints(src: &str, fx: u64, hints: renderers::SourceHints, digest: (u64, u64)) {
    CACHE
        .try_with(|c| {
            if let Ok(mut c) = c.try_borrow_mut() {
                c.src_hints.insert(src, fx, hints, digest);
            }
        })
        .ok();
}

/// [`parse`] memoised by source on this thread. Every document the last two commits drew stays
/// cached however many there are; past a memory budget the least recently drawn of the rest go.
pub fn parse_cached(src: &str) -> Rc<Vec<Block>> { doc_cached(src).0 }

/// [`parse_with`] memoised by `(src, dialect)` on this thread, sharing the parse cache with
/// [`Markdown`], [`find_with`], and [`Rendered::new_with`].
pub fn parse_cached_with(src: &str, dialect: Dialect) -> Rc<Vec<Block>> {
    doc_cached_for_render(src, dialect, None, false).0.0
}

/// [`parse_with_transform`] memoised by `(src, dialect, transform)` on this thread, sharing the
/// parse cache with [`Markdown`], [`find_with_transform`], and [`Rendered::new_with_transform`].
pub fn parse_cached_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Rc<Vec<Block>> {
    doc_cached_for_render(src, dialect, Some(transform), false).0.0
}

pub(super) fn doc_cached(src: &str) -> Doc { doc_cached_for_render(src, Dialect::default(), None, false).0 }

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn doc_cached_with_meta(src: &str, dialect: Dialect) -> (Doc, Meta) {
    doc_cached_for_render(src, dialect, None, true)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn doc_cached_with_transform(src: &str, dialect: Dialect, transform: Option<&InputTransform>) -> (Doc, Meta) {
    doc_cached_for_render(src, dialect, transform, true)
}

pub(super) fn doc_cached_for_render(
    src: &str,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    need_meta: bool,
) -> (Doc, Meta) {
    let (doc, meta, _) =
        cached_in(&CACHE, src, super::parser::parse_doc_with_refs, false, dialect, transform, need_meta);
    (doc, meta)
}

/// [`doc_cached`] for a source still arriving.
#[cfg(test)]
pub(super) fn stream_cached(src: &str) -> Doc { stream_cached_with_meta(src, Dialect::default()).0 }

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn stream_cached_with_meta(src: &str, dialect: Dialect) -> (Doc, Meta) {
    let (doc, meta, _) = stream_cached_with_chunks(src, dialect);
    (doc, meta)
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn stream_cached_with_chunks(src: &str, dialect: Dialect) -> (Doc, Meta, Chunks) {
    stream_cached_with_transform(src, dialect, None)
}

pub(super) fn stream_cached_with_transform(src: &str, dialect: Dialect, transform: Option<&InputTransform>) -> (Doc, Meta, Chunks) {
    cached_in(&STREAMS, src, super::stream::parse_streaming_with_refs, true, dialect, transform, true)
}

fn cached_in(
    tls: &'static rune_core::tls::LocalKey<RefCell<Cache>>,
    src: &str,
    parse: fn(&str, Dialect) -> (ParsedDoc, bool, Option<usize>),
    streaming: bool,
    dialect: Dialect,
    transform: Option<&InputTransform>,
    need_meta: bool,
) -> (Doc, Meta, Chunks) {
    let transform_id = transform.map(InputTransform::id);
    let mut candidates = Candidates::new();
    let mut prefix_hasher: Option<(usize, FxStreamHasher)> = None;
    let mut extend: Option<(Parsed, ExtendPlan, Option<code_tail::OpenCodeTail>)> = None;
    let hit = tls.with_borrow_mut(|c| {
        if src.len() <= c.max_len {
            let lookup = c.lookup_key(src, dialect, transform_id);
            let lookup_ref: &dyn CacheLookup = &lookup;
            let hit = c.docs.get(lookup_ref).map(|p| {
                if need_meta && p.meta.len() != p.doc.0.len() {
                    Err(p.clone())
                } else {
                    Ok((p.doc.clone(), p.meta.clone(), p.chunks.clone()))
                }
            });
            match hit {
                Some(Ok(out)) => return Some(out),
                Some(Err(mut parsed)) => {
                    parsed.ensure_meta();
                    if let Some(existing_key) = c.docs.get_key(lookup_ref).cloned() {
                        let new_bytes = bytes::parsed_heap_bytes(&existing_key, &parsed);
                        if c.docs.insert(existing_key, parsed.clone(), new_bytes) {
                            c.trim_recent();
                        }
                    }
                    return Some((parsed.doc, parsed.meta, parsed.chunks));
                }
                None => {}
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
        rune_core::sort::small_sort_unstable_by(&mut order[..order_len], |&a, &b| {
            c.recent[a].key.src.len() > c.recent[b].key.src.len()
        });
        for &idx in &order[..order_len] {
            let entry = &c.recent[idx];
            if starts_with_counted(src, &entry.key.src) {
                if prefix_hasher.is_none() {
                    prefix_hasher = Some((entry.key.src.len(), entry.src_hasher));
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
            let tail_ref = if allow_table_tail { c.code_tails.peek(last) } else { None };
            let Some(plan) = plan_extend(base, last.src.len(), src, allow_deep_tail, allow_table_tail, has_transform, tail_ref) else { continue };
            let (owned, used) = (base.clone(), c.docs.used_now(last));
            let taken_tail = matches!(plan, ExtendPlan::CodeTail { .. }).then(|| c.code_tails.clone_or_take(last, used)).flatten();
            // Drop the superseded prefix *before* extending when nothing drew it this commit, so every
            // `Rc<Vec<_>>` inside `owned` drops to strong count 1 and truncates/extends in place with
            // zero cloning of settled prefix blocks.
            if c.drop_unused(last) { *slot = CandidateSlot::Removed; }
            extend = Some((owned, plan, taken_tail));
            break;
        }
        None
    });
    if let Some(hit) = hit { return hit; }
    // Run any user-supplied transform and parsing outside the TLS `RefCell` borrow so re-entrant
    // cache reads inside a transform closure cannot panic on double-borrow.
    let allow_code_tail = transform.is_none();
    let (parsed, next_code_tail) = extend
        .and_then(|(mut owned, plan, taken_tail)| {
            owned.ensure_meta();
            if let ExtendPlan::CodeTail { base_len, line_state, eof_scan } = plan {
                return code_tail::extend_code_tail_owned(owned, base_len, taken_tail?, line_state, eof_scan, src).map(|(p, t)| (p, Some(t)));
            }
            let p = match plan {
                ExtendPlan::CodeTail { .. } => unreachable!(),
                ExtendPlan::DeepTail { base_len, cut_start, min_cols, cut_fallback } => {
                    if transform.is_some_and(|t| !t.is_identity(&src[cut_start..])) {
                        let (cut_idx, cut, eof_scan) = cut_fallback?;
                        extend_owned(
                            owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform, false,
                        )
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
                    extend_owned(
                        owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform, false,
                    )
                }
            }?;
            let t = code_tail::detect_code_tail(src, &p, allow_code_tail);
            Some((p, t))
        })
        .unwrap_or_else(|| {
            let p = parse_full(src, parse, streaming, dialect, transform, need_meta);
            let t = code_tail::detect_code_tail(src, &p, allow_code_tail);
            (p, t)
        });
    tls.with_borrow_mut(|c| {
        // A stream's earlier strings are dead once it grows, unless something drew one this
        // commit; skip entries already dropped above to avoid redundant lookups.
        for slot in &candidates.slots[..candidates.len] {
            if let CandidateSlot::Pending(last) = slot { c.drop_unused(last); }
        }
        let src_hasher = match prefix_hasher {
            Some((prefix_len, mut h)) => { write_src_bytes(&mut h, &src.as_bytes()[prefix_len..]); h }
            None => { let mut h = FxStreamHasher::new(); write_src_bytes(&mut h, src.as_bytes()); h }
        };
        let hash = finish_key_hash(&src_hasher, dialect, transform_id);
        let key = CacheKey::new(copy_src_rc(src), dialect, transform_id, hash);
        let bytes = bytes::parsed_heap_bytes(&key, &parsed);
        let key_len = key.src.len();
        let evicted = c.docs.insert(key.clone(), parsed.clone(), bytes);
        if evicted {
            let docs = &c.docs;
            c.recent.retain(|e| docs.peek(&e.key as &dyn CacheLookup).is_some());
            c.code_tails.retain(|k| docs.peek(k as &dyn CacheLookup).is_some(), false);
        }
        if !evicted || c.docs.peek(&key as &dyn CacheLookup).is_some() {
            c.max_len = c.max_len.max(key_len);
            if let Some(tail) = next_code_tail { c.code_tails.remember(key.clone(), tail); }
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
    need_meta: bool,
) -> Parsed {
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0 + 1, p.get().1)));
    let ((mut blocks, mut sources, mut tasks, mut cuts, mut starts, mut maps), has_ref_def, edited, patch_start) =
        super::transform::parse_slice(src, 0, dialect, parse, transform, false)
            .unwrap_or_else(|| { let (doc, refs, patch_start) = parse(src, dialect); (doc, refs, false, patch_start) });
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
    let (meta, meta_bytes) = if need_meta || streaming { build_meta(&blocks, &maps) } else { (Vec::new(), 0) };
    let ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    let mut chunks = super::render::ChunkIndex::default();
    if streaming { chunks.sync(0, &blocks, &meta, &sources, &tasks, &maps); }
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
        cuts: Rc::new(cuts), meta: Rc::new(meta), chunks: Rc::new(chunks), ast_bytes, meta_bytes,
        has_ref_def, edited, eof_scan, last_nl, eof_deep_tail, table_tail,
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
