//! Endpoint-based plain-text and `copy_source` clipboard assembly for windowed top-level Markdown
//! blocks (`> 32` blocks), including nested windowed GFM tables, partial list/quote endpoints,
//! and `MissingImage::AltText`, without building intermediate unmounted blocks.

use rune::Family;

use super::window::{MirroredBlock, MirroredBlocks};
use crate::markdown::render::Lead;
use crate::markdown::{
    Block, BlockMap, CopySourceOwner, Inline, Markdown, MarkdownStyle, Table, TaskState, memo, plain, renderers,
    unpadded_cow,
};

const MAX_ENDPOINT_DEPTH: usize = 64;

pub(super) fn block_has_selectable_text(blk: &MirroredBlock, cfg: &Markdown) -> bool {
    !blk.skipped_empty_code && ast_has_selectable_text(&blk.block, cfg)
}

fn ast_has_selectable_text(root: &Block, cfg: &Markdown) -> bool {
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        match b {
            Block::Para(inl) | Block::Heading(_, inl) if !inl.text.is_empty() => return true,
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) if !s.is_empty() => return true,
            Block::Table(t) if t.head.iter().chain(t.rows.iter().flatten()).any(|c| !c.text.is_empty()) => return true,
            Block::Image { src, alt, .. } if plain::image_shows_selectable_alt(cfg, src, alt) => return true,
            Block::Quote(inner) => stack.extend(inner.iter().rev()),
            Block::List { items, .. } => {
                for item in items.iter().rev() {
                    stack.extend(item.iter().rev());
                }
            }
            _ => {}
        }
    }
    false
}

/// Endpoint-based clipboard copy across unmounted top-level blocks (including nested large tables,
/// partial list/quote endpoints, and `MissingImage::AltText`) without building intermediate
/// unmounted blocks.
///
/// Returns `None` (falling back cleanly to Rune's built-in mounted/on-demand text collector) when:
/// - the nearest common virtual list is an inner list (e.g. a nested table's `vrows`),
/// - both endpoints lie within the same top-level block (already mounted or pinned), or
/// - caller-supplied custom rendering hooks (`emoji`, `inline_text`, `link_pill`, custom
///   `MarkdownRenderers`, or global fence renderers) are active, because those hooks can replace
///   or rewrite rendered text in ways that are not recoverable from the parsed Markdown AST alone.
pub(super) fn copy_windowed_range(
    blocks: &MirroredBlocks,
    cfg: &Markdown,
    style: &MarkdownStyle,
    copy_src: Option<&CopySourceOwner>,
    range: &rune::VirtualDocumentCopyRange,
) -> Option<String> {
    if !range.list_path().is_empty() {
        return None;
    }
    let (s, e) = (range.start(), range.end());
    let (s_idx, e_idx) = (s.row_index(), e.row_index());
    if s_idx >= blocks.len || e_idx >= blocks.len || s_idx >= e_idx {
        return None;
    }

    if cfg.copy_source {
        let copy_src = copy_src?;
        let first_sel = blocks.first_selectable_block(cfg);
        let last_sel = blocks.last_selectable_block(cfg);
        let whole = (s_idx == 0 && e_idx + 1 >= blocks.len)
            || (first_sel.is_some_and(|f| s_idx <= f) && last_sel.is_some_and(|l| e_idx >= l));
        if whole {
            return copy_src.with_str(|src| Some(src.to_owned()));
        }
        let start_byte = blocks.block(s_idx)?.start;
        let end_byte = blocks.block(e_idx + 1).map(|b| b.start);
        return copy_src.with_str(|src| {
            src.get(start_byte..end_byte.unwrap_or(src.len()))
                .map(|slice| slice.trim_end().to_owned())
        });
    }

    if cfg.emoji.is_some()
        || cfg.inline_text.is_some()
        || cfg.renderers.is_some()
        || cfg.link_pill.is_some()
        || renderers::has_any_global_renderer()
    {
        return None;
    }

    let mut pieces = Vec::new();
    let start_blk = blocks.block(s_idx)?;
    if !start_blk.skipped_empty_code {
        let ctx = EndpointCtx { tasks: &start_blk.tasks, cfg, style };
        ctx.append_start(
            &start_blk.block, &start_blk.map, 0, 0, 0, None, s.child_path(), s.byte_offset(), 0, &mut pieces,
        )?;
    }
    for i in (s_idx + 1)..e_idx {
        let blk = blocks.block(i)?;
        if !blk.skipped_empty_code {
            plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, cfg, &mut pieces);
        }
    }
    let end_blk = blocks.block(e_idx)?;
    if !end_blk.skipped_empty_code {
        let ctx = EndpointCtx { tasks: &end_blk.tasks, cfg, style };
        ctx.append_end(
            &end_blk.block, &end_blk.map, 0, 0, 0, None, e.child_path(), e.byte_offset(), 0, &mut pieces,
        )?;
    }
    let out = plain::join_pieces(&pieces);
    (!out.is_empty()).then_some(out)
}

