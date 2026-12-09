//! App-defined links found in parsed text runs ([`Markdown::text_links`]), with optional
//! replacement labels, source-map remapping, and per-block caching beside the shared parse cache.

use std::any::TypeId;
use std::collections::VecDeque;
use std::mem::size_of;
use std::rc::Weak;

use super::cache::Meta;
use super::memo::{PairHasher, PreBlock, PreItem, PreRow};
use super::*;

/// Estimated bytes of text-linked blocks kept beyond those on screen.
const BLOCK_CACHE_BYTES: usize = 4 << 20;
/// Estimated bytes of text-linked table rows kept beyond those on screen.
const ROW_CACHE_BYTES: usize = 2 << 20;
/// Recently linked whole documents kept for zero-clone frame-to-frame hits (matched by `Weak`
/// identity on the underlying cached parse `Rc`s plus the hook's key and closure type).
const RECENT_DOCS: usize = 4;

/// A link found in a parsed text run by [`Markdown::text_links`].
///
/// `range` is a UTF-8 byte range into the text run passed to the closure, and `target` is the
/// link destination seen by [`Markdown::on_link`], [`Markdown::on_link_secondary`],
/// [`Markdown::on_link_hover`], [`Markdown::link_style`], [`Markdown::link_help`],
/// [`Markdown::link_ring`], [`Markdown::link_targets`] and [`Markdown::link_favicon`].
/// Call [`Self::text`] to draw a replacement label in place of the matched bytes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextLink {
    pub(super) range: Range<usize>,
    pub(super) target: String,
    pub(super) text: Option<String>,
}

impl TextLink {
    /// Links `range` (a UTF-8 byte range of the run passed to [`Markdown::text_links`]) to
    /// `target`.
    pub fn new(range: Range<usize>, target: impl Into<String>) -> Self {
        Self { range, target: target.into(), text: None }
    }

    /// Draws `text` in place of the matched byte range. An empty `text` drops this link.
    pub fn text(mut self, text: impl Into<String>) -> Self {
        self.text = Some(text.into());
        self
    }
}

type TextLinkFind = Rc<dyn Fn(&str) -> Vec<TextLink>>;
type Edit = (Range<usize>, Range<usize>);
type Edits = Box<[Edit]>;
type LinkedDoc = (Rc<Vec<Block>>, Rc<Vec<BlockMap>>, Meta);
type RowRes = (Vec<Inline>, PreRow, Box<[Edits]>);

pub(super) struct TextLinksWire {
    /// 128-bit digest of `(TypeId::of::<F>(), key)`.
    pub(super) id: (u64, u64),
    pub(super) find: TextLinkFind,
}

impl Markdown {
    /// Finds app-defined links in each run of parsed text outside code spans, code blocks,
    /// existing links (written, reference, `<…>` and autolinked bare URLs), math and inline
    /// image alt text. Emphasis (`*…*`, `**…**`, `~~…~~`) does not split a run.
    ///
    /// Each returned [`TextLink`] names a UTF-8 byte range of the run and a destination target
    /// seen by [`Self::on_link`], [`Self::on_link_secondary`], [`Self::on_link_hover`],
    /// [`Self::link_style`], [`Self::link_help`], [`Self::link_ring`], [`Self::link_targets`] and
    /// [`Self::link_favicon`]. Setting [`TextLink::text`] draws that label in place of the matched
    /// range and moves the block's source map with it so highlights, selection and copy cover the
    /// drawn text while [`find`] still searches the source as written. Links are applied in
    /// start-byte order (keeping the earlier returned link on ties); a link whose range is empty,
    /// out of bounds, off a UTF-8 character boundary or overlapping an earlier accepted link is
    /// dropped, as is a link whose replacement text is empty.
    ///
    /// `key` covers everything `f` depends on besides the run (such as a revision number, entity
    /// table version or UI language). Results are cached per block under `key` and `f`'s type
    /// beside the shared parse cache, so changing `key` relinks without reparsing Markdown and a
    /// stream calls `f` only for blocks still arriving.
    ///
    /// ```
    /// # use rune_kit::{Kit, Markdown, TextLink};
    /// # struct App;
    /// # impl App { fn show(&mut self, _: &str) {} }
    /// # let kit = Kit::neutral(true);
    /// let revision = 1u64;
    /// let _view = Markdown::new("Check @410/8 and `@410/8`.")
    ///     .text_links(revision, |run: &str| {
    ///         run.match_indices("@410/8")
    ///             .map(|(at, m)| {
    ///                 TextLink::new(at..at + m.len(), "parcel:410/8").text("Block 410, parcel 8")
    ///             })
    ///             .collect()
    ///     })
    ///     .on_link(|s: &mut App, url| s.show(url))
    ///     .build(&kit);
    /// ```
    pub fn text_links<F>(mut self, key: impl Hash, f: F) -> Self
    where
        F: Fn(&str) -> Vec<TextLink> + 'static,
    {
        let mut h = PairHasher::new();
        TypeId::of::<F>().hash(&mut h);
        key.hash(&mut h);
        self.text_links = Some(TextLinksWire { id: h.finish128(), find: Rc::new(f) });
        self
    }
}

#[derive(Clone)]
enum BlockEdits {
    None,
    Inline(Edits),
    Quote(Box<[BlockEdits]>),
    List(Box<[Box<[BlockEdits]>]>),
    Table { head: Box<[Edits]>, rows: Box<[Box<[Edits]>]> },
}

