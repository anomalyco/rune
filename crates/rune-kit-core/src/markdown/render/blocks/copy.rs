//! Endpoint-based plain-text and `copy_source` clipboard assembly for windowed top-level Markdown
//! blocks (`> 32` blocks), including nested windowed GFM tables, without building intermediate
//! unmounted blocks.

use rune::Family;

use super::window::{MirroredBlock, MirroredBlocks};
use crate::markdown::{Block, BlockMap, CopySourceOwner, Inline, Markdown, MarkdownStyle, Table, plain, renderers, unpadded_cow};

pub(super) fn block_has_selectable_text(blk: &MirroredBlock) -> bool {
    if blk.skipped_empty_code {
        return false;
    }
    ast_has_selectable_text(&blk.block)
}

fn ast_has_selectable_text(root: &Block) -> bool {
    let mut stack = vec![root];
    while let Some(b) = stack.pop() {
        match b {
            Block::Para(inl) | Block::Heading(_, inl) => {
                if !inl.text.is_empty() {
                    return true;
                }
            }
            Block::Code(s) | Block::Diff(s) | Block::Mermaid(s) => {
                if !s.is_empty() {
                    return true;
                }
            }
            Block::Table(t) => {
                if t.head.iter().chain(t.rows.iter().flatten()).any(|c| !c.text.is_empty()) {
                    return true;
                }
            }
            Block::Quote(inner) => stack.extend(inner.iter().rev()),
            Block::List { items, .. } => {
                for item in items.iter().rev() {
                    stack.extend(item.iter().rev());
                }
            }
            Block::Rule | Block::Image { .. } => {}
        }
    }
    false
}

/// Endpoint-based clipboard copy across unmounted top-level blocks (and nested large tables)
/// without building intermediate unmounted blocks.
pub(super) fn copy_windowed_range(
    blocks: &MirroredBlocks,
    cfg: &Markdown,
    style: &MarkdownStyle,
    copy_src: Option<&CopySourceOwner>,
    range: &rune::VirtualDocumentCopyRange,
) -> Option<String> {
    // Only handle selections whose nearest common virtual list is `vblocks` itself.
    if !range.list_path().is_empty() {
        return None;
    }
    let s = range.start();
    let e = range.end();
    let (s_idx, e_idx) = (s.row_index(), e.row_index());
    if s_idx >= blocks.len || e_idx >= blocks.len || s_idx >= e_idx {
        return None;
    }

    if cfg.copy_source {
        let copy_src = copy_src?;
        let first_sel = blocks.first_selectable_block();
        let last_sel = blocks.last_selectable_block();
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
    append_endpoint_start(blocks.block(s_idx)?, s.child_path(), s.byte_offset(), style, &mut pieces)?;
    for i in (s_idx + 1)..e_idx {
        let blk = blocks.block(i)?;
        if blk.skipped_empty_code {
            continue;
        }
        plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, &mut pieces);
    }
    append_endpoint_end(blocks.block(e_idx)?, e.child_path(), e.byte_offset(), style, &mut pieces)?;
    let out = plain::join_pieces(&pieces);
    (!out.is_empty()).then_some(out)
}

enum TableCellPos {
    Header(usize),
    Body(usize, usize),
}

fn parse_table_cell_pos(child_path: &str) -> Option<TableCellPos> {
    let mut is_head = false;
    let mut row: Option<usize> = None;
    let mut col: Option<usize> = None;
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
    if is_head {
        Some(TableCellPos::Header(c))
    } else {
        Some(TableCellPos::Body(row?, c))
    }
}

fn push_table_cell(out: &mut String, first_in_row: &mut bool, raw: &str) {
    let clean = unpadded_cow(raw);
    if clean.is_empty() {
        return;
    }
    if !*first_in_row {
        out.push('\t');
    }
    out.push_str(&clean);
    *first_in_row = false;
}

fn push_table_full_row(out: &mut String, cells: &[Inline]) {
    let before = out.len();
    if !out.is_empty() {
        out.push('\n');
    }
    let mut first = true;
    for c in cells {
        push_table_cell(out, &mut first, &c.text);
    }
    if first && out.len() > before {
        out.truncate(before);
    }
}

