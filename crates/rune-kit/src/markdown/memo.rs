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

use super::parser::{BlockMap, Source, SpanMap};
use super::render::{Flow, Lead, Renderer};
use super::*;

pub(super) struct HashFmt<'a, H>(pub(super) &'a mut H);

impl<H: Hasher> std::fmt::Write for HashFmt<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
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
pub(super) struct PreItem {
    pub(super) digest: (u64, u64),
    pub(super) flags: u8,
    pub(super) dir: Option<rune::Direction>,
    pub(super) links: Box<[Rc<str>]>,
    pub(super) src_n: u32,
    pub(super) diff_n: u32,
    pub(super) task_n: u32,
    pub(super) inner: Box<[Rc<PreBlock>]>,
}

pub(super) struct PreBlock {
    pub(super) digest: (u64, u64),
    pub(super) flags: u8,
    pub(super) dir: Option<rune::Direction>,
    pub(super) links: Box<[Rc<str>]>,
    pub(super) src_n: u32,
    pub(super) diff_n: u32,
    pub(super) task_n: u32,
    pub(super) items: Box<[PreItem]>,
    pub(super) inner: Box<[Rc<PreBlock>]>,
    pub(super) table: Option<Box<PreTable>>,
}

impl PreRow {
    fn heap_bytes(&self) -> usize {
        const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
        self.links.iter().map(|u| std::mem::size_of::<Rc<str>>() + RC_HEADER + u.len()).sum()
    }
}

impl PreBlock {
    /// Heap bytes owned beneath this top-level block (nested items, child blocks, table rows,
    /// and copied link URLs), counted iteratively (`O(1)` call stack); a plain top-level block
    /// with none of those adds `0`.
    pub(super) fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        const RC_HEADER: usize = 2 * size_of::<usize>();
        if self.items.is_empty() && self.inner.is_empty() && self.table.is_none() {
            return self.links.len() * size_of::<Rc<str>>()
                + self.links.iter().map(|u| RC_HEADER + u.len()).sum::<usize>();
        }
        let mut total = 0usize;
        let mut stack: Vec<(&Self, bool)> = vec![(self, false)];
        while let Some((pb, count_rc)) = stack.pop() {
            if count_rc { total += size_of::<Rc<Self>>() + RC_HEADER + size_of::<Self>(); }
            let own_urls = pb.items.is_empty() && pb.inner.is_empty() && pb.table.is_none();
            total += pb.links.len() * size_of::<Rc<str>>()
                + if own_urls { pb.links.iter().map(|u| RC_HEADER + u.len()).sum::<usize>() } else { 0 };
            for it in &pb.items {
                total += size_of::<PreItem>() + it.links.len() * size_of::<Rc<str>>();
                for c in &it.inner { stack.push((c, true)); }
            }
            for c in &pb.inner { stack.push((c, true)); }
            if let Some(t) = &pb.table {
                total += size_of::<PreTable>() + t.head.heap_bytes() + t.rows.capacity() * size_of::<PreRow>()
                    + t.rows.iter().map(PreRow::heap_bytes).sum::<usize>();
            }
        }
        total
    }
}

pub(super) fn source_count(root: &Block) -> usize {
    let (mut n, mut stack) = (0usize, vec![root]);
    while let Some(b) = stack.pop() {
        match b {
            Block::Code(_) | Block::Mermaid(_) => n += 1,
            Block::List { items, .. } => stack.extend(items.iter().flatten()),
            Block::Quote(inner) => stack.extend(inner.iter()),
            _ => {}
        }
    }
    n
}

pub(super) fn diff_count(root: &Block) -> usize {
    let (mut n, mut stack) = (0usize, vec![root]);
    while let Some(b) = stack.pop() {
        match b {
            Block::Diff(_) => n += 1,
            Block::List { items, .. } => stack.extend(items.iter().flatten()),
            Block::Quote(inner) => stack.extend(inner.iter()),
            _ => {}
        }
    }
    n
}

