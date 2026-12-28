//! Memoising settled Markdown subtrees (`blocks_with_dirs`, list item bodies, code cards, and
//! table rows) across streaming commits so appending to the open trailing block rebuilds and lays
//! out only what is still arriving.
//!
//! Each parsed block, list item and table row carries a pre-computed 128-bit content digest
//! (`PreBlock` / `PreItem` / `PreRow`), seeded per process by [`PairHasher`] and carried across
//! [`super::cache`]'s `extend` (and invalidated along the trailing spine on `extend_eof_deep_tail`),
//! so settled blocks do not re-hash their text on later tokens.

use std::hash::{Hash, Hasher};

pub(super) use rune::memo::PairHasher;

use super::parser::{BlockMap, QuoteMeta, SpanMap};
use super::*;

mod base;
mod hash_walk;

#[cfg(test)]
pub(super) use base::{block_builds, reset_block_builds};
pub(super) use base::{note_block_build, note_block_builds, with_renderer};

pub(super) struct HashFmt<'a, H>(pub(super) &'a mut H);

impl<H: Hasher> std::fmt::Write for HashFmt<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result { self.0.write(s.as_bytes()); Ok(()) }
}

pub(super) const HAS_CODE: u8 = 1 << 0;
pub(super) const HAS_MERMAID: u8 = 1 << 1;
pub(super) const HAS_IMAGE: u8 = 1 << 2;
pub(super) const HAS_QUOTE: u8 = 1 << 3;
pub(super) const HAS_OPEN_TABLE: u8 = 1 << 4;
pub(super) const HAS_INLINE_CODE: u8 = 1 << 5;
/// Inline math: like display math, its block builds every time, asking the math cache.
pub(super) const HAS_MATH: u8 = 1 << 6;
pub(super) const HAS_DIFF: u8 = 1 << 7;

const DIR_MASK: u8 = 0b11;
const EXT_HAS_TABLE: u8 = 1 << 2;

#[inline]
fn pack_dir_meta(dir: Option<rune::Direction>, has_table: bool) -> u8 {
    let d = match dir {
        None => 0,
        Some(rune::Direction::Ltr) => 1,
        Some(rune::Direction::Rtl) => 2,
        Some(rune::Direction::Auto) => 3,
    };
    d | if has_table { EXT_HAS_TABLE } else { 0 }
}

const COUNT_OVERFLOW: u16 = u16::MAX;

#[inline]
fn pack_counts(src_n: u32, diff_n: u32, task_n: u32) -> ((u16, u16, u16), Option<Box<(u32, u32, u32)>>) {
    let limit = u32::from(COUNT_OVERFLOW);
    if src_n < limit && diff_n < limit && task_n < limit {
        ((src_n as u16, diff_n as u16, task_n as u16), None)
    } else {
        (
            (src_n.min(limit) as u16, diff_n.min(limit) as u16, task_n.min(limit) as u16),
            Some(Box::new((src_n, diff_n, task_n))),
        )
    }
}

#[derive(Clone)]
pub(super) struct PreRow {
    pub(super) digest: (u64, u64),
    pub(super) flags: u8,
    pub(super) links: Box<[Rc<str>]>,
}

#[derive(Clone)]
pub(super) struct PreTable {
    pub(super) head: PreRow,
    pub(super) rows: Vec<PreRow>,
    /// Rolling 64-bit prefix hash over `rows[0..=i].digest` (`prefix_hashes.len() == rows.len()`),
    /// maintained incrementally in `O(delta)` by [`extend_table_meta`] so windowed table mirroring
    /// and streaming column-width measurement verify settled prefixes in `O(1)`.
    pub(super) prefix_hashes: Vec<u64>,
}

impl PreTable {
    /// Returns the exact rolling hash of `rows[0..len]` (`Some(0)` for `len == 0`, `None` if
    /// `len > self.rows.len()`).
    #[inline]
    pub(super) fn prefix_hash(&self, len: usize) -> Option<u64> {
        if len == 0 {
            Some(0)
        } else {
            self.prefix_hashes.get(len - 1).copied()
        }
    }
}

