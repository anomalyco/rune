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

use super::parser::{BlockMap, SpanMap};
use super::render::Renderer;
use super::*;

mod hash_walk;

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
    pub(super) dir: Option<rune::Direction>,
}

enum PreBlockExtra {
    None,
    Quote(Box<[Rc<PreBlock>]>),
    List(Box<[PreItem]>),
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
    fn new(
        digest: (u64, u64),
        flags: u8,
        dir: Option<rune::Direction>,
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
        Self { digest, inner, cold, src_n, diff_n, task_n, flags, dir }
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
            PreBlockExtra::Quote(inner) if inner.is_empty() => PreBlockExtra::None,
            PreBlockExtra::List(items) if items.is_empty() => PreBlockExtra::None,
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
            Some(PreBlockExtra::List(items)) => items,
            _ => &[],
        }
    }

    #[inline]
    pub(super) fn inner(&self) -> &[Rc<PreBlock>] {
        match self.cold.as_deref().map(|c| &c.extra) {
            Some(PreBlockExtra::Quote(inner)) => inner,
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
                PreBlockExtra::List(items) => {
                    for it in items {
                        total += size_of::<PreItem>() + it.cold_heap_bytes();
                        for c in &it.inner {
                            stack.push((c, true));
                        }
                    }
                }
                PreBlockExtra::Quote(inner) => {
                    for c in inner {
                        stack.push((c, true));
                    }
                }
                PreBlockExtra::Table(t) => {
                    total += size_of::<PreTable>()
                        + t.head.heap_bytes()
                        + t.rows.capacity() * size_of::<PreRow>()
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
pub(super) fn task_count(root: &Block) -> usize { count_blocks(root, |b| match b { Block::List { items, .. } => items.len(), _ => 0 }) }

fn inline_images(map: Option<&BlockMap>) -> &[(u32, u32)] { match map { Some(BlockMap::Inline(m)) => &m.1, _ => &[] } }
fn quote_child_maps(map: Option<&BlockMap>) -> &[BlockMap] { match map { Some(BlockMap::Quote(m)) => m.as_slice(), _ => &[] } }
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
    let (head, mut rows) = match Rc::try_unwrap(prev) {
        Ok(pb) => {
            let PreBlockExtra::Table(pt) = pb.cold?.extra else { return None };
            let mut pt = *pt;
            if settled_rows > pt.rows.len() { return None; }
            pt.rows.truncate(settled_rows);
            (pt.head, pt.rows)
        }
        Err(shared) => {
            let pt = shared.table()?;
            if settled_rows > pt.rows.len() { return None; }
            let mut rows = Vec::with_capacity(t.rows.len());
            rows.extend_from_slice(&pt.rows[..settled_rows]);
            (pt.head.clone(), rows)
        }
    };
    for i in settled_rows..t.rows.len() {
        rows.push(precompute_row(&t.rows[i], row_maps.get(i).map_or(&[][..], Vec::as_slice)));
    }
    if shrink { rows.shrink_to_fit(); }
    Some(rebuild_table_meta(t, head, rows))
}

pub(super) fn rebuild_table_meta(t: &Table, head: PreRow, rows: Vec<PreRow>) -> Rc<PreBlock> {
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
        PreBlockExtra::Table(Box::new(PreTable { head, rows })),
    ))
}

fn fold_pre_blocks(children: &[Rc<PreBlock>], h: &mut PairHasher, init_flags: u8) -> (u8, Option<rune::Direction>, Box<[Rc<str>]>, u32, u32, u32) {
    let (mut flags, mut dir, mut links, mut src_n, mut diff_n, mut task_n) = (init_flags, None, Vec::new(), 0u32, 0u32, 0u32);
    for cp in children {
        cp.digest.hash(h);
        flags |= cp.flags;
        dir = dir.or(cp.dir);
        links.extend_from_slice(cp.links());
        src_n = src_n.saturating_add(cp.src_n());
        diff_n = diff_n.saturating_add(cp.diff_n());
        task_n = task_n.saturating_add(cp.task_n());
    }
    (flags, dir, links.into_boxed_slice(), src_n, diff_n, task_n)
}