enum TableCellPos {
    Header(usize),
    Body(usize, usize),
}

fn parse_table_cell_pos(child_path: &str) -> Option<TableCellPos> {
    let (mut is_head, mut row, mut col) = (false, None, None);
    for seg in child_path.split('/') {
        if seg == "th" {
            is_head = true;
        } else if let Some(r) = seg.strip_prefix('r').and_then(|s| s.parse::<usize>().ok()) {
            row = Some(r);
        } else if let Some(c) = seg.strip_prefix('c').and_then(|s| s.parse::<usize>().ok()) {
            col = Some(c);
        }
    }
    let c = col?;
    if is_head { Some(TableCellPos::Header(c)) } else { Some(TableCellPos::Body(row?, c)) }
}

fn push_table_cell(out: &mut String, first_in_row: &mut bool, raw: &str) {
    let clean = unpadded_cow(raw);
    if clean.is_empty() { return; }
    if !*first_in_row { out.push('\t'); }
    out.push_str(&clean);
    *first_in_row = false;
}

fn push_table_full_row(out: &mut String, cells: &[Inline]) {
    let before = out.len();
    if !out.is_empty() { out.push('\n'); }
    let mut first = true;
    for c in cells { push_table_cell(out, &mut first, &c.text); }
    if first && out.len() > before { out.truncate(before); }
}

fn append_table_start(t: &Table, child_path: &str, byte_offset: usize, out: &mut Vec<plain::Piece>) -> Option<()> {
    let mut text = String::new();
    match parse_table_cell_pos(child_path)? {
        TableCellPos::Header(sc) => {
            let tail = t.head.get(sc)?.text.get(byte_offset..)?;
            let mut first = true;
            push_table_cell(&mut text, &mut first, tail);
            for cell in t.head.iter().skip(sc + 1) { push_table_cell(&mut text, &mut first, &cell.text); }
            for row in &t.rows { push_table_full_row(&mut text, row); }
        }
        TableCellPos::Body(sr, sc) => {
            let start_row = t.rows.get(sr)?;
            let tail = start_row.get(sc)?.text.get(byte_offset..)?;
            let mut first = true;
            push_table_cell(&mut text, &mut first, tail);
            for cell in start_row.iter().skip(sc + 1) { push_table_cell(&mut text, &mut first, &cell.text); }
            for row in t.rows.iter().skip(sr + 1) { push_table_full_row(&mut text, row); }
        }
    }
    out.push(plain::Piece { breaks: [1, 1], text });
    Some(())
}