#[inline]
fn next_prefix_hash(prev: u64, row_digest: (u64, u64)) -> u64 {
    let mut h = PairHasher::new();
    (prev, row_digest).hash(&mut h);
    h.finish()
}

#[derive(Clone)]
struct PreItemCold {
    links: Box<[Rc<str>]>,
    overflow_counts: Option<Box<(u32, u32, u32)>>,
}

impl PreItemCold {
    #[inline]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        size_of::<Self>()
            + self.overflow_counts.as_ref().map_or(0, |_| size_of::<(u32, u32, u32)>())
            + self.links.len() * size_of::<Rc<str>>()
    }
}

#[derive(Clone)]
pub(super) struct PreItem {
    pub(super) digest: (u64, u64),
    pub(super) inner: Box<[Rc<PreBlock>]>,
    cold: Option<Box<PreItemCold>>,
    src_n: u16,
    diff_n: u16,
    task_n: u16,
    pub(super) flags: u8,
    /// Bits `0..2`: `Option<rune::Direction>` (`0` = None, `1` = Ltr, `2` = Rtl, `3` = Auto); bit `2`: `EXT_HAS_TABLE`.
    dir_meta: u8,
}

/// Container payload for [`PreBlock`]. `*WithTable` variants encode whether any descendant is a
/// table in the existing enum discriminant so `PreBlock` stays `<= 32` bytes and keeps its
/// direct `dir` field (read by `table/plan.rs`).
enum PreBlockExtra {
    None,
    Quote(Box<[Rc<PreBlock>]>),
    QuoteWithTable(Box<[Rc<PreBlock>]>),
    List(Box<[PreItem]>),
    ListWithTable(Box<[PreItem]>),
    Table(Box<PreTable>),
}

struct PreBlockCold {
    links: Box<[Rc<str>]>,
    extra: PreBlockExtra,
    overflow_counts: Option<Box<(u32, u32, u32)>>,
}

impl PreBlockCold {
    #[inline]
    fn overflow_bytes(&self) -> usize {
        self.overflow_counts.as_ref().map_or(0, |_| std::mem::size_of::<(u32, u32, u32)>())
    }
}

pub(super) struct PreBlock {
    pub(super) digest: (u64, u64),
    cold: Option<Box<PreBlockCold>>,
    src_n: u16,
    diff_n: u16,
    task_n: u16,
    pub(super) flags: u8,
    pub(super) dir: Option<rune::Direction>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<PreBlock>() <= 32);
    assert!(std::mem::size_of::<PreItem>() <= 48);
};

impl PreRow {
    fn heap_bytes(&self) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        self.links.iter().map(|u| std::mem::size_of::<Rc<str>>() + RC_HEADER + u.len()).sum()
    }
}

impl PreItem {
    pub(super) fn new(
        digest: (u64, u64),
        flags: u8,
        dir: Option<rune::Direction>,
        has_table: bool,
        links: Box<[Rc<str>]>,
        (src_n, diff_n, task_n): (u32, u32, u32),
        inner: Box<[Rc<PreBlock>]>,
    ) -> Self {
        let ((src_n, diff_n, task_n), overflow_counts) = pack_counts(src_n, diff_n, task_n);
        let cold = if links.is_empty() && overflow_counts.is_none() {
            None
        } else {
            Some(Box::new(PreItemCold { links, overflow_counts }))
        };
        Self { digest, inner, cold, src_n, diff_n, task_n, flags, dir_meta: pack_dir_meta(dir, has_table) }
    }

    #[inline]
    pub(super) fn dir(&self) -> Option<rune::Direction> {
        match self.dir_meta & DIR_MASK {
            0 => None,
            1 => Some(rune::Direction::Ltr),
            2 => Some(rune::Direction::Rtl),
            3 => Some(rune::Direction::Auto),
            _ => unreachable!(),
        }
    }

    #[inline]
    pub(super) fn has_table(&self) -> bool {
        self.dir_meta & EXT_HAS_TABLE != 0
    }

