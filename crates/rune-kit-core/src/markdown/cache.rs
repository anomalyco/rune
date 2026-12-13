//! Parsed documents kept across commits, and growing a stream's parse from its last block.

use std::collections::VecDeque;
use std::collections::hash_map::{DefaultHasher, RandomState};
use std::hash::BuildHasher;

use super::*;

mod bytes;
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

use deep_tail::detect_eof_deep_tail;
use extend::{ExtendPlan, extend_eof_deep_tail_owned, extend_owned, plan_extend};
#[cfg(test)]
use key::HASHED_SRC_BYTES;
pub(super) use key::copy_src_string;
use key::{
    CacheKey, CacheLookup, CandidateSlot, Candidates, LookupKey, RECENT, RecentEntry, copy_src_rc,
    finish_key_hash, prefix_spot_match, starts_with_counted, write_src_bytes,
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

impl Parsed {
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
    /// Upper bound on byte length of any key currently in `docs` so strictly longer stream appends
    /// skip hashing `src` for a guaranteed exact-lookup miss.
    pub(super) max_len: usize,
    /// Per-cache randomized seed for precomputed `CacheKey::hash` and incremental stream hashes.
    hash_builder: RandomState,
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
        while self.recent.len() >= RECENT {
            self.recent.pop_back();
        }
        self.recent.push_front(entry);
    }

    fn drop_unused(&mut self, key: &CacheKey) -> bool {
        if self.docs.used_now(key) { return false; }
        self.docs.remove(key);
        self.recent.retain(|e| e.key != *key);
        true
    }

    fn trim_recent(&mut self) {
        let docs = &self.docs;
        self.recent.retain(|e| docs.peek(&e.key as &dyn CacheLookup).is_some());
        if self.recent.is_empty() {
            if self.recent.capacity() > 0 {
                self.recent.shrink_to_fit();
            }
        } else if self.recent.capacity() > RECENT {
            self.recent.shrink_to(RECENT);
        }
        self.max_len = self.docs.keys().map(|k| k.src.len()).max().unwrap_or(0);
    }

    fn rest(&mut self) {
        self.docs.rest();
        self.verified.rest();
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

/// [`parse`] memoised by source on this thread. Every document the last two commits drew stays
/// cached however many there are; past a memory budget the least recently drawn of the rest go.
pub fn parse_cached(src: &str) -> Rc<Vec<Block>> { doc_cached(src).0 }

/// [`parse_with`] memoised by `(src, dialect)` on this thread, sharing the parse cache with
/// [`Markdown`], [`find_with`], and [`Rendered::new_with`].
pub fn parse_cached_with(src: &str, dialect: Dialect) -> Rc<Vec<Block>> { doc_cached_with_meta(src, dialect).0.0 }

/// [`parse_with_transform`] memoised by `(src, dialect, transform)` on this thread, sharing the
/// parse cache with [`Markdown`], [`find_with_transform`], and [`Rendered::new_with_transform`].
pub fn parse_cached_with_transform(src: &str, dialect: Dialect, transform: &InputTransform) -> Rc<Vec<Block>> {
    doc_cached_with_transform(src, dialect, Some(transform)).0.0
}

pub(super) fn doc_cached(src: &str) -> Doc { doc_cached_with_meta(src, Dialect::default()).0 }

pub(super) fn doc_cached_with_meta(src: &str, dialect: Dialect) -> (Doc, Meta) { doc_cached_with_transform(src, dialect, None) }

pub(super) fn doc_cached_with_transform(src: &str, dialect: Dialect, transform: Option<&InputTransform>) -> (Doc, Meta) {
    let (doc, meta, _) = cached_in(&CACHE, src, super::parser::parse_doc_with_refs, false, dialect, transform);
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
    cached_in(&STREAMS, src, super::stream::parse_streaming_with_refs, true, dialect, transform)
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
            if starts_with_counted(src, &entry.key.src) {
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
            if c.drop_unused(last) { *slot = CandidateSlot::Removed; }
            extend = Some((owned, plan));
            break;
        }
        None
    });
    if let Some(hit) = hit { return hit; }
    // Run any user-supplied transform and parsing outside the TLS `RefCell` borrow so re-entrant
    // cache reads inside a transform closure cannot panic on double-borrow.
    let parsed = extend
        .and_then(|(owned, plan)| match plan {
            ExtendPlan::DeepTail { base_len, cut_start, min_cols, cut_fallback } => {
                if transform.is_some_and(|t| !t.is_identity(&src[cut_start..])) {
                    let (cut_idx, cut, eof_scan) = cut_fallback?;
                    extend_owned(owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform, false)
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
                extend_owned(owned, base_len, cut_idx, cut, eof_scan, src, parse, streaming, dialect, transform, false)
            }
        })
        .unwrap_or_else(|| parse_full(src, parse, streaming, dialect, transform));
    tls.with_borrow_mut(|c| {
        // A stream's earlier strings are dead once it grows, unless something drew one this
        // commit; skip entries already dropped above to avoid redundant lookups.
        for slot in &candidates.slots[..candidates.len] {
            if let CandidateSlot::Pending(last) = slot { c.drop_unused(last); }
        }
        let src_hasher = match prefix_hasher {
            Some((prefix_len, mut h)) => { write_src_bytes(&mut h, &src.as_bytes()[prefix_len..]); h }
            None => { let mut h = c.hash_builder.build_hasher(); write_src_bytes(&mut h, src.as_bytes()); h }
        };
        let hash = finish_key_hash(src_hasher.clone(), dialect, transform_id);
        let key = CacheKey::new(copy_src_rc(src), dialect, transform_id, hash);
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
    let meta: Vec<Rc<super::memo::PreBlock>> =
        blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, maps.get(i))).collect();
    let ast_bytes = bytes::doc_ast_bytes(&blocks, &maps, &sources);
    let meta_bytes: usize = meta.iter().map(|p| p.heap_bytes()).sum();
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
mod tests {
    use super::*;

    fn parses() -> (usize, usize) { PARSES.with(Cell::get) }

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

        // Verify CACHE_BYTES (4 MiB) and STREAM_BYTES (1 MiB) budgets are tightened and enforced.
        assert_eq!(CACHE_BYTES, 4 << 20);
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

    #[test]
    fn markdown_trim_unused_sweeps_stale_docs_and_keeps_live_window_entries() {
        let mut rt_a = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        let mut rt_b = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        // Seed Window B on its own live commit, plus a stale document from an earlier commit on Window A.
        rt_a.invalidate();
        rt_a.frame(0.01);
        let stale_doc = "stale markdown trim_unused probe **old**";
        doc_cached(stale_doc);
        rt_b.invalidate();
        rt_b.frame(0.01);
        let live_b_doc = "window b markdown trim_unused probe **live**";
        doc_cached(live_b_doc);

        // Advance Window A past STALE_COMMITS while Window B remains on its live commit.
        for _ in 0..=1025 {
            rt_a.invalidate();
            rt_a.frame(0.01);
        }
        let fresh_doc = "fresh markdown trim_unused probe **new**";
        doc_cached(fresh_doc);

        trim_unused();
        CACHE.with_borrow(|c| {
            assert!(c.peek(stale_doc, Dialect::default()).is_none(), "stale doc must be evicted by trim_unused");
            assert!(c.peek(live_b_doc, Dialect::default()).is_some(), "live Window B doc must stay warm on trim_unused");
            assert!(c.peek(fresh_doc, Dialect::default()).is_some(), "fresh doc must stay warm on trim_unused");
        });
    }

    #[test]
    fn cache_recent_ring_trims_oversized_capacity_on_trim_and_rest() {
        let mut rt = rune::Runtime::new((), |_: &(), _: &mut rune::Cx<()>| rune::el(), (10.0, 10.0), rune::Env::default());
        rt.invalidate();
        rt.frame(0.01);

        let mut cache = Cache::new(64 * 1024);
        let dialect = Dialect::default();
        for i in 0..8 {
            let s = format!("recent ring probe {i}");
            let parsed = parse_full(&s, super::parser::parse_doc_with_refs, false, dialect, None);
            let mut h = cache.hash_builder.build_hasher();
            write_src_bytes(&mut h, s.as_bytes());
            let hash = finish_key_hash(h.clone(), dialect, None);
            let key = CacheKey::new(copy_src_rc(&s), dialect, None, hash);
            let b = bytes::parsed_heap_bytes(&key, &parsed);
            cache.docs.insert(key.clone(), parsed, b);
            cache.remember(RecentEntry { key, src_hasher: h });
        }
        assert_eq!(cache.recent.len(), RECENT);

        cache.recent.reserve(64);
        let cap_before = cache.recent.capacity();
        cache.trim_unused();
        assert_eq!(cache.recent.len(), RECENT, "live entries must stay in recent ring");
        assert!(cache.recent.capacity() < cap_before, "trim_unused must shrink oversized recent ring");

        // Advance commit past live entries and rest: empty ring shrinks to 0 capacity.
        rt.invalidate();
        rt.frame(0.01);
        cache.rest();
        assert!(cache.recent.is_empty());
        assert_eq!(cache.recent.capacity(), 0);
        assert_eq!(cache.max_len, 0);
    }
}