fn append_table_end(t: &Table, child_path: &str, byte_offset: usize, out: &mut Vec<plain::Piece>) -> Option<()> {
    let mut text = String::new();
    match parse_table_cell_pos(child_path)? {
        TableCellPos::Header(ec) => {
            let head = t.head.get(ec)?.text.get(..byte_offset)?;
            let mut first = true;
            for cell in t.head.iter().take(ec) { push_table_cell(&mut text, &mut first, &cell.text); }
            push_table_cell(&mut text, &mut first, head);
        }
        TableCellPos::Body(er, ec) => {
            let end_row = t.rows.get(er)?;
            let head = end_row.get(ec)?.text.get(..byte_offset)?;
            push_table_full_row(&mut text, &t.head);
            for row in t.rows.iter().take(er) { push_table_full_row(&mut text, row); }
            let before = text.len();
            if !text.is_empty() { text.push('\n'); }
            let mut first = true;
            for cell in end_row.iter().take(ec) { push_table_cell(&mut text, &mut first, &cell.text); }
            push_table_cell(&mut text, &mut first, head);
            if first && text.len() > before { text.truncate(before); }
        }
    }
    out.push(plain::Piece { breaks: [1, 1], text });
    Some(())
}

#[inline]
fn parse_diff_line(child_path: &str) -> Option<usize> {
    child_path.split('/').find_map(|seg| seg.strip_prefix('l')?.parse::<usize>().ok())
}

#[inline]
fn strip_pad_wrapper(mut path: &str) -> &str {
    while let Some(rest) = path.strip_prefix("#0/") {
        path = rest;
    }
    path
}

#[inline]
fn parse_quote_step(rel_path: &str) -> Option<(usize, &str)> {
    let p = strip_pad_wrapper(rel_path);
    let rest = p
        .strip_prefix("#1/")
        .or_else(|| p.strip_prefix("details-summary/"))
        .or_else(|| p.strip_prefix("details-body/"))?;
    let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
    Some((seg.strip_prefix('b')?.parse::<usize>().ok()?, tail))
}