fn append_table_start(t: &Table, child_path: &str, byte_offset: usize, out: &mut Vec<plain::Piece>) -> Option<()> {
    let pos = parse_table_cell_pos(child_path)?;
    let mut text = String::new();
    match pos {
        TableCellPos::Header(sc) => {
            let tail = t.head.get(sc)?.text.get(byte_offset..)?;
            let mut first = true;
            push_table_cell(&mut text, &mut first, tail);
            for cell in t.head.iter().skip(sc + 1) {
                push_table_cell(&mut text, &mut first, &cell.text);
            }
            for row in &t.rows {
                push_table_full_row(&mut text, row);
            }
        }
        TableCellPos::Body(sr, sc) => {
            let start_row = t.rows.get(sr)?;
            let tail = start_row.get(sc)?.text.get(byte_offset..)?;
            let mut first = true;
            push_table_cell(&mut text, &mut first, tail);
            for cell in start_row.iter().skip(sc + 1) {
                push_table_cell(&mut text, &mut first, &cell.text);
            }
            for row in t.rows.iter().skip(sr + 1) {
                push_table_full_row(&mut text, row);
            }
        }
    }
    out.push(plain::Piece { breaks: [1, 1], text });
    Some(())
}

fn append_table_end(t: &Table, child_path: &str, byte_offset: usize, out: &mut Vec<plain::Piece>) -> Option<()> {
    let pos = parse_table_cell_pos(child_path)?;
    let mut text = String::new();
    match pos {
        TableCellPos::Header(ec) => {
            let head = t.head.get(ec)?.text.get(..byte_offset)?;
            let mut first = true;
            for cell in t.head.iter().take(ec) {
                push_table_cell(&mut text, &mut first, &cell.text);
            }
            push_table_cell(&mut text, &mut first, head);
        }
        TableCellPos::Body(er, ec) => {
            let end_row = t.rows.get(er)?;
            let head = end_row.get(ec)?.text.get(..byte_offset)?;
            push_table_full_row(&mut text, &t.head);
            for row in t.rows.iter().take(er) {
                push_table_full_row(&mut text, row);
            }
            let before = text.len();
            if !text.is_empty() {
                text.push('\n');
            }
            let mut first = true;
            for cell in end_row.iter().take(ec) {
                push_table_cell(&mut text, &mut first, &cell.text);
            }
            push_table_cell(&mut text, &mut first, head);
            if first && text.len() > before {
                text.truncate(before);
            }
        }
    }
    out.push(plain::Piece { breaks: [1, 1], text });
    Some(())
}

fn parse_diff_line(child_path: &str) -> Option<usize> {
    child_path
        .split('/')
        .find_map(|seg| seg.strip_prefix('l')?.parse::<usize>().ok())
}

fn strip_pad_wrapper(path: &str) -> &str {
    path.strip_prefix("#0/").unwrap_or(path)
}

fn is_first_selectable_leaf(block: &Block, map: &BlockMap, rel_path: &str) -> bool {
    let mut cur_b = block;
    let mut cur_m = map;
    let mut path = strip_pad_wrapper(rel_path);
    loop {
        match (cur_b, cur_m) {
            (Block::Para(_), BlockMap::DeepTail { .. }) => {
                return path == "deep-tail/c0" || path.ends_with("/deep-tail/c0");
            }
            (Block::Para(_) | Block::Heading(..) | Block::Code(_) | Block::Mermaid(_), _) => return true,
            (Block::Diff(_), _) => return parse_diff_line(path) == Some(0),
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
                let Some(rest) = path.strip_prefix("#1/") else { return false };
                let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let Some(idx) = seg.strip_prefix('b').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(idx) != inner.iter().position(ast_has_selectable_text) {
                    return false;
                }
                cur_b = &inner[idx];
                cur_m = match m {
                    BlockMap::Quote(im) => im.get(idx).unwrap_or(&BlockMap::None),
                    _ => &BlockMap::None,
                };
                path = tail;
            }
            (Block::List { items, .. }, m) => {
                let Some((seg, rest)) = path.split_once('/') else { return false };
                let Some(k) = seg.strip_prefix('i').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(k) != items.iter().position(|it| it.iter().any(ast_has_selectable_text)) {
                    return false;
                }
                let rest = rest.strip_prefix("#1/").or_else(|| rest.strip_prefix("#0/")).unwrap_or(rest);
                let (bseg, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let Some(j) = bseg.strip_prefix('b').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(j) != items[k].iter().position(ast_has_selectable_text) {
                    return false;
                }
                cur_b = &items[k][j];
                cur_m = match m {
                    BlockMap::List(im) => im.get(k).and_then(|v| v.get(j)).unwrap_or(&BlockMap::None),
                    _ => &BlockMap::None,
                };
                path = tail;
            }
            (Block::Rule | Block::Image { .. }, _) => return false,
        }
    }
}