    #[inline]
    pub(super) fn links(&self) -> &[Rc<str>] {
        self.cold.as_deref().map_or(&[], |c| &c.links)
    }

    #[inline]
    pub(super) fn src_n(&self) -> u32 {
        if self.src_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.0)
        } else {
            u32::from(self.src_n)
        }
    }

    #[inline]
    pub(super) fn diff_n(&self) -> u32 {
        if self.diff_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.1)
        } else {
            u32::from(self.diff_n)
        }
    }

    #[inline]
    pub(super) fn task_n(&self) -> u32 {
        if self.task_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.2)
        } else {
            u32::from(self.task_n)
        }
    }

    #[inline]
    fn cold_heap_bytes(&self) -> usize {
        self.cold.as_deref().map_or(0, PreItemCold::heap_bytes)
    }
}

impl PreBlock {
    fn new(
        digest: (u64, u64),
        flags: u8,
        dir: Option<rune::Direction>,
        links: Box<[Rc<str>]>,
        (src_n, diff_n, task_n): (u32, u32, u32),
        extra: PreBlockExtra,
    ) -> Self {
        let ((src_n, diff_n, task_n), overflow_counts) = pack_counts(src_n, diff_n, task_n);
        let extra = match extra {
            PreBlockExtra::Quote(inner) | PreBlockExtra::QuoteWithTable(inner) if inner.is_empty() => PreBlockExtra::None,
            PreBlockExtra::List(items) | PreBlockExtra::ListWithTable(items) if items.is_empty() => PreBlockExtra::None,
            other => other,
        };
        let cold = if links.is_empty() && matches!(extra, PreBlockExtra::None) && overflow_counts.is_none() {
            None
        } else {
            Some(Box::new(PreBlockCold { links, extra, overflow_counts }))
        };
        Self { digest, cold, src_n, diff_n, task_n, flags, dir }
    }

    #[inline]
    pub(super) fn links(&self) -> &[Rc<str>] {
        self.cold.as_deref().map_or(&[], |c| &c.links)
    }

    #[inline]
    pub(super) fn items(&self) -> &[PreItem] {
        match self.cold.as_deref().map(|c| &c.extra) {
            Some(PreBlockExtra::List(items) | PreBlockExtra::ListWithTable(items)) => items,
            _ => &[],
        }
    }

    #[inline]
    pub(super) fn inner(&self) -> &[Rc<PreBlock>] {
        match self.cold.as_deref().map(|c| &c.extra) {
            Some(PreBlockExtra::Quote(inner) | PreBlockExtra::QuoteWithTable(inner)) => inner,
            _ => &[],
        }
    }

    #[inline]
    pub(super) fn table(&self) -> Option<&PreTable> {
        match self.cold.as_deref().map(|c| &c.extra) {
            Some(PreBlockExtra::Table(t)) => Some(t),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn has_table(&self) -> bool {
        matches!(
            self.cold.as_deref().map(|c| &c.extra),
            Some(PreBlockExtra::Table(_) | PreBlockExtra::QuoteWithTable(_) | PreBlockExtra::ListWithTable(_))
        )
    }

    #[inline]
    pub(super) fn src_n(&self) -> u32 {
        if self.src_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.0)
        } else {
            u32::from(self.src_n)
        }
    }