#[inline]
fn parse_list_step(rel_path: &str) -> Option<(usize, usize, &str)> {
    let path = super::super::source_copy::strip_chunk_prefix(strip_pad_wrapper(rel_path));
    let (seg, rest) = path.split_once('/')?;
    let k = seg.strip_prefix('i')?.parse::<usize>().ok()?;
    let rest = rest.strip_prefix("#1/").or_else(|| rest.strip_prefix("#0/")).unwrap_or(rest);
    let (bseg, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let j = bseg.strip_prefix('b')?.parse::<usize>().ok()?;
    Some((k, j, tail))
}

#[inline]
fn list_item_lead(start: Option<u64>, k: usize, tasks: &[Option<(TaskState, usize)>], task_idx: usize) -> Lead {
    match (tasks.get(task_idx).copied().flatten().map(|(s, _)| s), start) {
        (Some(s), _) => Lead::Task(s),
        (None, Some(n)) => Lead::Number(n.saturating_add(k as u64)),
        (None, None) => Lead::Bullet,
    }
}

fn is_first_selectable_leaf(block: &Block, map: &BlockMap, rel_path: &str, cfg: &Markdown) -> bool {
    let (mut cur_b, mut cur_m, mut path) = (block, map, rel_path);
    loop {
        match (cur_b, cur_m) {
            (Block::Para(_), BlockMap::DeepTail { .. }) => {
                let p = strip_pad_wrapper(path);
                return p == "deep-tail/c0" || p.ends_with("/deep-tail/c0");
            }
            (Block::Para(_) | Block::Heading(..) | Block::Code(_) | Block::Mermaid(_), _) => return true,
            (Block::Diff(_), _) => return parse_diff_line(path) == Some(0),
            (Block::Image { src, alt, .. }, _) => return plain::image_shows_selectable_alt(cfg, src, alt),
            (Block::Table(t), _) => {
                let first_head = t.head.iter().position(|c| !c.text.is_empty());
                return match parse_table_cell_pos(path) {
                    Some(TableCellPos::Header(c)) => Some(c) == first_head,
                    Some(TableCellPos::Body(0, c)) if first_head.is_none() => {
                        t.rows.first().and_then(|r| r.iter().position(|x| !x.text.is_empty())) == Some(c)
                    }
                    _ => false,
                };
            }
            (Block::Quote(inner), m) => {
                let Some((idx, tail)) = parse_quote_step(path) else { return false };
                if Some(idx) != inner.iter().position(|b| ast_has_selectable_text(b, cfg)) { return false; }
                cur_b = &inner[idx];
                cur_m = match m { BlockMap::Quote(im, _) => im.get(idx).unwrap_or(&BlockMap::None), _ => &BlockMap::None };
                path = tail;
            }
            (Block::List { items, .. }, m) => {
                let Some((k, j, tail)) = parse_list_step(path) else { return false };
                if Some(k) != items.iter().position(|it| it.iter().any(|b| ast_has_selectable_text(b, cfg)))
                    || Some(j) != items[k].iter().position(|b| ast_has_selectable_text(b, cfg))
                {
                    return false;
                }
                cur_b = &items[k][j];
                cur_m = match m { BlockMap::List(im) => im.get(k).and_then(|v| v.get(j)).unwrap_or(&BlockMap::None), _ => &BlockMap::None };
                path = tail;
            }
            (Block::Rule, _) => return false,
        }
    }
}

fn is_last_selectable_leaf_end(block: &Block, map: &BlockMap, rel_path: &str, byte_offset: usize, cfg: &Markdown) -> bool {
    let (mut cur_b, mut cur_m, mut path) = (block, map, rel_path);
    loop {
        match (cur_b, cur_m) {
            (Block::Para(inl), BlockMap::DeepTail { .. }) => {
                let p = strip_pad_wrapper(path);
                return inl.text.len() <= 32 * 1024
                    && (p == "deep-tail/c0" || p.ends_with("/deep-tail/c0"))
                    && byte_offset >= inl.text.len();
            }
            (Block::Para(inl) | Block::Heading(_, inl), _) => return byte_offset >= inl.text.len(),
            (Block::Code(s) | Block::Mermaid(s), _) => return byte_offset >= s.len(),
            (Block::Image { src, alt, .. }, _) => {
                return plain::image_shows_selectable_alt(cfg, src, alt) && byte_offset >= alt.len();
            }
            (Block::Diff(src), _) => {
                let last_n = src.split('\n').count().saturating_sub(1);
                let last_line = src.split('\n').next_back().unwrap_or("");
                let last_line = last_line.strip_suffix('\r').unwrap_or(last_line);
                let expected = if last_line.is_empty() { 1 } else { last_line.len() };
                return parse_diff_line(path) == Some(last_n) && byte_offset >= expected;
            }
            (Block::Table(t), _) => {
                return match parse_table_cell_pos(path) {
                    Some(TableCellPos::Body(r, c)) => {
                        let last_r = t.rows.iter().rposition(|row| row.iter().any(|x| !x.text.is_empty()));
                        Some(r) == last_r
                            && t.rows[r].iter().rposition(|x| !x.text.is_empty()) == Some(c)
                            && byte_offset >= t.rows[r][c].text.len()
                    }
                    Some(TableCellPos::Header(c)) => {
                        !t.rows.iter().any(|row| row.iter().any(|x| !x.text.is_empty()))
                            && t.head.iter().rposition(|x| !x.text.is_empty()) == Some(c)
                            && byte_offset >= t.head[c].text.len()
                    }
                    None => false,
                };
            }
            (Block::Quote(inner), m) => {
                let Some((idx, tail)) = parse_quote_step(path) else { return false };
                if Some(idx) != inner.iter().rposition(|b| ast_has_selectable_text(b, cfg)) { return false; }
                cur_b = &inner[idx];
                cur_m = match m { BlockMap::Quote(im, _) => im.get(idx).unwrap_or(&BlockMap::None), _ => &BlockMap::None };
                path = tail;
            }
            (Block::List { items, .. }, m) => {
                let Some((k, j, tail)) = parse_list_step(path) else { return false };
                if Some(k) != items.iter().rposition(|it| it.iter().any(|b| ast_has_selectable_text(b, cfg)))
                    || Some(j) != items[k].iter().rposition(|b| ast_has_selectable_text(b, cfg))
                {
                    return false;
                }
                cur_b = &items[k][j];
                cur_m = match m { BlockMap::List(im) => im.get(k).and_then(|v| v.get(j)).unwrap_or(&BlockMap::None), _ => &BlockMap::None };
                path = tail;
            }
            (Block::Rule, _) => return false,
        }
    }
}

struct EndpointCtx<'a> {
    tasks: &'a [Option<(TaskState, usize)>],
    cfg: &'a Markdown,
    style: &'a MarkdownStyle,
}

