//! Parsed documents kept across commits, and growing a stream's parse from its last block.

use std::collections::VecDeque;

use super::*;

/// Estimated bytes of parsed documents kept beyond those on screen (see [`budget`]).
const CACHE_BYTES: usize = 16 << 20;

pub(super) type Doc = (Rc<Vec<Block>>, Rc<[Source]>, Rc<[Option<(TaskState, usize)>]>, Rc<[usize]>, Rc<[BlockMap]>);

pub(super) type Meta = Rc<[Rc<super::memo::PreBlock>]>;

#[derive(Clone)]
pub(super) struct Parsed {
    pub(super) doc: Doc,
    pub(super) cuts: Rc<[Cut]>,
    pub(super) meta: Meta,
    /// When `src` ended inside an active [`BlockMap::DeepTail`] at EOF, holds
    /// `(cut_start, min_indent_cols)` so streamed tokens that continue that deep tail update only
    /// the trailing `DeepTail` block without re-parsing the whole prefix.
    pub(super) eof_deep_tail: Option<(usize, usize)>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct CacheKey {
    pub(super) src: Rc<str>,
    pub(super) autolink: bool,
    pub(super) hard_breaks: bool,
}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_key().hash(state);
    }
}

pub(super) trait CacheLookup {
    fn as_key(&self) -> (&str, bool, bool);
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
    fn as_key(&self) -> (&str, bool, bool) {
        (&self.src, self.autolink, self.hard_breaks)
    }
}

impl CacheLookup for (&str, bool, bool) {
    fn as_key(&self) -> (&str, bool, bool) {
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
}

impl Cache {
    fn new(bytes: usize) -> Self {
        rune::register_thread_rest_hook(rest_caches);
        Cache { docs: Budget::new(bytes), recent: VecDeque::new() }
    }