pub(super) fn task_count(root: &Block) -> usize {
    let (mut n, mut stack) = (0usize, vec![root]);
    while let Some(b) = stack.pop() {
        match b {
            Block::List { items, .. } => { n += items.len(); stack.extend(items.iter().flatten()); }
            Block::Quote(inner) => stack.extend(inner.iter()),
            _ => {}
        }
    }
    n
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
        let images = maps.get(j).map_or(&[][..], |m| &*m.1);
        scan_inline(c, images, &mut h, &mut flags, &mut links);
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
            let mut pt = *pb.table?;
            if settled_rows > pt.rows.len() { return None; }
            pt.rows.truncate(settled_rows);
            (pt.head, pt.rows)
        }
        Err(shared) => {
            let pt = shared.table.as_deref()?;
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
    Rc::new(PreBlock {
        digest: h.finish128(),
        flags,
        dir: bidi::table_dir(t),
        links: links.into_boxed_slice(),
        src_n: 0,
        diff_n: 0,
        task_n: 0,
        items: Box::default(),
        inner: Box::default(),
        table: Some(Box::new(PreTable { head, rows })),
    })
}

pub(super) fn rebuild_quote_meta(inner: Box<[Rc<PreBlock>]>) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (8u8, inner.len()).hash(&mut h);
    let (mut flags, mut dir, mut links, mut src_n, mut diff_n, mut task_n) = (HAS_QUOTE, None, Vec::new(), 0u32, 0u32, 0u32);
    for cp in &inner {
        cp.digest.hash(&mut h);
        flags |= cp.flags;
        dir = dir.or(cp.dir);
        links.extend_from_slice(&cp.links);
        src_n += cp.src_n;
        diff_n += cp.diff_n;
        task_n += cp.task_n;
    }
    Rc::new(PreBlock { digest: h.finish128(), flags, dir, links: links.into_boxed_slice(), src_n, diff_n, task_n, items: Box::default(), inner, table: None })
}

pub(super) fn rebuild_item_meta(children: Box<[Rc<PreBlock>]>) -> PreItem {
    let mut ih = PairHasher::new();
    children.len().hash(&mut ih);
    let (mut flags, mut dir, mut links, mut src_n, mut diff_n, mut task_n) = (0u8, None, Vec::new(), 0u32, 0u32, 0u32);
    for cp in &children {
        cp.digest.hash(&mut ih);
        flags |= cp.flags;
        dir = dir.or(cp.dir);
        links.extend_from_slice(&cp.links);
        src_n += cp.src_n;
        diff_n += cp.diff_n;
        task_n += cp.task_n;
    }
    PreItem { digest: ih.finish128(), flags, dir, links: links.into_boxed_slice(), src_n, diff_n, task_n, inner: children }
}

pub(super) fn rebuild_list_meta(start: Option<u64>, items: Box<[PreItem]>) -> Rc<PreBlock> {
    let mut h = PairHasher::new();
    (9u8, start, items.len()).hash(&mut h);
    let (mut flags, mut dir, mut links, mut src_n, mut diff_n, mut task_n) = (0u8, None, Vec::new(), 0u32, 0u32, items.len() as u32);
    for it in &items {
        it.digest.hash(&mut h);
        flags |= it.flags;
        dir = dir.or(it.dir);
        links.extend_from_slice(&it.links);
        src_n += it.src_n;
        diff_n += it.diff_n;
        task_n += it.task_n;
    }
    Rc::new(PreBlock { digest: h.finish128(), flags, dir, links: links.into_boxed_slice(), src_n, diff_n, task_n, items, inner: Box::default(), table: None })
}