    #[inline]
    pub(super) fn diff_n(&self) -> u32 {
        if self.diff_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.1)
        } else {
            u32::from(self.diff_n)
        }
    }

    #[inline]
    pub(super) fn task_n(&self) -> u32 {
        if self.task_n == COUNT_OVERFLOW {
            self.cold
                .as_deref()
                .and_then(|c| c.overflow_counts.as_deref())
                .map_or(u32::from(COUNT_OVERFLOW), |c| c.2)
        } else {
            u32::from(self.task_n)
        }
    }

    /// Heap bytes owned beneath this top-level block (cold metadata box, nested items, child
    /// blocks, table rows, and copied link URLs), counted iteratively (`O(1)` call stack); a plain
    /// top-level block with `cold: None` adds `0`.
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        const RC_HEADER: usize = 2 * size_of::<usize>();
        let Some(cold) = self.cold.as_deref() else { return 0 };
        if matches!(cold.extra, PreBlockExtra::None) {
            return size_of::<PreBlockCold>()
                + cold.overflow_bytes()
                + cold.links.len() * size_of::<Rc<str>>()
                + cold.links.iter().map(|u| RC_HEADER + u.len()).sum::<usize>();
        }
        let mut total = 0usize;
        let mut stack: Vec<(&Self, bool)> = vec![(self, false)];
        while let Some((pb, count_rc)) = stack.pop() {
            if count_rc {
                total += size_of::<Rc<Self>>() + RC_HEADER + size_of::<Self>();
            }
            let Some(cold) = pb.cold.as_deref() else { continue };
            total += size_of::<PreBlockCold>() + cold.overflow_bytes();
            let own_urls = matches!(cold.extra, PreBlockExtra::None);
            total += cold.links.len() * size_of::<Rc<str>>()
                + if own_urls { cold.links.iter().map(|u| RC_HEADER + u.len()).sum::<usize>() } else { 0 };
            match &cold.extra {
                PreBlockExtra::None => {}
                PreBlockExtra::List(items) | PreBlockExtra::ListWithTable(items) => {
                    for it in items {
                        total += size_of::<PreItem>() + it.cold_heap_bytes();
                        for c in &it.inner {
                            stack.push((c, true));
                        }
                    }
                }
                PreBlockExtra::Quote(inner) | PreBlockExtra::QuoteWithTable(inner) => {
                    for c in inner {
                        stack.push((c, true));
                    }
                }
                PreBlockExtra::Table(t) => {
                    total += size_of::<PreTable>()
                        + t.head.heap_bytes()
                        + t.rows.capacity() * size_of::<PreRow>()
                        + t.prefix_hashes.capacity() * size_of::<u64>()
                        + t.rows.iter().map(PreRow::heap_bytes).sum::<usize>();
                }
            }
        }
        total
    }
}

fn count_blocks(root: &Block, mut add: impl FnMut(&Block) -> usize) -> usize {
    let (mut n, mut stack) = (0usize, vec![root]);
    while let Some(b) = stack.pop() {
        n += add(b);
        match b {
            Block::List { items, .. } => stack.extend(items.iter().flatten()),
            Block::Quote(inner) => stack.extend(inner.iter()),
            _ => {}
        }
    }
    n
}

pub(super) fn source_count(root: &Block) -> usize { count_blocks(root, |b| usize::from(matches!(b, Block::Code(_) | Block::Mermaid(_)))) }
pub(super) fn diff_count(root: &Block) -> usize { count_blocks(root, |b| usize::from(matches!(b, Block::Diff(_)))) }
pub(super) fn has_table(root: &Block) -> bool { count_blocks(root, |b| usize::from(matches!(b, Block::Table(_)))) > 0 }
pub(super) fn task_count(root: &Block) -> usize { count_blocks(root, |b| match b { Block::List { items, .. } => items.len(), _ => 0 }) }

fn inline_images(map: Option<&BlockMap>) -> &[(u32, u32)] { match map { Some(BlockMap::Inline(m)) => &m.1, _ => &[] } }
fn quote_child_maps(map: Option<&BlockMap>) -> &[BlockMap] { match map { Some(BlockMap::Quote(m, _)) => m.as_slice(), _ => &[] } }
fn quote_meta(map: Option<&BlockMap>) -> &QuoteMeta { match map { Some(BlockMap::Quote(_, qm)) => qm, _ => &QuoteMeta::PLAIN } }
fn list_item_maps(map: Option<&BlockMap>) -> &[Vec<BlockMap>] { match map { Some(BlockMap::List(m)) => m.as_slice(), _ => &[] } }
fn table_cell_maps(map: Option<&BlockMap>) -> (&[SpanMap], &[Vec<SpanMap>]) {
    match map { Some(BlockMap::Table(t)) => (t.head.as_slice(), t.rows.as_slice()), _ => (&[], &[]) }
}