impl BlockEdits {
    fn is_none(&self) -> bool {
        matches!(self, BlockEdits::None)
    }

    fn heap_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut stack = vec![self];
        while let Some(e) = stack.pop() {
            match e {
                BlockEdits::None => {}
                BlockEdits::Inline(edits) => total += edits.len() * size_of::<(Range<usize>, Range<usize>)>(),
                BlockEdits::Quote(inner) => {
                    total += inner.len() * size_of::<BlockEdits>();
                    stack.extend(inner.iter());
                }
                BlockEdits::List(items) => {
                    total += items.len() * size_of::<Box<[BlockEdits]>>();
                    for it in items {
                        total += it.len() * size_of::<BlockEdits>();
                        stack.extend(it.iter());
                    }
                }
                BlockEdits::Table { head, rows } => {
                    total += head.len() * size_of::<Edits>()
                        + head.iter().map(|c| c.len() * size_of::<(Range<usize>, Range<usize>)>()).sum::<usize>();
                    total += rows.len() * size_of::<Box<[Edits]>>();
                    for row in rows {
                        total += row.len() * size_of::<Edits>()
                            + row.iter().map(|c| c.len() * size_of::<(Range<usize>, Range<usize>)>()).sum::<usize>();
                    }
                }
            }
        }
        total
    }
}

#[derive(Clone)]
enum CachedBlock {
    Unchanged,
    Changed { block: Rc<Block>, pre: Rc<PreBlock>, edits: BlockEdits },
}

#[derive(Clone)]
enum CachedRow {
    Unchanged,
    Changed { cells: Rc<[Inline]>, pre: PreRow, edits: Box<[Edits]> },
}

struct DocEntry {
    orig_blocks: Weak<Vec<Block>>,
    orig_maps: Weak<Vec<BlockMap>>,
    orig_meta: Weak<Vec<Rc<PreBlock>>>,
    wire_id: (u64, u64),
    blocks: Rc<Vec<Block>>,
    maps: Rc<Vec<BlockMap>>,
    meta: Meta,
}

struct TextLinksCache {
    blocks: Budget<(u64, u64), CachedBlock>,
    rows: Budget<(u64, u64), CachedRow>,
    docs: VecDeque<DocEntry>,
}

impl TextLinksCache {
    fn new() -> Self {
        rune::register_thread_rest_hook(rest_cache);
        Self {
            blocks: Budget::with_gauge(BLOCK_CACHE_BYTES, &super::cache::MARKDOWN_GAUGE),
            rows: Budget::with_gauge(ROW_CACHE_BYTES, &super::cache::MARKDOWN_GAUGE),
            docs: VecDeque::new(),
        }
    }

    fn rest(&mut self) {
        self.blocks.rest();
        self.rows.rest();
        self.docs.clear();
    }

    fn get_doc(
        &mut self,
        blocks: &Rc<Vec<Block>>,
        maps: &Rc<Vec<BlockMap>>,
        meta: &Meta,
        wire_id: (u64, u64),
    ) -> Option<LinkedDoc> {
        let pos = self.docs.iter().position(|d| {
            d.wire_id == wire_id
                && d.orig_blocks.upgrade().is_some_and(|b| Rc::ptr_eq(&b, blocks))
                && d.orig_maps.upgrade().is_some_and(|m| Rc::ptr_eq(&m, maps))
                && d.orig_meta.upgrade().is_some_and(|m| Rc::ptr_eq(&m, meta))
        })?;
        let entry = self.docs.remove(pos)?;
        let out = (entry.blocks.clone(), entry.maps.clone(), entry.meta.clone());
        self.docs.push_front(entry);
        Some(out)
    }

    fn remember_doc(
        &mut self,
        (orig_blocks, orig_maps, orig_meta): (&Rc<Vec<Block>>, &Rc<Vec<BlockMap>>, &Meta),
        wire_id: (u64, u64),
        (blocks, maps, meta): LinkedDoc,
    ) {
        self.docs.retain(|d| {
            d.orig_blocks.strong_count() > 0
                && !(d.wire_id == wire_id
                    && d.orig_blocks.upgrade().is_some_and(|b| Rc::ptr_eq(&b, orig_blocks))
                    && d.orig_maps.upgrade().is_some_and(|m| Rc::ptr_eq(&m, orig_maps))
                    && d.orig_meta.upgrade().is_some_and(|m| Rc::ptr_eq(&m, orig_meta)))
        });
        self.docs.push_front(DocEntry {
            orig_blocks: Rc::downgrade(orig_blocks),
            orig_maps: Rc::downgrade(orig_maps),
            orig_meta: Rc::downgrade(orig_meta),
            wire_id,
            blocks,
            maps,
            meta,
        });
        self.docs.truncate(RECENT_DOCS);
    }
}

fn rest_cache() {
    CACHE.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            c.rest();
        }
    }).ok();
}

thread_local! {
    static CACHE: RefCell<TextLinksCache> = RefCell::new(TextLinksCache::new());
}

fn cache_key(tag: u8, digest: (u64, u64), wire_id: (u64, u64)) -> (u64, u64) {
    let mut h = PairHasher::new();
    (tag, digest, wire_id).hash(&mut h);
    h.finish128()
}