fn is_last_selectable_leaf_end(block: &Block, map: &BlockMap, rel_path: &str, byte_offset: usize) -> bool {
    let mut cur_b = block;
    let mut cur_m = map;
    let mut path = strip_pad_wrapper(rel_path);
    loop {
        match (cur_b, cur_m) {
            (Block::Para(inl), BlockMap::DeepTail { .. }) => {
                return inl.text.len() <= 32 * 1024
                    && (path == "deep-tail/c0" || path.ends_with("/deep-tail/c0"))
                    && byte_offset >= inl.text.len();
            }
            (Block::Para(inl) | Block::Heading(_, inl), _) => return byte_offset >= inl.text.len(),
            (Block::Code(s) | Block::Mermaid(s), _) => return byte_offset >= s.len(),
            (Block::Diff(src), _) => {
                let last_n = src.split('\n').count().saturating_sub(1);
                let last_line = src.split('\n').next_back().unwrap_or("");
                let last_line = last_line.strip_suffix('\r').unwrap_or(last_line);
                let expected_len = if last_line.is_empty() { 1 } else { last_line.len() };
                return parse_diff_line(path) == Some(last_n) && byte_offset >= expected_len;
            }
            (Block::Table(t), _) => {
                return match parse_table_cell_pos(path) {
                    Some(TableCellPos::Body(r, c)) => {
                        let last_r = t.rows.iter().rposition(|row| row.iter().any(|x| !x.text.is_empty()));
                        if Some(r) != last_r {
                            return false;
                        }
                        let last_c = t.rows[r].iter().rposition(|x| !x.text.is_empty());
                        Some(c) == last_c && byte_offset >= t.rows[r][c].text.len()
                    }
                    Some(TableCellPos::Header(c)) => {
                        if t.rows.iter().any(|row| row.iter().any(|x| !x.text.is_empty())) {
                            return false;
                        }
                        let last_c = t.head.iter().rposition(|x| !x.text.is_empty());
                        Some(c) == last_c && byte_offset >= t.head[c].text.len()
                    }
                    None => false,
                };
            }
            (Block::Quote(inner), m) => {
                let Some(rest) = path.strip_prefix("#1/") else { return false };
                let (seg, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let Some(idx) = seg.strip_prefix('b').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(idx) != inner.iter().rposition(ast_has_selectable_text) {
                    return false;
                }
                cur_b = &inner[idx];
                cur_m = match m {
                    BlockMap::Quote(im) => im.get(idx).unwrap_or(&BlockMap::None),
                    _ => &BlockMap::None,
                };
                path = tail;
            }
            (Block::List { items, .. }, m) => {
                let Some((seg, rest)) = path.split_once('/') else { return false };
                let Some(k) = seg.strip_prefix('i').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(k) != items.iter().rposition(|it| it.iter().any(ast_has_selectable_text)) {
                    return false;
                }
                let rest = rest.strip_prefix("#1/").or_else(|| rest.strip_prefix("#0/")).unwrap_or(rest);
                let (bseg, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let Some(j) = bseg.strip_prefix('b').and_then(|s| s.parse::<usize>().ok()) else { return false };
                if Some(j) != items[k].iter().rposition(ast_has_selectable_text) {
                    return false;
                }
                cur_b = &items[k][j];
                cur_m = match m {
                    BlockMap::List(im) => im.get(k).and_then(|v| v.get(j)).unwrap_or(&BlockMap::None),
                    _ => &BlockMap::None,
                };
                path = tail;
            }
            (Block::Rule | Block::Image { .. }, _) => return false,
        }
    }
}

fn append_endpoint_start(
    blk: &MirroredBlock,
    child_path: &str,
    byte_offset: usize,
    style: &MarkdownStyle,
    out: &mut Vec<plain::Piece>,
) -> Option<()> {
    if blk.skipped_empty_code {
        return Some(());
    }
    match (&blk.block, &blk.map) {
        (Block::Para(_), BlockMap::DeepTail { .. }) => {
            if byte_offset == 0 && is_first_selectable_leaf(&blk.block, &blk.map, child_path) {
                plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, out);
                Some(())
            } else {
                None
            }
        }
        (Block::Para(inl) | Block::Heading(_, inl), _) => {
            let slice = inl.text.get(byte_offset..)?;
            out.push(plain::Piece { breaks: [2, 2], text: unpadded_cow(slice).into_owned() });
            Some(())
        }
        (Block::Code(code), _) => {
            if code.contains('\t') && !matches!(style.code_block.family, Family::Mono | Family::SystemMono) {
                return None;
            }
            let slice = code.get(byte_offset..)?;
            out.push(plain::Piece { breaks: [2, 2], text: slice.to_owned() });
            Some(())
        }
        (Block::Table(t), _) => append_table_start(t, child_path, byte_offset, out),
        (Block::Diff(src), _) => {
            let line_idx = parse_diff_line(child_path)?;
            let mut text = String::new();
            for (n, raw_line) in src.split('\n').enumerate().skip(line_idx) {
                let clean = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if n == line_idx {
                    let shown = if clean.is_empty() { " " } else { clean };
                    text.push_str(shown.get(byte_offset..)?);
                } else {
                    text.push('\n');
                    text.push_str(clean);
                }
            }
            out.push(plain::Piece { breaks: [2, 2], text });
            Some(())
        }
        (Block::List { .. } | Block::Quote(_) | Block::Mermaid(_), _) => {
            if byte_offset == 0 && is_first_selectable_leaf(&blk.block, &blk.map, child_path) {
                plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, out);
                Some(())
            } else {
                None
            }
        }
        (Block::Rule | Block::Image { .. }, _) => Some(()),
    }
}

