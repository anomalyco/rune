//! Blocks as the plain text a selection of all of them copies: what [`Markdown::quote_frame`]
//! hands an app for a whole quote, and what windowed [`El::virtual_document_copy`] uses for
//! unmounted blocks. It lays the blocks out as the texts' `copy_breaks` and `copy_prefix` do
//! (`render.rs`), reusing already-formatted inner quotes bottom-up.

use std::collections::HashMap;
use std::hash::BuildHasherDefault;

use super::render::{Flow, Lead};
use super::*;

/// A block's text and the newlines it asks for before and after it.
pub(super) struct Piece {
    pub(super) breaks: [u8; 2],
    pub(super) text: String,
}

/// Whether a [`Block::Image`] renders selectable alt text under `cfg` (`MissingImage::AltText`
/// with non-empty alt and no ready decoded picture).
pub(super) fn image_shows_selectable_alt(cfg: &Markdown, src: &str, alt: &str) -> bool {
    if cfg.missing_image != MissingImage::AltText || alt.is_empty() {
        return false;
    }
    let ready = cfg
        .images
        .as_ref()
        .and_then(|f| f(src))
        .is_some_and(|i| i.is_ready() && i.error().is_none() && i.size().is_some());
    !ready
}

/// Appends the plain-text copy pieces of one top-level `block` (with its local `tasks` slice
/// starting at index 0) onto `out`.
pub(super) fn append_block_pieces(
    block: &Block,
    map: &BlockMap,
    tasks: &[Option<(TaskState, usize)>],
    cfg: &Markdown,
    out: &mut Vec<Piece>,
) {
    let mut task = 0usize;
    let empty_cache = QuotePlainCache::default();
    plain_iter(
        std::slice::from_ref(block),
        std::slice::from_ref(map),
        tasks,
        &mut task,
        0,
        0,
        None,
        &empty_cache,
        cfg,
        out,
    );
}

/// Appends plain-text copy pieces for a slice of blocks inside a quote or list-item context.
#[allow(clippy::too_many_arguments)]
pub(super) fn append_blocks_in_context(
    blocks: &[Block],
    maps: &[BlockMap],
    tasks: &[Option<(TaskState, usize)>],
    task: &mut usize,
    cols: usize,
    lists: u32,
    lead: Option<(String, u8)>,
    cfg: &Markdown,
    out: &mut Vec<Piece>,
) {
    let empty_cache = QuotePlainCache::default();
    plain_iter(blocks, maps, tasks, task, cols, lists, lead, &empty_cache, cfg, out);
}

/// Appends plain-text copy pieces for a contiguous subset `start_item..end_item` of a list's items.
#[allow(clippy::too_many_arguments)]
pub(super) fn append_list_items_range(
    start: Option<u64>,
    items: &[Vec<Block>],
    item_maps: &[Vec<BlockMap>],
    item_range: Range<usize>,
    tasks: &[Option<(TaskState, usize)>],
    task: &mut usize,
    cols: usize,
    lists: u32,
    cfg: &Markdown,
    out: &mut Vec<Piece>,
) {
    let empty_cache = QuotePlainCache::default();
    for k in item_range {
        let Some(item_blocks) = items.get(k) else { break };
        let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
        if matches!(imap, [BlockMap::DeepTail { .. }]) {
            *task += 1;
            plain_iter(item_blocks, imap, tasks, task, cols, lists + 1, None, &empty_cache, cfg, out);
            continue;
        }
        let state = tasks.get(*task).copied().flatten().map(|(s, _)| s);
        *task += 1;
        let mark = match (state, start) {
            (Some(s), _) => Lead::Task(s),
            (None, Some(n)) => Lead::Number(n.saturating_add(k as u64)),
            (None, None) => Lead::Bullet,
        };
        let marker = mark.copy_prefix(cols);
        let before = if k == 0 && lists == 0 { 2 } else { 1 };
        plain_iter(
            item_blocks,
            imap,
            tasks,
            task,
            cols + mark.width(),
            lists + 1,
            Some((marker, before)),
            &empty_cache,
            cfg,
            out,
        );
    }
}

/// Joins plain-text pieces with the larger of adjacent `breaks` newlines (skipping empty pieces).
pub(super) fn join_pieces(pieces: &[Piece]) -> String {
    let cap: usize = pieces.iter().map(|p| p.text.len() + 2).sum();
    let mut out = String::with_capacity(cap);
    let mut after = 0u8;
    let mut first = true;
    for p in pieces {
        if p.text.is_empty() {
            continue;
        }
        if !first {
            out.extend(std::iter::repeat_n('\n', usize::from(after.max(p.breaks[0]).max(1))));
        }
        out.push_str(&p.text);
        after = p.breaks[1];
        first = false;
    }
    out
}