fn inline_bytes(inl: &Inline) -> usize {
    inl.text.len()
        + inl.spans.len() * size_of::<(u32, u32, Style)>()
        + inl.links.iter().map(|(_, _, u)| u.len() + size_of::<(usize, usize, String)>()).sum::<usize>()
        + 48
}

fn block_bytes(root: &Block) -> usize {
    let mut total = 0usize;
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        total += size_of::<Block>();
        match b {
            Block::Para(inl) | Block::Heading(_, inl) => total += inline_bytes(inl),
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => total += s.len(),
            Block::Image { src, alt, title } => total += src.len() + alt.len() + title.len(),
            Block::Rule => {}
            Block::Quote(inner) => stack.extend(inner.iter()),
            Block::List { items, .. } => {
                total += items.len() * size_of::<Vec<Block>>();
                stack.extend(items.iter().flatten());
            }
            Block::Table(t) => {
                total += t.align.len() * size_of::<Align>() + t.rows.len() * size_of::<Vec<Inline>>();
                for c in &t.head { total += inline_bytes(c); }
                for r in &t.rows {
                    for c in r { total += inline_bytes(c); }
                }
            }
        }
    }
    total
}

/// Applies `wire` to a parsed document's blocks, maps and precomputed metadata, reusing cached
/// per-block and per-row results under `(digest, wire.id)`.
pub(super) fn apply(
    blocks: &Rc<Vec<Block>>,
    maps: &Rc<Vec<BlockMap>>,
    meta: &Meta,
    wire: &TextLinksWire,
) -> (Rc<Vec<Block>>, Rc<Vec<BlockMap>>, Meta) {
    if blocks.is_empty() {
        return (blocks.clone(), maps.clone(), meta.clone());
    }
    if let Some(hit) = CACHE.with_borrow_mut(|c| c.get_doc(blocks, maps, meta, wire.id)) {
        return hit;
    }
    const EMPTY_MAP: &BlockMap = &BlockMap::None;
    let mut out_blocks: Option<Vec<Block>> = None;
    let mut out_maps: Option<Vec<BlockMap>> = None;
    let mut out_meta: Option<Vec<Rc<PreBlock>>> = None;

    for i in 0..blocks.len() {
        let map = maps.get(i).unwrap_or(EMPTY_MAP);
        let Some(pre) = meta.get(i) else {
            if let Some(ob) = &mut out_blocks { ob.push(blocks[i].clone()); }
            if let Some(om) = &mut out_maps { om.push(map.clone()); }
            continue;
        };
        if let Some((nb, nm, np)) = transform_block(&blocks[i], map, pre, wire) {
            let ob = out_blocks.get_or_insert_with(|| blocks[..i].to_vec());
            let om = out_maps.get_or_insert_with(|| maps[..i].to_vec());
            let op = out_meta.get_or_insert_with(|| meta[..i].to_vec());
            ob.push(nb);
            om.push(nm);
            op.push(np);
        } else if let (Some(ob), Some(om), Some(op)) = (&mut out_blocks, &mut out_maps, &mut out_meta) {
            ob.push(blocks[i].clone());
            om.push(map.clone());
            op.push(pre.clone());
        }
    }

    let (res_blocks, res_maps, res_meta) = match (out_blocks, out_maps, out_meta) {
        (Some(ob), Some(om), Some(op)) => (Rc::new(ob), Rc::new(om), Rc::new(op)),
        _ => (blocks.clone(), maps.clone(), meta.clone()),
    };
    CACHE.with_borrow_mut(|c| {
        c.remember_doc((blocks, maps, meta), wire.id, (res_blocks.clone(), res_maps.clone(), res_meta.clone()));
    });
    (res_blocks, res_maps, res_meta)
}

enum BlockOut {
    Unchanged,
    Changed(Block, Rc<PreBlock>, BlockEdits),
}

enum ItemOut {
    Unchanged,
    Changed(Vec<Block>, PreItem, Box<[BlockEdits]>),
}

enum Step<'a> {
    Enter(&'a Block, &'a BlockMap, &'a Rc<PreBlock>),
    FinishQuote(&'a Block, &'a Rc<PreBlock>, usize),
    FinishItem(&'a [Block], &'a PreItem, usize),
    FinishList(Option<u64>, &'a Block, &'a Rc<PreBlock>, usize),
}