fn scan_inline(inl: &Inline, images: &[(u32, u32)], h: &mut PairHasher, flags: &mut u8, links: &mut Vec<Rc<str>>) {
    (0u8, inl).hash(h);
    if !images.is_empty() { (1u8, images).hash(h); }
    if inl.spans.iter().any(|s| matches!(s.2, Style::Code)) { *flags |= HAS_INLINE_CODE; }
    if inl.spans.iter().any(|s| matches!(s.2, Style::Math)) { *flags |= HAS_MATH; }
    for (_, _, url) in &inl.links { links.push(Rc::from(url.as_str())); }
}

pub(super) fn precompute_row(cells: &[Inline], maps: &[SpanMap]) -> PreRow {
    let mut h = PairHasher::new();
    cells.len().hash(&mut h);
    let (mut flags, mut links) = (0u8, Vec::new());
    for (j, c) in cells.iter().enumerate() {
        scan_inline(c, maps.get(j).map_or(&[][..], |m| &*m.1), &mut h, &mut flags, &mut links);
    }
    PreRow { digest: h.finish128(), flags, links: links.into_boxed_slice() }
}

/// Rebuilds a trailing table's [`PreBlock`] in place when uniquely owned, reusing `head` and
/// `settled_rows` [`PreRow`] digests and shrinking spare capacity once `shrink` is set.
pub(super) fn extend_table_meta(
    prev: Rc<PreBlock>,
    t: &Table,
    row_maps: &[Vec<SpanMap>],
    settled_rows: usize,
    shrink: bool,
) -> Option<Rc<PreBlock>> {
    let (head, mut rows, mut prefix_hashes) = match Rc::try_unwrap(prev) {
        Ok(pb) => {
            let PreBlockExtra::Table(pt) = pb.cold?.extra else { return None };
            let mut pt = *pt;
            if settled_rows > pt.rows.len() { return None; }
            pt.rows.truncate(settled_rows);
            pt.prefix_hashes.truncate(settled_rows);
            (pt.head, pt.rows, pt.prefix_hashes)
        }
        Err(shared) => {
            let pt = shared.table()?;
            if settled_rows > pt.rows.len() { return None; }
            let mut rows = Vec::with_capacity(t.rows.len());
            rows.extend_from_slice(&pt.rows[..settled_rows]);
            let mut prefix_hashes = Vec::with_capacity(t.rows.len());
            prefix_hashes.extend_from_slice(&pt.prefix_hashes[..settled_rows]);
            (pt.head.clone(), rows, prefix_hashes)
        }
    };
    let mut acc = prefix_hashes.last().copied().unwrap_or(0);
    for i in settled_rows..t.rows.len() {
        let pr = precompute_row(&t.rows[i], row_maps.get(i).map_or(&[][..], Vec::as_slice));
        acc = next_prefix_hash(acc, pr.digest);
        prefix_hashes.push(acc);
        rows.push(pr);
    }
    if shrink {
        rows.shrink_to_fit();
        prefix_hashes.shrink_to_fit();
    }
    Some(rebuild_table_meta_with_prefixes(t, head, rows, prefix_hashes))
}

pub(super) fn rebuild_table_meta(t: &Table, head: PreRow, rows: Vec<PreRow>) -> Rc<PreBlock> {
    let mut prefix_hashes = Vec::with_capacity(rows.len());
    let mut acc = 0u64;
    for pr in &rows {
        acc = next_prefix_hash(acc, pr.digest);
        prefix_hashes.push(acc);
    }
    rebuild_table_meta_with_prefixes(t, head, rows, prefix_hashes)
}

fn rebuild_table_meta_with_prefixes(
    t: &Table,
    head: PreRow,
    rows: Vec<PreRow>,
    prefix_hashes: Vec<u64>,
) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    let mut flags = if t.open { HAS_OPEN_TABLE } else { 0u8 };
    let mut links = Vec::new();
    (10u8, t.open, t.align.len(), t.head.len(), t.rows.len()).hash(&mut h);
    for a in &t.align { hash_align(*a, &mut h); }
    head.digest.hash(&mut h);
    flags |= head.flags;
    links.extend_from_slice(&head.links);
    for pr in &rows {
        pr.digest.hash(&mut h);
        flags |= pr.flags;
        links.extend_from_slice(&pr.links);
    }
    Rc::new(PreBlock::new(
        h.finish128(),
        flags,
        bidi::table_dir(t),
        links.into_boxed_slice(),
        (0, 0, 0),
        PreBlockExtra::Table(Box::new(PreTable { head, rows, prefix_hashes })),
    ))
}