fn append_endpoint_end(
    blk: &MirroredBlock,
    child_path: &str,
    byte_offset: usize,
    style: &MarkdownStyle,
    out: &mut Vec<plain::Piece>,
) -> Option<()> {
    if blk.skipped_empty_code {
        return Some(());
    }
    match (&blk.block, &blk.map) {
        (Block::Para(_), BlockMap::DeepTail { .. }) => {
            if is_last_selectable_leaf_end(&blk.block, &blk.map, child_path, byte_offset) {
                plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, out);
                Some(())
            } else {
                None
            }
        }
        (Block::Para(inl) | Block::Heading(_, inl), _) => {
            let slice = inl.text.get(..byte_offset)?;
            out.push(plain::Piece { breaks: [2, 2], text: unpadded_cow(slice).into_owned() });
            Some(())
        }
        (Block::Code(code), _) => {
            if code.contains('\t') && !matches!(style.code_block.family, Family::Mono | Family::SystemMono) {
                return None;
            }
            let slice = code.get(..byte_offset)?;
            out.push(plain::Piece { breaks: [2, 2], text: slice.to_owned() });
            Some(())
        }
        (Block::Table(t), _) => append_table_end(t, child_path, byte_offset, out),
        (Block::Diff(src), _) => {
            let line_idx = parse_diff_line(child_path)?;
            let mut text = String::new();
            for (n, raw_line) in src.split('\n').enumerate().take(line_idx + 1) {
                let clean = raw_line.strip_suffix('\r').unwrap_or(raw_line);
                if n > 0 {
                    text.push('\n');
                }
                if n == line_idx {
                    let shown = if clean.is_empty() { " " } else { clean };
                    text.push_str(shown.get(..byte_offset)?);
                } else {
                    text.push_str(clean);
                }
            }
            out.push(plain::Piece { breaks: [2, 2], text });
            Some(())
        }
        (Block::List { .. } | Block::Quote(_) | Block::Mermaid(_), _) => {
            if is_last_selectable_leaf_end(&blk.block, &blk.map, child_path, byte_offset) {
                plain::append_block_pieces(&blk.block, &blk.map, &blk.tasks, out);
                Some(())
            } else {
                None
            }
        }
        (Block::Rule | Block::Image { .. }, _) => Some(()),
    }
}