fn transform_block(
    root_b: &Block,
    root_map: &BlockMap,
    root_pre: &Rc<PreBlock>,
    wire: &TextLinksWire,
) -> Option<(Block, BlockMap, Rc<PreBlock>)> {
    if is_untouched_leaf(root_b, root_map) {
        return None;
    }
    let root_key = cache_key(0, root_pre.digest, wire.id);
    if let Some(hit) = CACHE.with_borrow_mut(|c| c.blocks.get(&root_key).cloned()) {
        return match hit {
            CachedBlock::Unchanged => None,
            CachedBlock::Changed { block, pre, edits } => {
                let new_map = if edits.is_none() { root_map.clone() } else { remap_block_map(root_map, &edits) };
                Some(((*block).clone(), new_map, pre))
            }
        };
    }

    const EMPTY_MAP: &BlockMap = &BlockMap::None;
    let mut block_vals: Vec<BlockOut> = Vec::new();
    let mut item_vals: Vec<ItemOut> = Vec::new();
    let mut stack = vec![Step::Enter(root_b, root_map, root_pre)];

    while let Some(step) = stack.pop() {
        match step {
            Step::Enter(b, map, pre) => {
                if is_untouched_leaf(b, map) {
                    block_vals.push(BlockOut::Unchanged);
                    continue;
                }
                let key = cache_key(0, pre.digest, wire.id);
                if let Some(hit) = CACHE.with_borrow_mut(|c| c.blocks.get(&key).cloned()) {
                    block_vals.push(match hit {
                        CachedBlock::Unchanged => BlockOut::Unchanged,
                        CachedBlock::Changed { block, pre, edits } => BlockOut::Changed((*block).clone(), pre, edits),
                    });
                    continue;
                }
                match b {
                    Block::Para(inl) | Block::Heading(_, inl) => {
                        let images = match map { BlockMap::Inline(m) => &*m.1, _ => &[][..] };
                        match link_inline(inl, images, &*wire.find) {
                            None => {
                                CACHE.with_borrow_mut(|c| c.blocks.insert(key, CachedBlock::Unchanged, 64));
                                block_vals.push(BlockOut::Unchanged);
                            }
                            Some((new_inl, edits)) => {
                                let new_b = match b {
                                    Block::Para(_) => Block::Para(new_inl),
                                    Block::Heading(level, _) => Block::Heading(*level, new_inl),
                                    _ => unreachable!(),
                                };
                                let new_pre = memo::precompute_block(&new_b, None);
                                let block_edits = if edits.is_empty() {
                                    BlockEdits::None
                                } else {
                                    BlockEdits::Inline(edits.into_boxed_slice())
                                };
                                let bytes = block_bytes(&new_b) + new_pre.heap_bytes() + block_edits.heap_bytes() + 128;
                                CACHE.with_borrow_mut(|c| {
                                    c.blocks.insert(
                                        key,
                                        CachedBlock::Changed {
                                            block: Rc::new(new_b.clone()),
                                            pre: new_pre.clone(),
                                            edits: block_edits.clone(),
                                        },
                                        bytes,
                                    );
                                });
                                block_vals.push(BlockOut::Changed(new_b, new_pre, block_edits));
                            }
                        }
                    }
                    Block::Table(t) => {
                        let out = transform_table(t, map, pre, key, wire);
                        block_vals.push(out);
                    }
                    Block::Quote(inner) => {
                        let inner_maps = match map { BlockMap::Quote(m) => m.as_slice(), _ => &[][..] };
                        stack.push(Step::FinishQuote(b, pre, inner.len()));
                        for (i, child) in inner.iter().enumerate().rev() {
                            if let Some(cpre) = pre.inner.get(i) {
                                stack.push(Step::Enter(child, inner_maps.get(i).unwrap_or(EMPTY_MAP), cpre));
                            }
                        }
                    }
                    Block::List { start, items } => {
                        let item_maps = match map { BlockMap::List(m) => m.as_slice(), _ => &[][..] };
                        stack.push(Step::FinishList(*start, b, pre, items.len()));
                        for (k, item) in items.iter().enumerate().rev() {
                            if let Some(ipre) = pre.items.get(k) {
                                let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                                stack.push(Step::FinishItem(item, ipre, item.len()));
                                for (j, child) in item.iter().enumerate().rev() {
                                    if let Some(cpre) = ipre.inner.get(j) {
                                        stack.push(Step::Enter(child, imap.get(j).unwrap_or(EMPTY_MAP), cpre));
                                    }
                                }
                            }
                        }
                    }
                    _ => block_vals.push(BlockOut::Unchanged),
                }
            }
            Step::FinishQuote(orig_b, orig_pre, n) => {
                let children: Vec<BlockOut> = block_vals.split_off(block_vals.len() - n);
                let key = cache_key(0, orig_pre.digest, wire.id);
                if children.iter().all(|c| matches!(c, BlockOut::Unchanged)) {
                    CACHE.with_borrow_mut(|c| c.blocks.insert(key, CachedBlock::Unchanged, 64));
                    block_vals.push(BlockOut::Unchanged);
                    continue;
                }
                let Block::Quote(orig_inner) = orig_b else { unreachable!() };
                let mut new_inner = Vec::with_capacity(n);
                let mut new_pres = Vec::with_capacity(n);
                let mut edits = Vec::with_capacity(n);
                let mut any_edits = false;
                for (i, ch) in children.into_iter().enumerate() {
                    match ch {
                        BlockOut::Unchanged => {
                            new_inner.push(orig_inner[i].clone());
                            new_pres.push(orig_pre.inner[i].clone());
                            edits.push(BlockEdits::None);
                        }
                        BlockOut::Changed(nb, np, ne) => {
                            if !ne.is_none() { any_edits = true; }
                            new_inner.push(nb);
                            new_pres.push(np);
                            edits.push(ne);
                        }
                    }
                }
                let new_b = Block::Quote(new_inner);
                let new_pre = memo::rebuild_quote_meta(new_pres.into_boxed_slice());
                let block_edits = if any_edits { BlockEdits::Quote(edits.into_boxed_slice()) } else { BlockEdits::None };
                let bytes = block_bytes(&new_b) + new_pre.heap_bytes() + block_edits.heap_bytes() + 128;
                CACHE.with_borrow_mut(|c| {
                    c.blocks.insert(
                        key,
                        CachedBlock::Changed {
                            block: Rc::new(new_b.clone()),
                            pre: new_pre.clone(),
                            edits: block_edits.clone(),
                        },
                        bytes,
                    );
                });
                block_vals.push(BlockOut::Changed(new_b, new_pre, block_edits));
            }
            Step::FinishItem(orig_item, orig_pre, n) => {
                let children: Vec<BlockOut> = block_vals.split_off(block_vals.len() - n);
                if children.iter().all(|c| matches!(c, BlockOut::Unchanged)) {
                    item_vals.push(ItemOut::Unchanged);
                    continue;
                }
                let mut new_blocks = Vec::with_capacity(n);
                let mut new_pres = Vec::with_capacity(n);
                let mut edits = Vec::with_capacity(n);
                for (i, ch) in children.into_iter().enumerate() {
                    match ch {
                        BlockOut::Unchanged => {
                            new_blocks.push(orig_item[i].clone());
                            new_pres.push(orig_pre.inner[i].clone());
                            edits.push(BlockEdits::None);
                        }
                        BlockOut::Changed(nb, np, ne) => {
                            new_blocks.push(nb);
                            new_pres.push(np);
                            edits.push(ne);
                        }
                    }
                }
                let new_item_pre = memo::rebuild_item_meta(new_pres.into_boxed_slice());
                item_vals.push(ItemOut::Changed(new_blocks, new_item_pre, edits.into_boxed_slice()));
            }
            Step::FinishList(start, orig_b, orig_pre, n) => {
                let items_out: Vec<ItemOut> = item_vals.split_off(item_vals.len() - n);
                let key = cache_key(0, orig_pre.digest, wire.id);
                if items_out.iter().all(|it| matches!(it, ItemOut::Unchanged)) {
                    CACHE.with_borrow_mut(|c| c.blocks.insert(key, CachedBlock::Unchanged, 64));
                    block_vals.push(BlockOut::Unchanged);
                    continue;
                }
                let Block::List { items: orig_items, .. } = orig_b else { unreachable!() };
                let mut new_items = Vec::with_capacity(n);
                let mut new_item_pres = Vec::with_capacity(n);
                let mut edits = Vec::with_capacity(n);
                let mut any_edits = false;
                for (k, it) in items_out.into_iter().enumerate() {
                    match it {
                        ItemOut::Unchanged => {
                            new_items.push(orig_items[k].clone());
                            new_item_pres.push(orig_pre.items[k].clone());
                            edits.push(Box::default());
                        }
                        ItemOut::Changed(nb, np, ne) => {
                            if ne.iter().any(|e| !e.is_none()) { any_edits = true; }
                            new_items.push(nb);
                            new_item_pres.push(np);
                            edits.push(ne);
                        }
                    }
                }
                let new_b = Block::List { start, items: new_items };
                let new_pre = memo::rebuild_list_meta(start, new_item_pres.into_boxed_slice());
                let block_edits = if any_edits { BlockEdits::List(edits.into_boxed_slice()) } else { BlockEdits::None };
                let bytes = block_bytes(&new_b) + new_pre.heap_bytes() + block_edits.heap_bytes() + 128;
                CACHE.with_borrow_mut(|c| {
                    c.blocks.insert(
                        key,
                        CachedBlock::Changed {
                            block: Rc::new(new_b.clone()),
                            pre: new_pre.clone(),
                            edits: block_edits.clone(),
                        },
                        bytes,
                    );
                });
                block_vals.push(BlockOut::Changed(new_b, new_pre, block_edits));
            }
        }
    }

    match block_vals.pop() {
        Some(BlockOut::Changed(block, pre, edits)) => {
            let new_map = if edits.is_none() { root_map.clone() } else { remap_block_map(root_map, &edits) };
            Some((block, new_map, pre))
        }
        _ => None,
    }
}