/// Keyed by `(quote_block_ptr, first_task, cols, lists) -> (task_delta, outer_breaks, text)`.
pub(super) type QuotePlainCache =
    HashMap<(usize, usize, usize, u32), (usize, [u8; 2], Rc<str>), BuildHasherDefault<rune_motion::Fx>>;

enum PlainFrame<'a> {
    Blocks {
        blocks: &'a [Block],
        maps: &'a [BlockMap],
        idx: usize,
        cols: usize,
        lists: u32,
        lead: Option<(String, u8)>,
    },
    List {
        start: Option<u64>,
        items: &'a [Vec<Block>],
        item_maps: &'a [Vec<BlockMap>],
        idx: usize,
        cols: usize,
        lists: u32,
    },
}

impl Renderer<'_> {
    /// `inner`, drawn with its first list item at `tasks[first_task]`, inside `flow`'s lists.
    /// Keyed by `quote_block`'s own address and `first_task` (with `task_delta` stored, and empty
    /// quotes never cached) so empty slices never collide and `task` never rewinds.
    pub(super) fn plain_text_rc(
        &self,
        quote_block: &Block,
        inner: &[Block],
        inner_maps: &[BlockMap],
        first_task: usize,
        flow: Flow,
        quote_plain_cache: &mut QuotePlainCache,
    ) -> Rc<str> {
        if inner.is_empty() {
            return Rc::from("");
        }
        let key = (std::ptr::from_ref(quote_block).addr(), first_task, flow.cols, flow.lists);
        if let Some((_, _, cached)) = quote_plain_cache.get(&key) {
            return cached.clone();
        }
        if let [child @ Block::Quote(grand)] = inner {
            if grand.is_empty() {
                return Rc::from("");
            }
            let child_key = (std::ptr::from_ref(child).addr(), first_task, flow.cols, flow.lists);
            if let Some(&(task_delta, breaks, ref cached)) = quote_plain_cache.get(&child_key) {
                let rc = cached.clone();
                quote_plain_cache.insert(key, (task_delta, breaks, rc.clone()));
                return rc;
            }
        }
        let mut pieces = Vec::new();
        let start_task = first_task.saturating_sub(self.task_base);
        let mut task = start_task;
        plain_iter(inner, inner_maps, &self.tasks, &mut task, flow.cols, flow.lists, None, quote_plain_cache, self.cfg, &mut pieces);
        let bounds = match (pieces.first(), pieces.last()) {
            (Some(f), Some(l)) => [f.breaks[0], l.breaks[1]],
            _ => [0, 0],
        };
        let cap: usize = pieces.iter().map(|p| p.text.len() + 2).sum();
        let mut out = String::with_capacity(cap);
        let mut after = 0u8;
        for (i, p) in pieces.iter().enumerate() {
            if i > 0 {
                out.extend(std::iter::repeat_n('\n', usize::from(after.max(p.breaks[0]).max(1))));
            }
            out.push_str(&p.text);
            after = p.breaks[1];
        }
        let rc: Rc<str> = out.into();
        let task_delta = task.saturating_sub(start_task);
        quote_plain_cache.insert(key, (task_delta, bounds, rc.clone()));
        rc
    }
}