pub(super) fn rebuild_quote_meta(inner: Box<[Rc<PreBlock>]>) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (8u8, inner.len()).hash(&mut h);
    let (flags, dir, links, src_n, diff_n, task_n) = fold_pre_blocks(&inner, &mut h, HAS_QUOTE);
    Rc::new(PreBlock::new(h.finish128(), flags, dir, links, (src_n, diff_n, task_n), PreBlockExtra::Quote(inner)))
}

pub(super) fn rebuild_item_meta(children: Box<[Rc<PreBlock>]>) -> PreItem {
    let mut ih = PairHasher::new();
    children.len().hash(&mut ih);
    let (flags, dir, links, src_n, diff_n, task_n) = fold_pre_blocks(&children, &mut ih, 0u8);
    PreItem::new(ih.finish128(), flags, dir, links, (src_n, diff_n, task_n), children)
}

pub(super) fn rebuild_list_meta(start: Option<u64>, items: Box<[PreItem]>) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (9u8, start, items.len()).hash(&mut h);
    let (mut flags, mut dir, mut links, mut src_n, mut diff_n, mut task_n) =
        (0u8, None, Vec::new(), 0u32, 0u32, u32::try_from(items.len()).unwrap_or(u32::MAX));
    for it in &items {
        it.digest.hash(&mut h);
        flags |= it.flags;
        dir = dir.or(it.dir);
        links.extend_from_slice(it.links());
        src_n = src_n.saturating_add(it.src_n());
        diff_n = diff_n.saturating_add(it.diff_n());
        task_n = task_n.saturating_add(it.task_n());
    }
    Rc::new(PreBlock::new(
        h.finish128(),
        flags,
        dir,
        links.into_boxed_slice(),
        (src_n, diff_n, task_n),
        PreBlockExtra::List(items),
    ))
}

/// Precomputes `root_b`'s 128-bit digest tree iteratively (`O(1)` call stack at up to `511` nested
/// container levels).
pub(super) fn precompute_block(root_b: &Block, root_map: Option<&BlockMap>) -> Rc<PreBlock> {
    enum Step<'a> { Enter(&'a Block, Option<&'a BlockMap>), FinishQuote(usize), FinishItem(usize), FinishList(Option<u64>, usize) }
    let (mut vals, mut items_stack, mut stack) = (Vec::new(), Vec::new(), vec![Step::Enter(root_b, root_map)]);
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(b, map) => match (b, map) {
                (Block::Quote(inner), map_opt) => {
                    let inner_maps = quote_child_maps(map_opt);
                    stack.push(Step::FinishQuote(inner.len()));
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
            Step::FinishQuote(n) => { let inner = vals.split_off(vals.len() - n).into_boxed_slice(); vals.push(rebuild_quote_meta(inner)); }
            Step::FinishItem(n) => { let children = vals.split_off(vals.len() - n).into_boxed_slice(); items_stack.push(rebuild_item_meta(children)); }
            Step::FinishList(start, n) => { let items = items_stack.split_off(items_stack.len() - n).into_boxed_slice(); vals.push(rebuild_list_meta(start, items)); }
        }
    }
    vals.pop().expect("root PreBlock")
}

thread_local! {
    // Scoped synchronous build cursor restored on `Drop` by `with_renderer`; never persists past a render.
    static BASE: Cell<Option<(usize, (u64, u64))>> = const { Cell::new(None) };
}

#[cfg(test)]
thread_local! {
    static BLOCK_BUILDS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(test)]
pub(super) fn reset_block_builds() { BLOCK_BUILDS.set(0); }
#[cfg(test)]
pub(super) fn block_builds() -> usize { BLOCK_BUILDS.get() }
#[inline]
pub(super) fn note_block_build() {
    #[cfg(test)]
    BLOCK_BUILDS.set(BLOCK_BUILDS.get() + 1);
}
#[inline]
#[cfg_attr(not(test), allow(unused_variables))]
pub(super) fn note_block_builds(n: usize) {
    #[cfg(test)]
    BLOCK_BUILDS.set(BLOCK_BUILDS.get() + n);
}

pub(super) fn with_renderer<R>(r: &Renderer<'_>, f: impl FnOnce() -> R) -> R {
    struct Reset(Option<(usize, (u64, u64))>);
    impl Drop for Reset { fn drop(&mut self) { BASE.set(self.0); } }
    let _reset = Reset(BASE.replace(Some((std::ptr::from_ref(r).addr(), compute_base(r)))));
    f()
}