fn is_untouched_leaf(b: &Block, map: &BlockMap) -> bool {
    matches!(b, Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Rule | Block::Image { .. })
        || matches!(map, BlockMap::DeepTail { .. })
}

fn transform_row(
    cells: &[Inline],
    maps: &[SpanMap],
    pre: Option<&PreRow>,
    wire: &TextLinksWire,
) -> Option<RowRes> {
    let key = pre.map(|p| cache_key(1, p.digest, wire.id));
    if let Some(k) = key
        && let Some(hit) = CACHE.with_borrow_mut(|c| c.rows.get(&k).cloned())
    {
        return match hit {
            CachedRow::Unchanged => None,
            CachedRow::Changed { cells, pre, edits } => Some((cells.to_vec(), pre, edits)),
        };
    }
    let mut out_cells: Option<Vec<Inline>> = None;
    let mut out_edits: Vec<Edits> = Vec::new();
    let mut any_edits = false;
    for (j, cell) in cells.iter().enumerate() {
        let images = maps.get(j).map_or(&[][..], |m| &*m.1);
        if let Some((new_cell, edits)) = link_inline(cell, images, &*wire.find) {
            let oc = out_cells.get_or_insert_with(|| cells[..j].to_vec());
            oc.push(new_cell);
            if !edits.is_empty() {
                if out_edits.is_empty() {
                    out_edits.resize_with(j, Box::default);
                }
                out_edits.push(edits.into_boxed_slice());
                any_edits = true;
            } else if !out_edits.is_empty() {
                out_edits.push(Box::default());
            }
        } else {
            if let Some(oc) = &mut out_cells { oc.push(cell.clone()); }
            if !out_edits.is_empty() { out_edits.push(Box::default()); }
        }
    }
    let Some(new_cells) = out_cells else {
        if let Some(k) = key {
            CACHE.with_borrow_mut(|c| c.rows.insert(k, CachedRow::Unchanged, 64));
        }
        return None;
    };
    let new_pre = memo::precompute_row(&new_cells, &[]);
    let edits_box: Box<[Edits]> = if any_edits { out_edits.into_boxed_slice() } else { Box::default() };
    if let Some(k) = key {
        let cells_rc: Rc<[Inline]> = Rc::from(new_cells.clone());
        let bytes = cells_rc.iter().map(inline_bytes).sum::<usize>()
            + edits_box.iter().map(|e| e.len() * size_of::<(Range<usize>, Range<usize>)>()).sum::<usize>()
            + 96;
        CACHE.with_borrow_mut(|c| {
            c.rows.insert(
                k,
                CachedRow::Changed { cells: cells_rc, pre: new_pre.clone(), edits: edits_box.clone() },
                bytes,
            );
        });
    }
    Some((new_cells, new_pre, edits_box))
}