struct FoldedBlocks {
    flags: u8,
    dir: Option<rune::Direction>,
    has_table: bool,
    links: Box<[Rc<str>]>,
    counts: (u32, u32, u32),
}

fn fold_pre_blocks(children: &[Rc<PreBlock>], h: &mut PairHasher, init_flags: u8) -> FoldedBlocks {
    let (mut flags, mut dir, mut has_table, mut links) = (init_flags, None, false, Vec::new());
    let (mut src_n, mut diff_n, mut task_n) = (0u32, 0u32, 0u32);
    for cp in children {
        cp.digest.hash(h);
        flags |= cp.flags;
        dir = dir.or(cp.dir);
        has_table |= cp.has_table();
        links.extend_from_slice(cp.links());
        src_n = src_n.saturating_add(cp.src_n());
        diff_n = diff_n.saturating_add(cp.diff_n());
        task_n = task_n.saturating_add(cp.task_n());
    }
    FoldedBlocks { flags, dir, has_table, links: links.into_boxed_slice(), counts: (src_n, diff_n, task_n) }
}

pub(super) fn rebuild_quote_meta(inner: Box<[Rc<PreBlock>]>, meta: &QuoteMeta) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (8u8, meta, inner.len()).hash(&mut h);
    let f = fold_pre_blocks(&inner, &mut h, HAS_QUOTE);
    let extra = if f.has_table { PreBlockExtra::QuoteWithTable(inner) } else { PreBlockExtra::Quote(inner) };
    Rc::new(PreBlock::new(h.finish128(), f.flags, f.dir, f.links, f.counts, extra))
}

pub(super) fn rebuild_item_meta(children: Box<[Rc<PreBlock>]>) -> PreItem {
    let mut ih = PairHasher::new();
    children.len().hash(&mut ih);
    let f = fold_pre_blocks(&children, &mut ih, 0u8);
    PreItem::new(ih.finish128(), f.flags, f.dir, f.has_table, f.links, f.counts, children)
}

pub(super) fn rebuild_list_meta(start: Option<u64>, items: Box<[PreItem]>) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (9u8, start, items.len()).hash(&mut h);
    let (mut flags, mut dir, mut has_table, mut links) = (0u8, None, false, Vec::new());
    let (mut src_n, mut diff_n, mut task_n) =
        (0u32, 0u32, u32::try_from(items.len()).unwrap_or(u32::MAX));
    for it in &items {
        it.digest.hash(&mut h);
        flags |= it.flags;
        dir = dir.or(it.dir());
        has_table |= it.has_table();
        links.extend_from_slice(it.links());
        src_n = src_n.saturating_add(it.src_n());
        diff_n = diff_n.saturating_add(it.diff_n());
        task_n = task_n.saturating_add(it.task_n());
    }
    let extra = if has_table { PreBlockExtra::ListWithTable(items) } else { PreBlockExtra::List(items) };
    Rc::new(PreBlock::new(
        h.finish128(),
        flags,
        dir,
        links.into_boxed_slice(),
        (src_n, diff_n, task_n),
        extra,
    ))
}