/// Precomputes `root_b`'s 128-bit digest tree iteratively (`O(1)` call stack at up to `511` nested
/// container levels).
pub(super) fn precompute_block(root_b: &Block, root_map: Option<&BlockMap>) -> Rc<PreBlock> {
    enum Step<'a> {
        Enter(&'a Block, Option<&'a BlockMap>),
        FinishQuote(usize),
        FinishItem(usize),
        FinishList(Option<u64>, usize),
    }
    let (mut vals, mut items_stack, mut stack) = (Vec::new(), Vec::new(), vec![Step::Enter(root_b, root_map)]);
    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(b, map) => match (b, map) {
                (Block::Quote(inner), map_opt) => {
                    let inner_maps = match map_opt { Some(BlockMap::Quote(m)) => m.as_slice(), _ => &[][..] };
                    stack.push(Step::FinishQuote(inner.len()));
                    for (i, child) in inner.iter().enumerate().rev() { stack.push(Step::Enter(child, inner_maps.get(i))); }
                }
                (Block::List { start, items }, map_opt) => {
                    let item_maps = match map_opt { Some(BlockMap::List(m)) => m.as_slice(), _ => &[][..] };
                    stack.push(Step::FinishList(*start, items.len()));
                    for (k, item) in items.iter().enumerate().rev() {
                        let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                        stack.push(Step::FinishItem(item.len()));
                        for (j, child) in item.iter().enumerate().rev() { stack.push(Step::Enter(child, imap.get(j))); }
                    }
                }
                _ => {
                    if let Block::Table(t) = b {
                        let (head_maps, row_maps) = match map {
                            Some(BlockMap::Table { head, rows }) => (head.as_slice(), rows.as_slice()),
                            _ => (&[][..], &[][..]),
                        };
                        let head = precompute_row(&t.head, head_maps);
                        let rows: Vec<PreRow> = t
                            .rows
                            .iter()
                            .enumerate()
                            .map(|(i, r)| precompute_row(r, row_maps.get(i).map_or(&[][..], Vec::as_slice)))
                            .collect();
                        vals.push(rebuild_table_meta(t, head, rows));
                        continue;
                    }
                    let (mut h, mut flags, mut dir, mut links, mut src_n, mut diff_n) = (PairHasher::new(), 0u8, None, Vec::new(), 0u32, 0u32);
                    match (b, map) {
                        (Block::Para(inl), Some(BlockMap::DeepTail { lines, .. })) => { dir = bidi::inline_dir(inl); (11u8, *lines, &inl.text).hash(&mut h); }
                        (Block::Para(inl), map_opt) => {
                            let images = match map_opt { Some(BlockMap::Inline(m)) => &*m.1, _ => &[][..] };
                            dir = bidi::inline_dir(inl);
                            1u8.hash(&mut h);
                            scan_inline(inl, images, &mut h, &mut flags, &mut links);
                        }
                        (Block::Heading(level, inl), map_opt) => {
                            let images = match map_opt { Some(BlockMap::Inline(m)) => &*m.1, _ => &[][..] };
                            dir = bidi::inline_dir(inl);
                            (2u8, *level).hash(&mut h);
                            scan_inline(inl, images, &mut h, &mut flags, &mut links);
                        }
                        (Block::Code(code), _) => { flags |= HAS_CODE; src_n = 1; (3u8, code).hash(&mut h); }
                        (Block::Diff(src), map_opt) => { flags |= HAS_DIFF; diff_n = 1; let open = matches!(map_opt, Some(BlockMap::Diff { open: true, .. })); (4u8, open, src).hash(&mut h); }
                        (Block::Mermaid(src), _) => { flags |= HAS_MERMAID; src_n = 1; (5u8, src).hash(&mut h); }
                        (Block::Rule, _) => 6u8.hash(&mut h),
                        (Block::Image { src, alt, title }, _) => { flags |= HAS_IMAGE; (7u8, src, alt, title).hash(&mut h); }
                        (Block::Table(_) | Block::Quote(_) | Block::List { .. }, _) => unreachable!(),
                    }
                    vals.push(Rc::new(PreBlock { digest: h.finish128(), flags, dir, links: links.into_boxed_slice(), src_n, diff_n, task_n: 0, items: Box::default(), inner: Box::default(), table: None }));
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
        quote_frame: _, link_favicon: _, emoji: _, images: _, on_image: _, missing_image,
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

/// Compiler-checked destructuring of every [`Span`] field.
fn hash_span(sp: &Span, h: &mut impl Hasher) {
    let Span { start, end, weight, mono, size, color, bg, bg_pad, underline, italic } = *sp;
    (start, end, weight.map(f32::to_bits), mono, size.map(f32::to_bits), color, bg, bg_pad.to_bits(), underline, italic).hash(h);
}

fn hash_align(a: Align, h: &mut impl Hasher) {
    (match a { Align::Start => 0u8, Align::Center => 1u8, Align::End => 2u8 }).hash(h);
}

fn hash_flow(f: Flow, h: &mut impl Hasher) {
    let Flow { lists, ink, inset, cols, lead, quoted } = f;
    (lists, ink, inset.to_bits(), cols, quoted).hash(h);
    match lead {
        None => 0u8.hash(h),
        Some((cols, lead, before)) => {
            (1u8, cols, before).hash(h);
            match lead {
                Lead::Bullet => 0u8.hash(h),
                Lead::Number(n) => (1u8, n).hash(h),
                Lead::Task(state) => (2u8, state).hash(h),
            }
        }
    }
}

fn hash_span_map(m: &SpanMap, h: &mut impl Hasher) { m.0.hash(h); }

fn hash_block_map(root: &BlockMap, h: &mut impl Hasher) {
    enum Step<'a> { Map(&'a BlockMap), Len(usize) }
    let mut stack = vec![Step::Map(root)];
    while let Some(step) = stack.pop() {
        match step {
            Step::Len(n) => n.hash(h),
            Step::Map(m) => match m {
                BlockMap::Inline(s) => { 1u8.hash(h); hash_span_map(s, h); }
                BlockMap::Code(s) => { 2u8.hash(h); hash_span_map(s, h); }
                BlockMap::List(items) => {
                    (3u8, items.len()).hash(h);
                    for item in items.iter().rev() {
                        for b in item.iter().rev() { stack.push(Step::Map(b)); }
                        stack.push(Step::Len(item.len()));
                    }
                }
                BlockMap::Quote(inner) => {
                    (4u8, inner.len()).hash(h);
                    for b in inner.iter().rev() { stack.push(Step::Map(b)); }
                }
                BlockMap::Table { head, rows } => {
                    (5u8, head.len()).hash(h);
                    for s in head { hash_span_map(s, h); }
                    rows.len().hash(h);
                    for row in rows {
                        row.len().hash(h);
                        for s in row { hash_span_map(s, h); }
                    }
                }
                BlockMap::DeepTail { lines, map } => { (6u8, *lines).hash(h); hash_span_map(map, h); }
                BlockMap::Diff { open, map } => { (7u8, *open).hash(h); hash_span_map(map, h); }
                BlockMap::None => 0u8.hash(h),
            },
        }
    }
}