fn transform_table(
    t: &Table,
    map: &BlockMap,
    pre: &Rc<PreBlock>,
    key: (u64, u64),
    wire: &TextLinksWire,
) -> BlockOut {
    let (head_maps, row_maps) = match map {
        BlockMap::Table { head, rows } => (head.as_slice(), rows.as_slice()),
        _ => (&[][..], &[][..]),
    };
    let pre_table = pre.table.as_deref();
    let head_res = transform_row(&t.head, head_maps, pre_table.map(|pt| &pt.head), wire);
    let mut row_res: Vec<Option<RowRes>> = Vec::with_capacity(t.rows.len());
    let mut any_row_changed = false;
    for (i, row) in t.rows.iter().enumerate() {
        let r = transform_row(
            row,
            row_maps.get(i).map_or(&[][..], Vec::as_slice),
            pre_table.and_then(|pt| pt.rows.get(i)),
            wire,
        );
        if r.is_some() { any_row_changed = true; }
        row_res.push(r);
    }
    if head_res.is_none() && !any_row_changed {
        CACHE.with_borrow_mut(|c| c.blocks.insert(key, CachedBlock::Unchanged, 64));
        return BlockOut::Unchanged;
    }
    let mut any_edits = false;
    let (new_head, new_head_pre, head_edits) = match head_res {
        Some((cells, pr, ed)) => {
            if !ed.is_empty() { any_edits = true; }
            (cells, pr, ed)
        }
        None => (
            t.head.clone(),
            pre_table.map_or_else(|| memo::precompute_row(&t.head, &[]), |pt| pt.head.clone()),
            Box::default(),
        ),
    };
    let mut new_rows = Vec::with_capacity(t.rows.len());
    let mut new_row_pres = Vec::with_capacity(t.rows.len());
    let mut row_edits = Vec::with_capacity(t.rows.len());
    for (i, res) in row_res.into_iter().enumerate() {
        match res {
            Some((cells, pr, ed)) => {
                if !ed.is_empty() { any_edits = true; }
                new_rows.push(cells);
                new_row_pres.push(pr);
                row_edits.push(ed);
            }
            None => {
                new_rows.push(t.rows[i].clone());
                new_row_pres.push(
                    pre_table
                        .and_then(|pt| pt.rows.get(i))
                        .cloned()
                        .unwrap_or_else(|| memo::precompute_row(&t.rows[i], &[])),
                );
                row_edits.push(Box::default());
            }
        }
    }
    let new_table = Table { align: t.align.clone(), head: new_head, rows: new_rows, open: t.open };
    let new_pre = memo::rebuild_table_meta(&new_table, new_head_pre, new_row_pres.into_boxed_slice());
    let new_b = Block::Table(new_table);
    let block_edits = if any_edits {
        BlockEdits::Table { head: head_edits, rows: row_edits.into_boxed_slice() }
    } else {
        BlockEdits::None
    };
    let bytes = block_bytes(&new_b) + new_pre.heap_bytes() + block_edits.heap_bytes() + 128;
    CACHE.with_borrow_mut(|c| {
        c.blocks.insert(
            key,
            CachedBlock::Changed {
                block: Rc::new(new_b.clone()),
                pre: new_pre.clone(),
                edits: block_edits.clone(),
            },
            bytes,
        );
    });
    BlockOut::Changed(new_b, new_pre, block_edits)
}

struct AppliedLink {
    old: Range<usize>,
    target: String,
    text: Option<String>,
}