/// Compiler-checked destructuring of every [`Renderer`] and [`Markdown`] field: adding one fails
/// to compile here until it is either hashed in the base or guarded per block/link below.
fn compute_base(r: &Renderer<'_>) -> (u64, u64) {
    let Renderer {
        cfg, src: _, s, sources: _, next_source: _, next_diff: _, tasks: _, next_task: _,
        current_block_key: _, code_frame: _, trailing_last_line: _, flow: _,
    } = r;
    let Markdown {
        src: _, stream_key: _, style: _, block_keys: _, highlights, dialect, input_transform: _, reveal, reveal_unit, reveal_caret: _, streaming, streaming_motion,
        on_link: _, on_link_secondary: _, on_link_hover: _, link_keys: _, link_menu, link_look: _, link_help: _,
        on_task: _, tasks_read_only, link_ring: _, link_targets: _, code_link: _, text_links: _, inline_text: _, inline_text_key: _, selectable, copy_source: _,
        scroll_wide, wrap_code: _, wrap_anywhere, tentative: _, highlighter: _,
        #[cfg(feature = "mermaid")]
        diagram_frame: _,
        #[cfg(feature = "mermaid")]
        diagram_frame_key: _,
        code_frame: _, code_frame_key: _, diff_frame: _, code_wrap: _, code_wrap_key: _,
        quote_frame: _, link_favicon: _, link_pill: _, emoji: _, images: _, on_image: _, missing_image,
        trailing_last_line: _, justify, reveal_lines,
    } = *cfg;
    let mut h = PairHasher::new();
    (s, highlights, reveal.to_bits(), *reveal_unit, *dialect, [*streaming, *streaming_motion, *tasks_read_only, *selectable, *scroll_wide, *wrap_anywhere, *link_menu, *justify], reveal_lines.map(f32::to_bits), *missing_image).hash(&mut h);
    r.hash_inline_text_meta(&mut h);
    h.finish128()
}

impl Renderer<'_> {
    pub(super) fn base_hash(&self) -> (u64, u64) {
        let addr = std::ptr::from_ref(self).addr();
        match BASE.get() {
            Some((a, d)) if a == addr => d,
            _ => compute_base(self),
        }
    }
}