#[allow(clippy::too_many_arguments)]
fn plain_iter(
    root_blocks: &[Block],
    root_maps: &[BlockMap],
    tasks: &[Option<(TaskState, usize)>],
    task: &mut usize,
    root_cols: usize,
    root_lists: u32,
    root_lead: Option<(String, u8)>,
    cache: &QuotePlainCache,
    cfg: &Markdown,
    out: &mut Vec<Piece>,
) {
    let mut stack = vec![PlainFrame::Blocks {
        blocks: root_blocks,
        maps: root_maps,
        idx: 0,
        cols: root_cols,
        lists: root_lists,
        lead: root_lead,
    }];
    while let Some(top) = stack.last_mut() {
        match top {
            PlainFrame::Blocks { blocks, maps, idx, cols, lists, lead } => {
                let blocks_slice = *blocks;
                let maps_slice = *maps;
                if *idx >= blocks_slice.len() {
                    stack.pop();
                    continue;
                }
                let i = *idx;
                let b = &blocks_slice[i];
                let m = maps_slice.get(i);
                *idx += 1;
                let here = lead.take();
                match (b, m) {
                    (Block::Para(inl), Some(BlockMap::DeepTail { .. })) => {
                        let mut text = String::with_capacity(inl.text.len() + 16);
                        for (j, line) in inl.text.lines().enumerate() {
                            if j > 0 {
                                text.push('\n');
                            }
                            text.extend(std::iter::repeat_n(' ', *cols));
                            text.push_str(line);
                        }
                        out.push(Piece { breaks: [2, 2], text });
                    }
                    (Block::Para(inl) | Block::Heading(_, inl), _) => {
                        let text = unpadded_cow(&inl.text);
                        out.push(match here {
                            Some((mut marker, before)) => {
                                marker.push_str(&text);
                                Piece { breaks: [before, 1], text: marker }
                            }
                            None => Piece { breaks: [2, 2], text: text.into_owned() },
                        });
                    }
                    (Block::Code(s) | Block::Diff(s) | Block::Mermaid(s), _) => {
                        out.push(Piece { breaks: [2, 2], text: s.trim_end_matches('\n').to_owned() });
                    }
                    (Block::Quote(inner), map_opt) => {
                        if inner.is_empty() {
                            continue;
                        }
                        if here.is_none()
                            && let Some(&(task_delta, breaks, ref cached)) =
                                cache.get(&(std::ptr::from_ref(b).addr(), *task, *cols, *lists))
                        {
                            *task += task_delta;
                            if !cached.is_empty() {
                                out.push(Piece { breaks, text: (**cached).to_owned() });
                            }
                            continue;
                        }
                        let inner_maps = match map_opt {
                            Some(BlockMap::Quote(im, _)) => im.as_slice(),
                            _ => &[][..],
                        };
                        let (c, l) = (*cols, *lists);
                        stack.push(PlainFrame::Blocks { blocks: inner, maps: inner_maps, idx: 0, cols: c, lists: l, lead: here });
                    }
                    (Block::List { start, items }, map_opt) => {
                        let item_maps = match map_opt {
                            Some(BlockMap::List(im)) => im.as_slice(),
                            _ => &[][..],
                        };
                        let (c, l) = (*cols, *lists);
                        stack.push(PlainFrame::List { start: *start, items, item_maps, idx: 0, cols: c, lists: l });
                    }
                    (Block::Table(t), _) => {
                        let cap: usize = t
                            .head
                            .iter()
                            .chain(t.rows.iter().flatten())
                            .map(|c| c.text.len() + 1)
                            .sum();
                        let mut text = String::with_capacity(cap);
                        let mut push_row = |cells: &[Inline], first_row: bool| {
                            if !first_row {
                                text.push('\n');
                            }
                            for (ci, c) in cells.iter().enumerate() {
                                if ci > 0 {
                                    text.push('\t');
                                }
                                text.push_str(&unpadded_cow(&c.text));
                            }
                        };
                        push_row(&t.head, true);
                        for r in &t.rows {
                            push_row(r, false);
                        }
                        out.push(Piece { breaks: [1, 1], text });
                    }
                    (Block::Image { src, alt, .. }, _) => {
                        if image_shows_selectable_alt(cfg, src, alt) {
                            out.push(Piece { breaks: [1, 1], text: alt.clone() });
                        }
                    }
                    (Block::Rule, _) => {}
                }
            }
            PlainFrame::List { start, items, item_maps, idx, cols, lists } => {
                if *idx >= items.len() {
                    stack.pop();
                    continue;
                }
                let k = *idx;
                *idx += 1;
                let item_blocks = &(*items)[k];
                let imap = (*item_maps).get(k).map_or(&[][..], Vec::as_slice);
                if matches!(imap, [BlockMap::DeepTail { .. }]) {
                    *task += 1;
                    let (c, next_lists) = (*cols, *lists + 1);
                    stack.push(PlainFrame::Blocks { blocks: item_blocks, maps: imap, idx: 0, cols: c, lists: next_lists, lead: None });
                    continue;
                }
                let state = tasks.get(*task).copied().flatten().map(|(state, _)| state);
                *task += 1;
                let mark = match (state, *start) {
                    (Some(state), _) => Lead::Task(state),
                    (None, Some(n)) => Lead::Number(n.saturating_add(k as u64)),
                    (None, None) => Lead::Bullet,
                };
                let marker = mark.copy_prefix(*cols);
                let before = if k == 0 && *lists == 0 { 2 } else { 1 };
                let (next_cols, next_lists) = (*cols + mark.width(), *lists + 1);
                stack.push(PlainFrame::Blocks {
                    blocks: item_blocks,
                    maps: imap,
                    idx: 0,
                    cols: next_cols,
                    lists: next_lists,
                    lead: Some((marker, before)),
                });
            }
        }
    }
}