impl EndpointCtx<'_> {
    fn emit_whole(
        &self, block: &Block, map: &BlockMap, task_at: usize, cols: usize, lists: u32,
        lead: Option<(String, u8)>, out: &mut Vec<plain::Piece>,
    ) {
        let mut t = task_at;
        plain::append_blocks_in_context(
            std::slice::from_ref(block), std::slice::from_ref(map), self.tasks, &mut t, cols, lists, lead, self.cfg, out,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn append_start(
        &self, block: &Block, map: &BlockMap, task_at: usize, cols: usize, lists: u32,
        lead: Option<(String, u8)>, rel_path: &str, byte_offset: usize, depth: usize, out: &mut Vec<plain::Piece>,
    ) -> Option<()> {
        if depth > MAX_ENDPOINT_DEPTH { return None; }
        match (block, map) {
            (Block::Para(_), BlockMap::DeepTail { .. }) | (Block::Mermaid(_), _) => {
                if byte_offset == 0 && is_first_selectable_leaf(block, map, rel_path, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, lead, out);
                    Some(())
                } else {
                    None
                }
            }
            (Block::Para(inl) | Block::Heading(_, inl), _) => {
                let clean = unpadded_cow(inl.text.get(byte_offset..)?);
                out.push(match lead {
                    Some((mut marker, before)) if byte_offset == 0 => {
                        marker.push_str(&clean);
                        plain::Piece { breaks: [before, 1], text: marker }
                    }
                    Some((_, before)) => plain::Piece { breaks: [before, 1], text: clean.into_owned() },
                    None => plain::Piece { breaks: [2, 2], text: clean.into_owned() },
                });
                Some(())
            }
            (Block::Code(code), _) => {
                if code.contains('\t') && !matches!(self.style.code_block.family, Family::Mono | Family::SystemMono) {
                    return None;
                }
                out.push(plain::Piece { breaks: [2, 2], text: code.get(byte_offset..)?.to_owned() });
                Some(())
            }
            (Block::Table(t), _) => append_table_start(t, rel_path, byte_offset, out),
            (Block::Diff(src), _) => {
                let line_idx = parse_diff_line(rel_path)?;
                let mut text = String::new();
                for (n, raw) in src.split('\n').enumerate().skip(line_idx) {
                    let clean = raw.strip_suffix('\r').unwrap_or(raw);
                    if n == line_idx {
                        text.push_str((if clean.is_empty() { " " } else { clean }).get(byte_offset..)?);
                    } else {
                        text.push('\n');
                        text.push_str(clean);
                    }
                }
                out.push(plain::Piece { breaks: [2, 2], text });
                Some(())
            }
            (Block::Image { src, alt, .. }, _) => {
                if plain::image_shows_selectable_alt(self.cfg, src, alt) {
                    out.push(plain::Piece { breaks: [1, 1], text: alt.get(byte_offset..)?.to_owned() });
                }
                Some(())
            }
            (Block::Rule, _) => Some(()),
            (Block::Quote(inner), m) => {
                if byte_offset == 0 && is_first_selectable_leaf(block, map, rel_path, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, lead, out);
                    return Some(());
                }
                let (idx, tail) = parse_quote_step(rel_path)?;
                if idx >= inner.len() { return None; }
                let inner_maps = match m { BlockMap::Quote(im, _) => im.as_slice(), _ => &[] };
                let mut task = task_at + inner[..idx].iter().map(memo::task_count).sum::<usize>();
                self.append_start(
                    &inner[idx], inner_maps.get(idx).unwrap_or(&BlockMap::None), task, cols, lists,
                    if idx == 0 { lead } else { None }, tail, byte_offset, depth + 1, out,
                )?;
                task += memo::task_count(&inner[idx]);
                if idx + 1 < inner.len() {
                    plain::append_blocks_in_context(
                        &inner[idx + 1..], inner_maps.get(idx + 1..).unwrap_or(&[]),
                        self.tasks, &mut task, cols, lists, None, self.cfg, out,
                    );
                }
                Some(())
            }
            (Block::List { start, items }, m) => {
                if byte_offset == 0 && is_first_selectable_leaf(block, map, rel_path, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, None, out);
                    return Some(());
                }
                let (k, j, tail) = parse_list_step(rel_path)?;
                if k >= items.len() || j >= items[k].len() { return None; }
                let item_maps = match m { BlockMap::List(im) => im.as_slice(), _ => &[] };
                let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                let mut task = task_at
                    + items[..k].iter().map(|it| 1 + it.iter().map(memo::task_count).sum::<usize>()).sum::<usize>();
                let mark = list_item_lead(*start, k, self.tasks, task);
                task += 1;
                let before = if k == 0 && lists == 0 { 2 } else { 1 };
                let item_lead = (!matches!(imap, [BlockMap::DeepTail { .. }])).then(|| (mark.copy_prefix(cols), before));
                let (next_cols, next_lists) = (cols + mark.width(), lists + 1);
                task += items[k][..j].iter().map(memo::task_count).sum::<usize>();
                self.append_start(
                    &items[k][j], imap.get(j).unwrap_or(&BlockMap::None), task, next_cols, next_lists,
                    if j == 0 { item_lead } else { None }, tail, byte_offset, depth + 1, out,
                )?;
                task += memo::task_count(&items[k][j]);
                if j + 1 < items[k].len() {
                    plain::append_blocks_in_context(
                        &items[k][j + 1..], imap.get(j + 1..).unwrap_or(&[]),
                        self.tasks, &mut task, next_cols, next_lists, None, self.cfg, out,
                    );
                }
                if k + 1 < items.len() {
                    plain::append_list_items_range(
                        *start, items, item_maps, (k + 1)..items.len(), self.tasks, &mut task, cols, lists, self.cfg, out,
                    );
                }
                Some(())
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn append_end(
        &self, block: &Block, map: &BlockMap, task_at: usize, cols: usize, lists: u32,
        lead: Option<(String, u8)>, rel_path: &str, byte_offset: usize, depth: usize, out: &mut Vec<plain::Piece>,
    ) -> Option<()> {
        if depth > MAX_ENDPOINT_DEPTH { return None; }
        match (block, map) {
            (Block::Para(_), BlockMap::DeepTail { .. }) | (Block::Mermaid(_), _) => {
                if is_last_selectable_leaf_end(block, map, rel_path, byte_offset, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, lead, out);
                    Some(())
                } else {
                    None
                }
            }
            (Block::Para(inl) | Block::Heading(_, inl), _) => {
                let clean = unpadded_cow(inl.text.get(..byte_offset)?);
                out.push(match lead {
                    Some((mut marker, before)) if !clean.is_empty() => {
                        marker.push_str(&clean);
                        plain::Piece { breaks: [before, 1], text: marker }
                    }
                    Some((_, before)) => plain::Piece { breaks: [before, 1], text: String::new() },
                    None => plain::Piece { breaks: [2, 2], text: clean.into_owned() },
                });
                Some(())
            }
            (Block::Code(code), _) => {
                if code.contains('\t') && !matches!(self.style.code_block.family, Family::Mono | Family::SystemMono) {
                    return None;
                }
                out.push(plain::Piece { breaks: [2, 2], text: code.get(..byte_offset)?.to_owned() });
                Some(())
            }
            (Block::Table(t), _) => append_table_end(t, rel_path, byte_offset, out),
            (Block::Diff(src), _) => {
                let line_idx = parse_diff_line(rel_path)?;
                let mut text = String::new();
                for (n, raw) in src.split('\n').enumerate().take(line_idx + 1) {
                    let clean = raw.strip_suffix('\r').unwrap_or(raw);
                    if n > 0 { text.push('\n'); }
                    if n == line_idx {
                        text.push_str((if clean.is_empty() { " " } else { clean }).get(..byte_offset)?);
                    } else {
                        text.push_str(clean);
                    }
                }
                out.push(plain::Piece { breaks: [2, 2], text });
                Some(())
            }
            (Block::Image { src, alt, .. }, _) => {
                if plain::image_shows_selectable_alt(self.cfg, src, alt) {
                    out.push(plain::Piece { breaks: [1, 1], text: alt.get(..byte_offset)?.to_owned() });
                }
                Some(())
            }
            (Block::Rule, _) => Some(()),
            (Block::Quote(inner), m) => {
                if is_last_selectable_leaf_end(block, map, rel_path, byte_offset, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, lead, out);
                    return Some(());
                }
                let (idx, tail) = parse_quote_step(rel_path)?;
                if idx >= inner.len() { return None; }
                let inner_maps = match m { BlockMap::Quote(im, _) => im.as_slice(), _ => &[] };
                let mut task = task_at;
                let end_lead = if idx > 0 {
                    plain::append_blocks_in_context(
                        &inner[..idx], inner_maps.get(..idx).unwrap_or(&[]),
                        self.tasks, &mut task, cols, lists, lead, self.cfg, out,
                    );
                    None
                } else {
                    lead
                };
                self.append_end(
                    &inner[idx], inner_maps.get(idx).unwrap_or(&BlockMap::None), task, cols, lists,
                    end_lead, tail, byte_offset, depth + 1, out,
                )
            }
            (Block::List { start, items }, m) => {
                if is_last_selectable_leaf_end(block, map, rel_path, byte_offset, self.cfg) {
                    self.emit_whole(block, map, task_at, cols, lists, None, out);
                    return Some(());
                }
                let (k, j, tail) = parse_list_step(rel_path)?;
                if k >= items.len() || j >= items[k].len() { return None; }
                let item_maps = match m { BlockMap::List(im) => im.as_slice(), _ => &[] };
                let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                let mut task = task_at;
                if k > 0 {
                    plain::append_list_items_range(*start, items, item_maps, 0..k, self.tasks, &mut task, cols, lists, self.cfg, out);
                }
                let mark = list_item_lead(*start, k, self.tasks, task);
                task += 1;
                let before = if k == 0 && lists == 0 { 2 } else { 1 };
                let item_lead = (!matches!(imap, [BlockMap::DeepTail { .. }])).then(|| (mark.copy_prefix(cols), before));
                let (next_cols, next_lists) = (cols + mark.width(), lists + 1);
                let end_lead = if j > 0 {
                    plain::append_blocks_in_context(
                        &items[k][..j], imap.get(..j).unwrap_or(&[]),
                        self.tasks, &mut task, next_cols, next_lists, item_lead, self.cfg, out,
                    );
                    None
                } else {
                    item_lead
                };
                self.append_end(
                    &items[k][j], imap.get(j).unwrap_or(&BlockMap::None), task, next_cols, next_lists,
                    end_lead, tail, byte_offset, depth + 1, out,
                )
            }
        }
    }
}