/// Scans `inl`'s text runs outside code spans, links, math and inline images with `find`, returning
/// the updated [`Inline`] and any `(old_range, new_range)` text-replacement edits, or `None` when
/// no valid text links were produced.
pub(super) fn link_inline(
    inl: &Inline,
    images: &[(u32, u32)],
    find: &dyn Fn(&str) -> Vec<TextLink>,
) -> Option<(Inline, Vec<Edit>)> {
    if inl.text.is_empty() {
        return None;
    }
    let mut excluded: Vec<(usize, usize)> = inl
        .spans
        .iter()
        .filter(|(_, _, st)| matches!(st, Style::Code | Style::CodePad | Style::Link | Style::Math))
        .map(|&(a, b, _)| (a as usize, b as usize))
        .chain(inl.links.iter().map(|&(a, b, _)| (a, b)))
        .chain(images.iter().map(|&(a, b)| (a as usize, b as usize)))
        .collect();
    excluded.sort_unstable_by_key(|&(a, _)| a);

    let mut applied: Vec<AppliedLink> = Vec::new();
    let mut cursor = 0usize;
    let mut scan_run = |start: usize, end: usize| {
        let end = end.min(inl.text.len());
        if start >= end {
            return;
        }
        let Some(run) = inl.text.get(start..end) else { return };
        let mut found = find(run);
        if found.is_empty() {
            return;
        }
        found.retain(|l| {
            l.range.start < l.range.end
                && l.range.end <= run.len()
                && run.is_char_boundary(l.range.start)
                && run.is_char_boundary(l.range.end)
                && !l.text.as_deref().is_some_and(str::is_empty)
        });
        if found.is_empty() {
            return;
        }
        found.sort_by_key(|l| l.range.start);
        let mut last_end = 0usize;
        for l in found {
            if l.range.start < last_end {
                continue;
            }
            last_end = l.range.end;
            applied.push(AppliedLink {
                old: start + l.range.start..start + l.range.end,
                target: l.target,
                text: l.text,
            });
        }
    };
    for (ex_a, ex_b) in excluded {
        if cursor < ex_a {
            scan_run(cursor, ex_a);
        }
        cursor = cursor.max(ex_b);
    }
    if cursor < inl.text.len() {
        scan_run(cursor, inl.text.len());
    }
    if applied.is_empty() {
        return None;
    }

    let has_replacement = applied.iter().any(|l| l.text.is_some());
    if !has_replacement {
        let mut out = inl.clone();
        for item in applied {
            if push_span(&mut out.spans, item.old.start, item.old.end, Style::Link) {
                out.links.push((item.old.start, item.old.end, item.target));
            }
        }
        sync_link_order(&mut out);
        return Some((out, Vec::new()));
    }

    let mut new_text = String::with_capacity(inl.text.len());
    let mut edits: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let mut added_links: Vec<(usize, usize, String)> = Vec::with_capacity(applied.len());
    let mut pos = 0usize;
    for item in applied {
        new_text.push_str(&inl.text[pos..item.old.start]);
        let new_start = new_text.len();
        match item.text {
            Some(rep) => {
                new_text.push_str(&rep);
                let new_end = new_text.len();
                edits.push((item.old.clone(), new_start..new_end));
                added_links.push((new_start, new_end, item.target));
            }
            None => {
                new_text.push_str(&inl.text[item.old.clone()]);
                let new_end = new_text.len();
                added_links.push((new_start, new_end, item.target));
            }
        }
        pos = item.old.end;
    }
    new_text.push_str(&inl.text[pos..]);

    let mut spans = Vec::with_capacity(inl.spans.len() + added_links.len());
    for &(a, b, st) in &inl.spans {
        let (na, nb) = (map_start(a as usize, &edits), map_end(b as usize, &edits));
        if na < nb { push_span(&mut spans, na, nb, st); }
    }
    let mut links = Vec::with_capacity(inl.links.len() + added_links.len());
    for (a, b, url) in &inl.links {
        let (na, nb) = (map_start(*a, &edits), map_end(*b, &edits));
        if na < nb { links.push((na, nb, url.clone())); }
    }
    for (a, b, target) in added_links {
        if push_span(&mut spans, a, b, Style::Link) {
            links.push((a, b, target));
        }
    }
    let mut out = Inline { text: new_text, spans, links };
    sync_link_order(&mut out);
    Some((out, edits))
}

fn sync_link_order(inl: &mut Inline) {
    inl.links.sort_by_key(|l| (l.0, l.1));
    let mut k = 0;
    for sp in &mut inl.spans {
        if matches!(sp.2, Style::Link) && k < inl.links.len() {
            if let (Ok(a), Ok(b)) = (u32::try_from(inl.links[k].0), u32::try_from(inl.links[k].1)) {
                (sp.0, sp.1) = (a, b);
            }
            k += 1;
        }
    }
    debug_assert_eq!(k, inl.links.len());
}

fn map_start(pos: usize, edits: &[(Range<usize>, Range<usize>)]) -> usize {
    let i = edits.partition_point(|(old, _)| old.end <= pos);
    if let Some((old, new)) = edits.get(i)
        && pos > old.start
    {
        return new.end;
    }
    let delta = i.checked_sub(1).map_or(0isize, |k| edits[k].1.end as isize - edits[k].0.end as isize);
    (pos as isize + delta) as usize
}

fn map_end(pos: usize, edits: &[(Range<usize>, Range<usize>)]) -> usize {
    let i = edits.partition_point(|(old, _)| old.end < pos);
    if let Some((old, new)) = edits.get(i)
        && pos > old.start
    {
        return if pos == old.end { new.end } else { new.start };
    }
    let delta = i.checked_sub(1).map_or(0isize, |k| edits[k].1.end as isize - edits[k].0.end as isize);
    (pos as isize + delta) as usize
}

fn sub_src(src: &Range<usize>, out: &Range<usize>, sub: &Range<usize>) -> Range<usize> {
    if sub == out {
        src.clone()
    } else if src.len() == out.len() {
        src.start + (sub.start - out.start)..src.start + (sub.end - out.start)
    } else {
        let s0 = src.start + (((sub.start - out.start) as u64 * src.len() as u64) / out.len() as u64) as usize;
        let s1 = src.start + (((sub.end - out.start) as u64 * src.len() as u64).div_ceil(out.len() as u64)) as usize;
        s0.clamp(src.start, src.end)..s1.clamp(src.start, src.end)
    }
}