/// Precomputes `root_b`'s 128-bit digest tree iteratively (`O(1)` call stack at up to `511` nested
/// container levels).
pub(super) fn precompute_block(root_b: &Block, root_map: Option<&BlockMap>) -> Rc<PreBlock> {
    enum Step<'a> { Enter(&'a Block, Option<&'a BlockMap>), FinishQuote(usize, &'a QuoteMeta), FinishItem(usize), FinishList(Option<u64>, usize) }
    let (mut vals, mut items_stack, mut stack) = (Vec::new(), Vec::new(), vec![Step::Enter(root_b, root_map)]);
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(b, map) => match (b, map) {
                (Block::Quote(inner), map_opt) => {
                    let inner_maps = quote_child_maps(map_opt);
                    stack.push(Step::FinishQuote(inner.len(), quote_meta(map_opt)));
                    for (i, child) in inner.iter().enumerate().rev() { stack.push(Step::Enter(child, inner_maps.get(i))); }
                }
                (Block::List { start, items }, map_opt) => {
                    let item_maps = list_item_maps(map_opt);
                    stack.push(Step::FinishList(*start, items.len()));
                    for (k, item) in items.iter().enumerate().rev() {
                        let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                        stack.push(Step::FinishItem(item.len()));
                        for (j, child) in item.iter().enumerate().rev() { stack.push(Step::Enter(child, imap.get(j))); }
                    }
                }
                (Block::Table(t), map_opt) => {
                    let (head_maps, row_maps) = table_cell_maps(map_opt);
                    let head = precompute_row(&t.head, head_maps);
                    let rows = t.rows.iter().enumerate().map(|(i, r)| precompute_row(r, row_maps.get(i).map_or(&[][..], Vec::as_slice))).collect();
                    vals.push(rebuild_table_meta(t, head, rows));
                }
                _ => {
                    let (mut h, mut flags, mut dir, mut links, mut src_n, mut diff_n) = (PairHasher::new(), 0u8, None, Vec::new(), 0u32, 0u32);
                    match (b, map) {
                        (Block::Para(inl), Some(BlockMap::DeepTail { lines, .. })) => { dir = bidi::inline_dir(inl); (11u8, *lines as usize, &inl.text).hash(&mut h); }
                        (Block::Para(inl), map_opt) => { dir = bidi::inline_dir(inl); 1u8.hash(&mut h); scan_inline(inl, inline_images(map_opt), &mut h, &mut flags, &mut links); }
                        (Block::Heading(level, inl), map_opt) => { dir = bidi::inline_dir(inl); (2u8, *level).hash(&mut h); scan_inline(inl, inline_images(map_opt), &mut h, &mut flags, &mut links); }
                        (Block::Code(code), _) => { flags |= HAS_CODE; src_n = 1; (3u8, code).hash(&mut h); }
                        (Block::Diff(src), map_opt) => { flags |= HAS_DIFF; diff_n = 1; let open = matches!(map_opt, Some(BlockMap::Diff { open: true, .. })); (4u8, open, src).hash(&mut h); }
                        (Block::Mermaid(src), _) => { flags |= HAS_MERMAID; src_n = 1; (5u8, src).hash(&mut h); }
                        (Block::Rule, _) => 6u8.hash(&mut h),
                        (Block::Image { src, alt, title }, _) => { flags |= HAS_IMAGE; (7u8, src, alt, title).hash(&mut h); }
                        (Block::Table(_) | Block::Quote(_) | Block::List { .. }, _) => unreachable!(),
                    }
                    vals.push(Rc::new(PreBlock::new(
                        h.finish128(),
                        flags,
                        dir,
                        links.into_boxed_slice(),
                        (src_n, diff_n, 0),
                        PreBlockExtra::None,
                    )));
                }
            },
            Step::FinishQuote(n, meta) => { let inner = vals.split_off(vals.len() - n).into_boxed_slice(); vals.push(rebuild_quote_meta(inner, meta)); }
            Step::FinishItem(n) => { let children = vals.split_off(vals.len() - n).into_boxed_slice(); items_stack.push(rebuild_item_meta(children)); }
            Step::FinishList(start, n) => { let items = items_stack.split_off(items_stack.len() - n).into_boxed_slice(); vals.push(rebuild_list_meta(start, items)); }
        }
    }
    vals.pop().expect("root PreBlock")
}

fn hash_align(a: Align, h: &mut impl Hasher) {
    (match a { Align::Start => 0u8, Align::Center => 1u8, Align::End => 2u8 }).hash(h);
}

#[cfg(test)]
#[path = "memo_tests.rs"]
mod tests;