    #[cfg(test)]
    pub(super) fn peek(&self, src: &str, autolink: bool, hard_breaks: bool) -> Option<&Parsed> {
        self.docs.peek(&(src, autolink, hard_breaks) as &dyn CacheLookup)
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
fn replace_eof_deep_tail_meta(base_meta: &Meta, blocks: &[Block], maps: &[BlockMap]) -> Option<Meta> {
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
    Some(base_meta[..last].iter().cloned().chain(std::iter::once(cur)).collect())
}

fn extend_eof_deep_tail(base: &Parsed, base_len: usize, src: &str) -> Option<Parsed> {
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
    let (nb, nm) = super::parser::build_deep_tail(src, cut_start..src.len());
    let mut new_blocks = (*base.doc.0).clone();
    let mut new_maps = base.doc.4.to_vec();
    if !replace_eof_deep_tail(&mut new_blocks, &mut new_maps, nb, nm) {
        return None;
    }
    let meta = replace_eof_deep_tail_meta(&base.meta, &new_blocks, &new_maps)
        .unwrap_or_else(|| new_blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, new_maps.get(i))).collect());
    Some(Parsed {
        doc: (Rc::new(new_blocks), base.doc.1.clone(), base.doc.2.clone(), base.doc.3.clone(), new_maps.into()),
        cuts: base.cuts.clone(),
        meta,
        eof_deep_tail: Some((cut_start, min_cols)),
    })
}

/// [`parse`] memoised by source on this thread. Every document the last two commits drew stays
/// cached however many there are; past a memory budget the least recently drawn of the rest go.
pub fn parse_cached(src: &str) -> Rc<Vec<Block>> {
    doc_cached(src).0
}

pub(super) fn doc_cached(src: &str) -> Doc {
    doc_cached_with_meta(src, true, false).0
}

pub(super) fn doc_cached_with_meta(src: &str, autolink: bool, hard_breaks: bool) -> (Doc, Meta) {
    CACHE.with_borrow_mut(|c| cached(c, src, parse_doc_with, false, autolink, hard_breaks))
}

/// [`doc_cached`] for a source still arriving.
#[cfg(test)]
pub(super) fn stream_cached(src: &str) -> Doc {
    stream_cached_with_meta(src, true, false).0
}

pub(super) fn stream_cached_with_meta(src: &str, autolink: bool, hard_breaks: bool) -> (Doc, Meta) {
    STREAMS.with_borrow_mut(|c| cached(c, src, parse_streaming_with, true, autolink, hard_breaks))
}

fn try_extend(
    base: &Parsed,
    base_len: usize,
    src: &str,
    parse: fn(&str, bool, bool) -> ParsedDoc,
    streaming: bool,
    autolink: bool,
    hard_breaks: bool,
) -> Option<Parsed> {
    if streaming && let Some(extended) = extend_eof_deep_tail(base, base_len, src) {
        #[cfg(test)]
        REPARSED_BLOCKS.with(|n| n.set(n.get() + 1));
        return Some(extended);
    }
    extend(base, base_len, src, parse, autolink, hard_breaks)
}

fn cached(
    c: &mut Cache,
    src: &str,
    parse: fn(&str, bool, bool) -> ParsedDoc,
    streaming: bool,
    autolink: bool,
    hard_breaks: bool,
) -> (Doc, Meta) {
    if let Some(hit) = c.docs.get(&(src, autolink, hard_breaks) as &dyn CacheLookup) {
        return (hit.doc.clone(), hit.meta.clone());
    }
    // The longest recent prefix `src` grows, trying shorter ones in turn if the longest was
    // evicted from the budget: two views streaming at once each keep their own prefix.
    let mut candidates: Vec<CacheKey> = c.recent.iter()
        .filter(|k| k.autolink == autolink && k.hard_breaks == hard_breaks && src.len() > k.src.len() && src.starts_with(&*k.src))
        .cloned()
        .collect();
    candidates.sort_unstable_by(|a, b| b.src.len().cmp(&a.src.len()));
    let mut parsed = None;
    for last in &candidates {
        if let Some(base) = c.docs.peek(last)
            && let Some(extended) = try_extend(base, last.src.len(), src, parse, streaming, autolink, hard_breaks)
        {
            parsed = Some(extended);
            break;
        }
    }
    let parsed = parsed.unwrap_or_else(|| {
        #[cfg(test)]
        PARSES.with(|p| p.set((p.get().0 + 1, p.get().1)));
        let (blocks, sources, tasks, cuts, starts, maps) = parse(src, autolink, hard_breaks);
        #[cfg(test)]
        REPARSED_BLOCKS.with(|n| n.set(n.get() + blocks.len()));
        let meta: Meta = blocks.iter().enumerate().map(|(i, b)| super::memo::precompute_block(b, maps.get(i))).collect();
        let eof_deep_tail = detect_eof_deep_tail(src, &blocks, &maps);
        Parsed { doc: (Rc::new(blocks), sources.into(), tasks.into(), starts.into(), maps.into()), cuts: cuts.into(), meta, eof_deep_tail }
    });
    // A stream's earlier strings are dead once it grows, unless something drew one this
    // commit; left in, a long stream would fill the budget with its prefixes.
    for last in &candidates {
        if !c.docs.used_now(last) {
            c.docs.remove(last);
            c.recent.retain(|k| k != last);
        }
    }
    let key = CacheKey { src: src.into(), autolink, hard_breaks };
    // Parsed text is about as long as its source, plus each block's bookkeeping and nested digests.
    let meta_bytes: usize = parsed.meta.iter().map(|p| p.heap_bytes()).sum();
    let bytes = 2 * src.len() + 64 * parsed.cuts.len() + meta_bytes + 128;
    c.docs.insert(key.clone(), parsed.clone(), bytes);
    c.remember(key);
    (parsed.doc, parsed.meta)
}

/// The parse of `src`, which extends the `base_len` bytes `base` parsed, reusing every
/// top-level block before `base`'s last: appended text can change only the last block or add
/// blocks after it. Whether a line starts a block can depend on the rest of that line (`|`
/// ending a table that `| 1 |` would continue), so the reparse starts at the last block that
/// starts on a finished line. A reference definition (`[x]: url`) can change links anywhere,
/// so a source that may hold one parses whole. A stream's parse may have left its last lines
/// out, so a cut is only ever at or before `base_len`.
fn extend(
    base: &Parsed,
    base_len: usize,
    src: &str,
    parse: fn(&str, bool, bool) -> ParsedDoc,
    autolink: bool,
    hard_breaks: bool,
) -> Option<Parsed> {
    let i = base.cuts.iter().rposition(|c| c.at <= base_len && src[c.at..base_len].contains('\n'))?;
    let cut = base.cuts[i];
    if cut.at == 0 || cut.blocks >= base.doc.0.len() || src.contains("]:") {
        return None;
    }
    #[cfg(test)]
    PARSES.with(|p| p.set((p.get().0, p.get().1 + 1)));
    let tail_src = &src[cut.at..];
    let (tail, sources, tasks, cuts, starts, maps) = parse(tail_src, autolink, hard_breaks);
    #[cfg(test)]
    REPARSED_BLOCKS.with(|n| n.set(n.get() + tail.len()));
    let shifted_maps: Vec<BlockMap> = maps.into_iter().map(|m| m.shift_src(cut.at)).collect();
    let tail_meta: Vec<Rc<super::memo::PreBlock>> = tail.iter().enumerate().map(|(k, b)| super::memo::precompute_block(b, shifted_maps.get(k))).collect();
    let mut blocks = base.doc.0[..cut.blocks].to_vec();
    blocks.extend(tail);
    let meta: Meta = base.meta[..cut.blocks].iter().cloned().chain(tail_meta).collect();
    let sources: Rc<[Source]> = base.doc.1[..cut.sources].iter().cloned().chain(sources).collect();
    let tasks = base.doc.2[..cut.tasks].iter().copied()
        .chain(tasks.into_iter().map(|t| t.map(|(checked, at)| (checked, at + cut.at)))).collect();
    let starts = base.doc.3[..cut.blocks].iter().copied().chain(starts.into_iter().map(|at| at + cut.at)).collect();
    let maps: Rc<[BlockMap]> = base.doc.4[..cut.blocks].iter().cloned().chain(shifted_maps).collect();
    let cuts = base.cuts[..i]
        .iter()
        .copied()
        .chain(cuts.into_iter().map(|c| Cut {
            at: c.at + cut.at,
            blocks: c.blocks + cut.blocks,
            sources: c.sources + cut.sources,
            tasks: c.tasks + cut.tasks,
        }))
        .collect();
    let eof_deep_tail = detect_eof_deep_tail(src, &blocks, &maps);
    Some(Parsed { doc: (Rc::new(blocks), sources, tasks, starts, maps), cuts, meta, eof_deep_tail })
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
            let (ap, _) = stream_cached_with_meta(&a[..ea], true, false);
            let (bp, _) = stream_cached_with_meta(&b[..eb], true, false);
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
            stream_cached_with_meta(&format!("document {i}\n\n- item"), true, false);
        }
        STREAMS.with_borrow(|c| {
            assert_eq!(c.recent.len(), 4);
            assert_eq!(&*c.recent[0].src, "document 6\n\n- item");
            assert_eq!(&*c.recent[3].src, "document 3\n\n- item");
        });
    }
}