impl Renderer<'_> {
    pub(super) fn can_memo_flags(&self, flags: u8) -> bool {
        if flags & HAS_MATH != 0 { return false; }
        if flags & HAS_CODE != 0
            && (!self.highlighter.is_builtin()
                || self.code_frame.as_ref().is_some_and(|w| (w.frame.is_some() && w.frame_key.is_none()) || (w.wrap.is_some() && w.wrap_key.is_none())))
        {
            return false;
        }
        if flags & HAS_MERMAID != 0 {
            #[cfg(feature = "mermaid")]
            if self.diagram_frame.is_some() && self.diagram_frame_key.is_none() { return false; }
            if !self.highlighter.is_builtin() { return false; }
        }
        if flags & HAS_IMAGE != 0 && (self.images.is_some() || self.on_image.is_some()) { return false; }
        if flags & HAS_QUOTE != 0 && self.quote_frame.is_some() { return false; }
        if flags & HAS_DIFF != 0 && self.diff_frame.is_some() { return false; }
        if flags & HAS_OPEN_TABLE != 0 && self.streaming { return false; }
        true
    }

    fn hash_link_url(&self, url: &str, h: &mut PairHasher) {
        if let Some(look) = &self.link_look {
            match look(url) {
                None => 0u8.hash(h),
                Some((sp, lp)) => {
                    1u8.hash(h);
                    hash_span(&sp, h);
                    std::fmt::write(&mut HashFmt(h), format_args!("{lp:?}")).ok();
                }
            }
        }
        if let Some(ring) = &self.link_ring { ring(url).map(|(c, w)| (c, w.to_bits())).hash(h); }
        if self.link_keys.link_help.is_none() && let Some((help, _)) = &self.link_help { help(url).hash(h); }
        if self.link_keys.link_favicon.is_none()
            && self.s.link_icon.is_some()
            && let Some(host) = super::link_icon::link_host(url)
            && host != "github.com"
            && let Some((fav, _)) = &self.link_favicon
        {
            match fav(url) {
                None => 0u8.hash(h),
                Some(px) => { 1u8.hash(h); std::fmt::write(&mut HashFmt(h), format_args!("{px:?}")).ok(); }
            }
        }
    }

    fn hash_pre_links(&self, links: &[Rc<str>], h: &mut PairHasher) {
        if links.is_empty() { return; }
        self.hash_link_keys(h);
        if self.has_unkeyed_link_url_callbacks() {
            for url in links { self.hash_link_url(url, h); }
        }
    }

    pub(super) fn hash_inline_direct(&self, inl: &Inline, h: &mut PairHasher) -> bool {
        if inl.spans.iter().any(|s| matches!(s.2, Style::Math)) { return false; }
        let resolved = self.resolve_links(inl);
        let has_links = !resolved.links.is_empty();
        if !self.can_memo_links(has_links) { return false; }
        (1u8, &*resolved).hash(h);
        self.hash_emoji(inl, h);
        if has_links {
            self.hash_link_keys(h);
            let code_ranges = self.code_link_ranges(&resolved);
            let per_url = self.has_unkeyed_link_url_callbacks();
            for (a, b, url) in &resolved.links {
                self.code_link_color_in(*a, *b, &code_ranges, &resolved.links).hash(h);
                if per_url { self.hash_link_url(url, h); }
            }
        }
        true
    }

    fn hash_block_direct(&self, root_b: &Block, root_map: Option<&BlockMap>, h: &mut PairHasher) -> bool {
        enum Step<'a> { Block(&'a Block, Option<&'a BlockMap>), Len(usize) }
        let mut stack = vec![Step::Block(root_b, root_map)];
        while let Some(step) = stack.pop() {
            match step {
                Step::Len(n) => n.hash(h),
                Step::Block(b, map) => match (b, map) {
                    (Block::Para(inl), Some(BlockMap::DeepTail { lines, .. })) => (11u8, *lines, &inl.text).hash(h),
                    (Block::Para(inl), _) => { 1u8.hash(h); if !self.hash_inline_direct(inl, h) { return false; } }
                    (Block::Heading(level, inl), _) => { (2u8, *level).hash(h); if !self.hash_inline_direct(inl, h) { return false; } }
                    (Block::Code(code), _) => {
                        if !self.can_memo_flags(HAS_CODE) { return false; }
                        let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
                        (3u8, self.wrap_code_default(), keys, code).hash(h);
                    }
                    (Block::Diff(src), map_opt) => { if !self.can_memo_flags(HAS_DIFF) { return false; } let open = matches!(map_opt, Some(BlockMap::Diff { open: true, .. })); (4u8, open, src).hash(h); }
                    (Block::Mermaid(src), _) => {
                        if !self.can_memo_flags(HAS_MERMAID) { return false; }
                        #[cfg(feature = "mermaid")]
                        self.diagram_frame_key.hash(h);
                        (5u8, src).hash(h);
                    }
                    (Block::Rule, _) => 6u8.hash(h),
                    (Block::Image { src, alt, title }, _) => { if !self.can_memo_flags(HAS_IMAGE) { return false; } (7u8, src, alt, title).hash(h); }
                    (Block::Quote(inner), map_opt) => {
                        if !self.can_memo_flags(HAS_QUOTE) { return false; }
                        let inner_maps = match map_opt { Some(BlockMap::Quote(m)) => m.as_slice(), _ => &[][..] };
                        (8u8, inner.len()).hash(h);
                        for (i, c) in inner.iter().enumerate().rev() { stack.push(Step::Block(c, inner_maps.get(i))); }
                    }
                    (Block::List { start, items }, map_opt) => {
                        let item_maps = match map_opt { Some(BlockMap::List(m)) => m.as_slice(), _ => &[][..] };
                        (9u8, *start, items.len()).hash(h);
                        for (k, item) in items.iter().enumerate().rev() {
                            let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                            for (j, c) in item.iter().enumerate().rev() { stack.push(Step::Block(c, imap.get(j))); }
                            stack.push(Step::Len(item.len()));
                        }
                    }
                    (Block::Table(t), _) => {
                        if t.open && self.streaming { return false; }
                        (10u8, t.open, t.align.len(), t.head.len(), t.rows.len()).hash(h);
                        for a in &t.align { hash_align(*a, h); }
                        if !t.head.iter().all(|c| self.hash_inline_direct(c, h))
                            || !t.rows.iter().all(|row| { row.len().hash(h); row.iter().all(|c| self.hash_inline_direct(c, h)) })
                        {
                            return false;
                        }
                    }
                },
            }
        }
        true
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn settled_block_digest(
        &self, b: &Block, pre: Option<&PreBlock>, map: &BlockMap, key: &str, top: f32,
        dir: Option<rune::Direction>, cap_prose: bool, (src_at, src_n): (usize, usize), (task_at, task_n): (usize, usize),
    ) -> Option<(u64, u64)> {
        self.settled_common_digest(
            |h| (1u8, self.base_hash(), key, top.to_bits(), dir, cap_prose).hash(h),
            |h| {
                match pre.filter(|p| self.emoji.is_none() && (self.code_link.is_none() || p.flags & HAS_INLINE_CODE == 0) && (self.link_targets.is_none() || p.links.is_empty())) {
                    Some(p) => {
                        if !self.can_memo_flags(p.flags) || !self.can_memo_links(!p.links.is_empty()) { return false; }
                        p.digest.hash(h);
                        if p.flags & HAS_CODE != 0 {
                            let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
                            (self.wrap_code_default(), keys).hash(h);
                        }
                        #[cfg(feature = "mermaid")]
                        if p.flags & HAS_MERMAID != 0 { self.diagram_frame_key.hash(h); }
                        self.hash_pre_links(&p.links, h);
                    }
                    None => if !self.hash_block_direct(b, Some(map), h) { return false; },
                }
                true
            },
            |h| if !self.highlights.is_empty() { hash_block_map(map, h); },
            (src_at, src_n),
            (task_at, task_n),
        )
    }

    pub(super) fn settled_item_digest(
        &self, item: &[Block], pre: Option<&PreItem>, imap: &[BlockMap],
        (src_at, src_n): (usize, usize), (task_at, task_n): (usize, usize),
    ) -> Option<(u64, u64)> {
        self.settled_common_digest(
            |h| (2u8, self.base_hash()).hash(h),
            |h| {
                match pre.filter(|p| self.emoji.is_none() && (self.code_link.is_none() || p.flags & HAS_INLINE_CODE == 0) && (self.link_targets.is_none() || p.links.is_empty())) {
                    Some(p) => {
                        if !self.can_memo_flags(p.flags) || !self.can_memo_links(!p.links.is_empty()) { return false; }
                        p.digest.hash(h);
                        if p.flags & HAS_CODE != 0 {
                            let keys = self.code_frame.as_ref().map(|w| (w.frame_key, w.wrap_key));
                            (self.wrap_code_default(), keys).hash(h);
                        }
                        #[cfg(feature = "mermaid")]
                        if p.flags & HAS_MERMAID != 0 { self.diagram_frame_key.hash(h); }
                        self.hash_pre_links(&p.links, h);
                    }
                    None => {
                        item.len().hash(h);
                        for (j, b) in item.iter().enumerate() {
                            if !self.hash_block_direct(b, imap.get(j), h) { return false; }
                        }
                    }
                }
                true
            },
            |h| if !self.highlights.is_empty() {
                imap.len().hash(h);
                for m in imap { hash_block_map(m, h); }
            },
            (src_at, src_n),
            (task_at, task_n),
        )
    }

    /// Hashes everything a settled block and a settled list item share: source/task guards,
    /// seeded hasher, content, flow, source language/colour, math-fence invalidation, task
    /// state, and highlights. The callers supply the two parts that differ.
    fn settled_common_digest<Seed, Content, Highlights>(
        &self,
        seed: Seed,
        content: Content,
        highlights: Highlights,
        (src_at, src_n): (usize, usize),
        (task_at, task_n): (usize, usize),
    ) -> Option<(u64, u64)>
    where
        Seed: FnOnce(&mut PairHasher),
        Content: FnOnce(&mut PairHasher) -> bool,
        Highlights: FnOnce(&mut PairHasher),
    {
        if !self.can_memo_inline_text() { return None; }
        let srcs = self.sources.get(src_at..src_at + src_n)?;
        if srcs.iter().any(|s| s.open) { return None; }
        let tasks = self.tasks.get(task_at..task_at + task_n)?;
        if self.on_task.is_some() && !self.tasks_read_only && tasks.iter().any(Option::is_some) { return None; }
        let mut h = PairHasher::new();
        seed(&mut h);
        if !content(&mut h) { return None; }
        hash_flow(self.flow.get(), &mut h);
        for s in srcs { (&s.lang, s.len, s.coloured, s.open).hash(&mut h); }
        // A block with display math builds every time its document does: each build asks the math
        // cache, so a host's row notes what is still rendering (`math::collect`). The equation's
        // own element stays memoised (`settled_math_card_digest`).
        #[cfg(feature = "math")]
        if srcs.iter().any(|s| crate::math::is_math_fence(s.lang.as_deref())) {
            return None;
        }
        tasks.hash(&mut h);
        highlights(&mut h);
        Some(h.finish128())
    }

    pub(super) fn settled_code_card_digest(&self, code: &str, source: Option<&Source>, map: Option<&SpanMap>, wrapped: bool) -> Option<(u64, u64)> {
        if !self.highlighter.is_builtin() || source.is_some_and(|s| s.open) { return None; }
        let mut h = PairHasher::new();
        (3u8, self.base_hash(), wrapped, code).hash(&mut h);
        match source {
            Some(s) => (1u8, &s.lang, s.len, s.coloured, s.open).hash(&mut h),
            None => 0u8.hash(&mut h),
        }
        if !self.highlights.is_empty() && let Some(m) = map { hash_span_map(m, &mut h); }
        Some(h.finish128())
    }

    pub(super) fn settled_diff_card_digest(&self, src: &str, open: bool, map: Option<&SpanMap>) -> Option<(u64, u64)> {
        if open { return None; }
        let mut h = PairHasher::new();
        (6u8, self.base_hash(), src).hash(&mut h);
        if !self.highlights.is_empty() && let Some(m) = map { hash_span_map(m, &mut h); }
        Some(h.finish128())
    }

    #[cfg(feature = "math")]
    pub(super) fn settled_math_card_digest(&self, code: &str, ink: Color, avail: Option<f32>, rendered_id: u64) -> (u64, u64) {
        let mut h = PairHasher::new();
        (5u8, self.base_hash(), ink, avail.map(f32::to_bits), rendered_id, code).hash(&mut h);
        h.finish128()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn settled_table_row_digest(
        &self, cells: &[Inline], pre: Option<&PreRow>, maps: &[SpanMap], align: &[Align],
        table_dir: Option<rune::Direction>, natural: &[f32], min: &[f32], widths: Option<&[f32]>,
        font: TextStyle, color: Color, pad: [f32; 2], cell_role: &'static str, key: &str, extra: u64,
    ) -> Option<(u64, u64)> {
        if !self.can_memo_inline_text() { return None; }
        let mut h = PairHasher::new();
        (4u8, self.base_hash(), cell_role, key, extra, font, color, pad.map(f32::to_bits), table_dir).hash(&mut h);
        match pre.filter(|p| self.emoji.is_none() && (self.code_link.is_none() || p.flags & HAS_INLINE_CODE == 0) && (self.link_targets.is_none() || p.links.is_empty())) {
            Some(p) => {
                if !self.can_memo_flags(p.flags) || !self.can_memo_links(!p.links.is_empty()) { return None; }
                p.digest.hash(&mut h);
                self.hash_pre_links(&p.links, &mut h);
            }
            None => {
                cells.len().hash(&mut h);
                for c in cells { if !self.hash_inline_direct(c, &mut h) { return None; } }
            }
        }
        align.len().hash(&mut h);
        for a in align { hash_align(*a, &mut h); }
        for w in natural { w.to_bits().hash(&mut h); }
        for w in min { w.to_bits().hash(&mut h); }
        match widths {
            None => 0u8.hash(&mut h),
            Some(ws) => { 1u8.hash(&mut h); for w in ws { w.to_bits().hash(&mut h); } }
        }
        if !self.highlights.is_empty() {
            maps.len().hash(&mut h);
            for m in maps { hash_span_map(m, &mut h); }
        }
        Some(h.finish128())
    }

    pub(super) fn table_row_width_key(
        &self, cells: &[Inline], pre: Option<&PreRow>, (n, is_head, cell_color): (usize, bool, Color),
        fkey: &(u32, u32, u32, u32, String), inline_code_key: (u32, u32, u32, u32, bool, Family), epoch: u64,
    ) -> (u64, u64) {
        let mut h = PairHasher::new();
        (n, fkey, inline_code_key, epoch, cells.len().min(n)).hash(&mut h);
        if self.inline_text.is_some() {
            let flow = self.flow.get();
            (self.base_hash(), is_head, cell_color, flow.lists, flow.quoted).hash(&mut h);
        }
        match pre.filter(|p| cells.len() <= n && self.emoji.is_none() && (self.code_link.is_none() || p.flags & HAS_INLINE_CODE == 0) && (self.link_targets.is_none() || p.links.is_empty())) {
            Some(p) => {
                p.digest.hash(&mut h);
                if let Some(look) = &self.link_look {
                    for url in &p.links {
                        look(url).map(|(sp, _)| (sp.weight.map(f32::to_bits), sp.size.map(f32::to_bits), sp.mono, sp.italic)).hash(&mut h);
                    }
                }
            }
            None => {
                for inl in cells.iter().take(n) {
                    let resolved = self.resolve_links(inl);
                    resolved.hash(&mut h);
                    self.hash_emoji(inl, &mut h);
                    if let Some(look) = &self.link_look {
                        for (_, _, url) in &resolved.links {
                            look(url).map(|(sp, _)| (sp.weight.map(f32::to_bits), sp.size.map(f32::to_bits), sp.mono, sp.italic)).hash(&mut h);
                        }
                    }
                }
            }
        }
        h.finish128()
    }
}