fn hash_align(a: Align, h: &mut impl Hasher) {
    (match a { Align::Start => 0u8, Align::Center => 1u8, Align::End => 2u8 }).hash(h);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_block_and_pre_item_compact_layout_heap_bytes_and_render_parity() {
        #[cfg(target_pointer_width = "64")]
        {
            assert!(std::mem::size_of::<PreBlock>() <= 32, "PreBlock inline size must stay <= 32 B");
            assert!(std::mem::size_of::<PreItem>() <= 48, "PreItem inline size must stay <= 48 B");
        }

        let src = "\
Plain paragraph.

# Plain heading

```rust
fn main() {}
```

```diff
-old
+new
```

---

Paragraph with [link](https://example.com/a).

> Quoted plain line.

- Plain item
- Item with [nested](https://example.com/b) and:

  ```txt
  code
  ```

| Head | [Url](https://example.com/h) |
| --- | --- |
| Cell | [Row](https://example.com/r) |
";
        let (blocks, _, _, _, _, maps) = crate::markdown::parser::parse_doc_with(src, Dialect::default());
        let pres: Vec<Rc<PreBlock>> =
            blocks.iter().enumerate().map(|(i, b)| precompute_block(b, maps.get(i))).collect();

        // Plain blocks (para, heading, code, diff, rule) allocate zero `PreBlockCold` boxes.
        for (i, label) in [(0, "para"), (1, "heading"), (2, "code"), (3, "diff"), (4, "rule")] {
            assert!(pres[i].cold.is_none(), "{label} must not allocate PreBlockCold");
            assert_eq!(pres[i].heap_bytes(), 0, "{label} heap_bytes must be 0");
            assert!(pres[i].links().is_empty());
            assert!(pres[i].items().is_empty());
            assert!(pres[i].inner().is_empty());
            assert!(pres[i].table().is_none());
        }
        assert_eq!(pres[2].src_n(), 1);
        assert_eq!(pres[3].diff_n(), 1);

        // Linked paragraph allocates PreBlockCold and accounts for it plus the link URL.
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        let linked = &pres[5];
        assert!(linked.cold.is_some());
        assert_eq!(linked.links().len(), 1);
        assert_eq!(&*linked.links()[0], "https://example.com/a");
        assert_eq!(
            linked.heap_bytes(),
            std::mem::size_of::<PreBlockCold>()
                + std::mem::size_of::<Rc<str>>()
                + RC_HEADER
                + "https://example.com/a".len(),
        );

        // Quote, list, and table populate their cold payloads and exact counts.
        let quote = &pres[6];
        assert_eq!(quote.inner().len(), 1);
        assert!(quote.inner()[0].cold.is_none());
        assert!(quote.heap_bytes() > std::mem::size_of::<PreBlockCold>());

        let list = &pres[7];
        assert_eq!(list.items().len(), 2);
        assert!(list.items()[0].cold.is_none(), "plain list item must not allocate PreItemCold");
        assert!(list.items()[1].cold.is_some(), "linked list item allocates PreItemCold");
        assert_eq!(list.src_n(), 1);
        assert_eq!(list.task_n(), 2);
        assert_eq!(list.links().len(), 1);
        assert_eq!(&*list.links()[0], "https://example.com/b");
        assert!(list.heap_bytes() > std::mem::size_of::<PreBlockCold>());

        let table = &pres[8];
        let pt = table.table().expect("table PreTable present");
        assert_eq!(pt.rows.len(), 1);
        assert_eq!(table.links().len(), 2);
        assert!(table.heap_bytes() > std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<PreTable>());

        // Exact u16::MAX - 1 counts stay inline with zero cold box; mixed and overflowing counts
        // round-trip exact u32 values and account for the overflow tuple.
        let max_inline = PreBlock::new(
            (0, 1),
            0,
            None,
            Box::default(),
            (65_534, 65_534, 65_534),
            PreBlockExtra::None,
        );
        assert!(max_inline.cold.is_none());
        assert_eq!(max_inline.heap_bytes(), 0);
        assert_eq!((max_inline.src_n(), max_inline.diff_n(), max_inline.task_n()), (65_534, 65_534, 65_534));

        let mixed = PreBlock::new(
            (1, 2),
            0,
            None,
            Box::default(),
            (65_534, 65_535, 65_536),
            PreBlockExtra::None,
        );
        assert_eq!((mixed.src_n(), mixed.diff_n(), mixed.task_n()), (65_534, 65_535, 65_536));
        assert_eq!(
            mixed.heap_bytes(),
            std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<(u32, u32, u32)>(),
        );

        let big = PreBlock::new(
            (2, 3),
            0,
            None,
            Box::default(),
            (u32::from(u16::MAX) + 17, 100_000, 70_000),
            PreBlockExtra::None,
        );
        assert_eq!(big.src_n(), u32::from(u16::MAX) + 17);
        assert_eq!(big.diff_n(), 100_000);
        assert_eq!(big.task_n(), 70_000);
        assert_eq!(
            big.heap_bytes(),
            std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<(u32, u32, u32)>(),
        );

        let big_item = PreItem::new(
            (3, 4),
            0,
            None,
            Box::default(),
            (65_534, 65_535, 65_536),
            Box::default(),
        );
        assert_eq!((big_item.src_n(), big_item.diff_n(), big_item.task_n()), (65_534, 65_535, 65_536));
        assert_eq!(
            big_item.cold_heap_bytes(),
            std::mem::size_of::<PreItemCold>() + std::mem::size_of::<(u32, u32, u32)>(),
        );

        // End-to-end rendering parity with memoised compact PreBlocks.
        let mut rt = rune::Runtime::new(
            src.to_owned(),
            |s: &String, _: &mut rune::Cx<String>| {
                col().w(600.0).child(Markdown::new(s).render(&MarkdownStyle::neutral(true)))
            },
            (600.0, 800.0),
            rune::Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let text: String = rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>().join("\n");
        for needle in ["Plain paragraph.", "Plain heading", "Quoted plain line.", "Plain item", "Cell"] {
            assert!(text.contains(needle), "rendered output missing {needle:?}: {text:?}");
        }
    }
}
