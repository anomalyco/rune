//! Document, block, and table-row traversal for `Markdown::text_links`, reusing per-block and
//! per-row cache entries under `(digest, wire.id)`.

use std::rc::Rc;

use super::super::cache::Meta;
use super::super::memo::{self, PreBlock, PreItem, PreRow};
use super::super::parser::QuoteMeta;
use super::super::{Block, BlockMap, Inline, SpanMap, Table};
use super::cache::{self, BlockEdits, cache_key};
use super::inline::{link_inline, remap_block_map};
use super::{Edits, RowRes, TextLinksWire};

const EMPTY_MAP: &BlockMap = &BlockMap::None;

/// Applies `wire` to a parsed document's blocks, maps and precomputed metadata, reusing cached
/// per-block and per-row results under `(digest, wire.id)`.
pub(in crate::markdown) fn apply(
    blocks: &Rc<Vec<Block>>,
    maps: &Rc<Vec<BlockMap>>,
    meta: &Meta,
    wire: &TextLinksWire,
) -> (Rc<Vec<Block>>, Rc<Vec<BlockMap>>, Meta) {
    if blocks.is_empty() {
        return (blocks.clone(), maps.clone(), meta.clone());
    }
    if let Some(hit) = cache::get_doc(blocks, maps, meta, wire.id) {
        return hit;
    }
    let mut out_blocks: Option<Vec<Block>> = None;
    let mut out_maps: Option<Vec<BlockMap>> = None;
    let mut out_meta: Option<Vec<Rc<PreBlock>>> = None;

    for i in 0..blocks.len() {
        let map = maps.get(i).unwrap_or(EMPTY_MAP);
        let Some(pre) = meta.get(i) else {
            if let Some(ob) = &mut out_blocks {
                ob.push(blocks[i].clone());
            }
            if let Some(om) = &mut out_maps {
                om.push(map.clone());
            }
            continue;
        };
        if let Some((nb, nm, np)) = transform_block(&blocks[i], map, pre, wire) {
            out_blocks.get_or_insert_with(|| blocks[..i].to_vec()).push(nb);
            out_maps.get_or_insert_with(|| maps[..i].to_vec()).push(nm);
            out_meta.get_or_insert_with(|| meta[..i].to_vec()).push(np);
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
    cache::remember_doc((blocks, maps, meta), wire.id, (res_blocks.clone(), res_maps.clone(), res_meta.clone()));
    (res_blocks, res_maps, res_meta)
}

pub(super) enum BlockOut {
    Unchanged,
    Changed(Block, Rc<PreBlock>, BlockEdits),
}

impl BlockOut {
    fn into_result(self, map: &BlockMap) -> Option<(Block, BlockMap, Rc<PreBlock>)> {
        match self {
            BlockOut::Unchanged => None,
            BlockOut::Changed(block, pre, edits) => {
                let new_map = if edits.is_none() { map.clone() } else { remap_block_map(map, &edits) };
                Some((block, new_map, pre))
            }
        }
    }
}

enum ItemOut {
    Unchanged,
    Changed(Vec<Block>, PreItem, Box<[BlockEdits]>),
}

enum Step<'a> {
    Enter(&'a Block, &'a BlockMap, &'a Rc<PreBlock>),
    FinishQuote(&'a Block, &'a Rc<PreBlock>, usize, &'a QuoteMeta),
    FinishItem(&'a [Block], &'a PreItem, usize),
    FinishList(Option<u64>, &'a Block, &'a Rc<PreBlock>, usize),
}

struct MergedChildren {
    blocks: Vec<Block>,
    pres: Box<[Rc<PreBlock>]>,
    edits: Box<[BlockEdits]>,
    any_edits: bool,
}

/// Splits per-child `(value, meta, edits)` triples into three parallel vectors.
fn split3<A, B, C>(parts: impl ExactSizeIterator<Item = (A, B, C)>) -> (Vec<A>, Vec<B>, Vec<C>) {
    let n = parts.len();
    let mut out = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
    for (a, b, c) in parts {
        out.0.push(a);
        out.1.push(b);
        out.2.push(c);
    }
    out
}

/// `BlockEdits::None` unless `any`, deferring the edits build.
fn edits_if(any: bool, edits: impl FnOnce() -> BlockEdits) -> BlockEdits {
    if any { edits() } else { BlockEdits::None }
}

fn merge_block_children(children: Vec<BlockOut>, orig_blocks: &[Block], orig_pres: &[Rc<PreBlock>]) -> MergedChildren {
    let mut any_edits = false;
    let parts = children.into_iter().enumerate().map(|(i, ch)| match ch {
        BlockOut::Unchanged => (orig_blocks[i].clone(), orig_pres[i].clone(), BlockEdits::None),
        BlockOut::Changed(nb, np, ne) => {
            any_edits |= !ne.is_none();
            (nb, np, ne)
        }
    });
    let (blocks, pres, edits) = split3(parts);
    MergedChildren { blocks, pres: pres.into_boxed_slice(), edits: edits.into_boxed_slice(), any_edits }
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
    if let Some(hit) = cache::get_block(cache_key(0, root_pre.digest, wire.id)) {
        return hit.into_result(root_map);
    }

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
                if let Some(hit) = cache::get_block(key) {
                    block_vals.push(hit);
                    continue;
                }
                match b {
                    Block::Para(inl) | Block::Heading(_, inl) => {
                        let images = if let BlockMap::Inline(m) = map { &*m.1 } else { &[][..] };
                        let out = match link_inline(inl, images, &*wire.find) {
                            None => BlockOut::Unchanged,
                            Some((new_inl, edits)) => {
                                let new_b = match b {
                                    Block::Para(_) => Block::Para(new_inl),
                                    Block::Heading(level, _) => Block::Heading(*level, new_inl),
                                    _ => unreachable!(),
                                };
                                let new_pre = memo::precompute_block(&new_b, None);
                                let any = !edits.is_empty();
                                let block_edits = edits_if(any, || BlockEdits::Inline(edits.into_boxed_slice()));
                                BlockOut::Changed(new_b, new_pre, block_edits)
                            }
                        };
                        block_vals.push(cache::store_block(key, out));
                    }
                    Block::Table(t) => block_vals.push(transform_table(t, map, pre, key, wire)),
                    Block::Quote(inner) => {
                        let (inner_maps, qm) = if let BlockMap::Quote(m, qm) = map { (m.as_slice(), qm) } else { (&[][..], &QuoteMeta::PLAIN) };
                        let pre_inner = pre.inner();
                        stack.push(Step::FinishQuote(b, pre, inner.len(), qm));
                        for (i, child) in inner.iter().enumerate().rev() {
                            if let Some(cpre) = pre_inner.get(i) {
                                stack.push(Step::Enter(child, inner_maps.get(i).unwrap_or(EMPTY_MAP), cpre));
                            }
                        }
                    }
                    Block::List { start, items } => {
                        let item_maps = if let BlockMap::List(m) = map { m.as_slice() } else { &[][..] };
                        let pre_items = pre.items();
                        stack.push(Step::FinishList(*start, b, pre, items.len()));
                        for (k, item) in items.iter().enumerate().rev() {
                            if let Some(ipre) = pre_items.get(k) {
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
            Step::FinishQuote(orig_b, orig_pre, n, qm) => {
                let children = block_vals.split_off(block_vals.len() - n);
                let key = cache_key(0, orig_pre.digest, wire.id);
                let out = if children.iter().all(|c| matches!(c, BlockOut::Unchanged)) {
                    BlockOut::Unchanged
                } else {
                    let Block::Quote(orig_inner) = orig_b else { unreachable!() };
                    let merged = merge_block_children(children, orig_inner, orig_pre.inner());
                    let new_pre = memo::rebuild_quote_meta(merged.pres, qm);
                    let block_edits = edits_if(merged.any_edits, || BlockEdits::Quote(merged.edits));
                    BlockOut::Changed(Block::Quote(merged.blocks), new_pre, block_edits)
                };
                block_vals.push(cache::store_block(key, out));
            }
            Step::FinishItem(orig_item, orig_pre, n) => {
                let children = block_vals.split_off(block_vals.len() - n);
                if children.iter().all(|c| matches!(c, BlockOut::Unchanged)) {
                    item_vals.push(ItemOut::Unchanged);
                    continue;
                }
                let merged = merge_block_children(children, orig_item, &orig_pre.inner);
                let new_item_pre = memo::rebuild_item_meta(merged.pres);
                item_vals.push(ItemOut::Changed(merged.blocks, new_item_pre, merged.edits));
            }
            Step::FinishList(start, orig_b, orig_pre, n) => {
                let items_out = item_vals.split_off(item_vals.len() - n);
                let key = cache_key(0, orig_pre.digest, wire.id);
                let out = if items_out.iter().all(|it| matches!(it, ItemOut::Unchanged)) {
                    BlockOut::Unchanged
                } else {
                    let Block::List { items: orig_items, .. } = orig_b else { unreachable!() };
                    let orig_item_pres = orig_pre.items();
                    let mut any_edits = false;
                    let parts = items_out.into_iter().enumerate().map(|(k, it)| match it {
                        ItemOut::Unchanged => (orig_items[k].clone(), orig_item_pres[k].clone(), Box::default()),
                        ItemOut::Changed(nb, np, ne) => {
                            any_edits |= ne.iter().any(|e| !e.is_none());
                            (nb, np, ne)
                        }
                    });
                    let (new_items, new_item_pres, edits) = split3(parts);
                    let new_pre = memo::rebuild_list_meta(start, new_item_pres.into_boxed_slice());
                    let block_edits = edits_if(any_edits, || BlockEdits::List(edits.into_boxed_slice()));
                    BlockOut::Changed(Block::List { start, items: new_items }, new_pre, block_edits)
                };
                block_vals.push(cache::store_block(key, out));
            }
        }
    }

    block_vals.pop().and_then(|out| out.into_result(root_map))
}

fn is_untouched_leaf(b: &Block, map: &BlockMap) -> bool {
    matches!(b, Block::Code(_) | Block::Diff(_) | Block::Mermaid(_) | Block::Rule | Block::Image { .. })
        || matches!(map, BlockMap::DeepTail { .. })
}

fn transform_row(cells: &[Inline], maps: &[SpanMap], pre: Option<&PreRow>, wire: &TextLinksWire) -> Option<RowRes> {
    let key = pre.map(|p| cache_key(1, p.digest, wire.id));
    if let Some(k) = key
        && let Some(hit) = cache::get_row(k)
    {
        return hit;
    }
    let mut out_cells: Option<Vec<Inline>> = None;
    let mut out_edits: Vec<Edits> = Vec::new();
    for (j, cell) in cells.iter().enumerate() {
        let images = maps.get(j).map_or(&[][..], |m| &*m.1);
        let cell_edits = if let Some((new_cell, edits)) = link_inline(cell, images, &*wire.find) {
            out_cells.get_or_insert_with(|| cells[..j].to_vec()).push(new_cell);
            edits
        } else {
            if let Some(oc) = &mut out_cells {
                oc.push(cell.clone());
            }
            Vec::new()
        };
        // Once any cell has edits, every cell gets an entry (empty before the first).
        if !(cell_edits.is_empty() && out_edits.is_empty()) {
            out_edits.resize_with(j, Box::default);
            out_edits.push(cell_edits.into_boxed_slice());
        }
    }
    let res = out_cells.map(|new_cells| {
        let new_pre = memo::precompute_row(&new_cells, &[]);
        (new_cells, new_pre, out_edits.into_boxed_slice())
    });
    match key {
        Some(k) => cache::store_row(k, res),
        None => res,
    }
}

/// A transformed row, flagging `any_edits`, or the original `cells` with their metadata.
fn resolve_table_row(res: Option<RowRes>, cells: &[Inline], pre: Option<&PreRow>, any_edits: &mut bool) -> RowRes {
    let Some(res) = res else {
        return (cells.to_vec(), pre.cloned().unwrap_or_else(|| memo::precompute_row(cells, &[])), Box::default());
    };
    *any_edits |= !res.2.is_empty();
    res
}

fn transform_table(t: &Table, map: &BlockMap, pre: &Rc<PreBlock>, key: (u64, u64), wire: &TextLinksWire) -> BlockOut {
    let (head_maps, row_maps) =
        if let BlockMap::Table(tm) = map { (tm.head.as_slice(), tm.rows.as_slice()) } else { (&[][..], &[][..]) };
    let pre_table = pre.table();
    let head_pre = pre_table.map(|pt| &pt.head);
    let row_pre = |i: usize| pre_table.and_then(|pt| pt.rows.get(i));
    let row_map = |i: usize| row_maps.get(i).map_or(&[][..], Vec::as_slice);
    let head_res = transform_row(&t.head, head_maps, head_pre, wire);
    let row_res: Vec<_> =
        t.rows.iter().enumerate().map(|(i, row)| transform_row(row, row_map(i), row_pre(i), wire)).collect();
    if head_res.is_none() && row_res.iter().all(Option::is_none) {
        return cache::store_block(key, BlockOut::Unchanged);
    }
    let mut any_edits = false;
    let (new_head, new_head_pre, head_edits) = resolve_table_row(head_res, &t.head, head_pre, &mut any_edits);
    let rows = row_res.into_iter().enumerate();
    let parts = rows.map(|(i, res)| resolve_table_row(res, &t.rows[i], row_pre(i), &mut any_edits));
    let (new_rows, new_row_pres, row_edits) = split3(parts);
    let new_table = Table { align: t.align.clone(), head: new_head, rows: new_rows, open: t.open };
    let new_pre = memo::rebuild_table_meta(&new_table, new_head_pre, new_row_pres);
    let block_edits =
        edits_if(any_edits, || BlockEdits::Table { head: head_edits, rows: row_edits.into_boxed_slice() });
    cache::store_block(key, BlockOut::Changed(Block::Table(new_table), new_pre, block_edits))
}