/// Moves `map`'s output ranges through `edits`, so source ranges covering a replaced match cover
/// its replacement label and following source ranges shift by the length change.
pub(super) fn remap_span_map(map: &SpanMap, edits: &[(Range<usize>, Range<usize>)]) -> SpanMap {
    if edits.is_empty() || map.0.is_empty() {
        return map.clone();
    }
    let mut out_map = SpanMap::default();
    let mut ei = 0usize;
    let mut delta = 0isize;

    for entry in &map.0 {
        let (src, out) = (entry.src(), entry.out());
        while ei < edits.len() && edits[ei].0.end <= out.start {
            delta = edits[ei].1.end as isize - edits[ei].0.end as isize;
            ei += 1;
        }
        let (mut pos, mut cur_ei, mut cur_delta) = (out.start, ei, delta);
        while pos < out.end {
            if cur_ei >= edits.len() || edits[cur_ei].0.start >= out.end {
                let sub = pos..out.end;
                let s = sub_src(&src, &out, &sub);
                out_map.push(s, (sub.start as isize + cur_delta) as usize..(sub.end as isize + cur_delta) as usize);
                break;
            }
            let (e_old, e_new) = &edits[cur_ei];
            if pos < e_old.start {
                let sub = pos..e_old.start;
                let s = sub_src(&src, &out, &sub);
                out_map.push(s, (sub.start as isize + cur_delta) as usize..(sub.end as isize + cur_delta) as usize);
                pos = e_old.start;
            }
            let ov_end = out.end.min(e_old.end);
            if pos < ov_end {
                out_map.push(sub_src(&src, &out, &(pos..ov_end)), e_new.clone());
                pos = ov_end;
            }
            if pos >= e_old.end {
                cur_delta = e_new.end as isize - e_old.end as isize;
                cur_ei += 1;
            }
        }
    }
    out_map
}

fn remap_block_map(root_map: &BlockMap, root_edits: &BlockEdits) -> BlockMap {
    enum MStep<'a> {
        Enter(&'a BlockMap, &'a BlockEdits),
        FinishQuote(usize),
        FinishItem(usize),
        FinishList(usize),
    }
    let mut vals: Vec<BlockMap> = Vec::new();
    let mut items_stack: Vec<Vec<BlockMap>> = Vec::new();
    let mut stack = vec![MStep::Enter(root_map, root_edits)];
    while let Some(step) = stack.pop() {
        match step {
            MStep::Enter(m, e) => match (m, e) {
                (_, BlockEdits::None) => vals.push(m.clone()),
                (BlockMap::Inline(sm), BlockEdits::Inline(edits)) => {
                    vals.push(BlockMap::Inline(remap_span_map(sm, edits)));
                }
                (BlockMap::Quote(inner), BlockEdits::Quote(edits)) => {
                    stack.push(MStep::FinishQuote(inner.len()));
                    for (i, child) in inner.iter().enumerate().rev() {
                        stack.push(MStep::Enter(child, edits.get(i).unwrap_or(&BlockEdits::None)));
                    }
                }
                (BlockMap::List(items), BlockEdits::List(edits)) => {
                    stack.push(MStep::FinishList(items.len()));
                    for (k, item) in items.iter().enumerate().rev() {
                        let ie = edits.get(k).map_or(&[][..], |b| &**b);
                        stack.push(MStep::FinishItem(item.len()));
                        for (j, child) in item.iter().enumerate().rev() {
                            stack.push(MStep::Enter(child, ie.get(j).unwrap_or(&BlockEdits::None)));
                        }
                    }
                }
                (BlockMap::Table { head, rows }, BlockEdits::Table { head: he, rows: re }) => {
                    let new_head = head
                        .iter()
                        .enumerate()
                        .map(|(j, sm)| he.get(j).filter(|ed| !ed.is_empty()).map_or_else(|| sm.clone(), |ed| remap_span_map(sm, ed)))
                        .collect();
                    let new_rows = rows
                        .iter()
                        .enumerate()
                        .map(|(i, row)| {
                            let row_ed = re.get(i).map_or(&[][..], |b| &**b);
                            row.iter()
                                .enumerate()
                                .map(|(j, sm)| {
                                    row_ed
                                        .get(j)
                                        .filter(|ed| !ed.is_empty())
                                        .map_or_else(|| sm.clone(), |ed| remap_span_map(sm, ed))
                                })
                                .collect()
                        })
                        .collect();
                    vals.push(BlockMap::Table { head: new_head, rows: new_rows });
                }
                _ => vals.push(m.clone()),
            },
            MStep::FinishQuote(n) => {
                let inner = vals.split_off(vals.len() - n);
                vals.push(BlockMap::Quote(inner));
            }
            MStep::FinishItem(n) => {
                let item = vals.split_off(vals.len() - n);
                items_stack.push(item);
            }
            MStep::FinishList(n) => {
                let items = items_stack.split_off(items_stack.len() - n);
                vals.push(BlockMap::List(items));
            }
        }
    }
    vals.pop().unwrap_or(BlockMap::None)
}

#[cfg(test)]
#[path = "text_links_tests.rs"]
mod tests;