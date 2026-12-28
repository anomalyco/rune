//! Zero-shaping block height estimation and estimate-version hashing for windowed top-level
//! Markdown block sequences (`> 32` blocks).
//!
//! Never calls `rune::text::measure` or shapes text: paragraphs, headings, code blocks, diffs,
//! lists, block quotes, rules, images, and GFM tables (reusing
//! [`crate::markdown::table::estimate_table_row_height`]) are estimated strictly from style
//! metrics, column width, character counts, and collapsed inter-block margins.

use std::hash::Hash;

use super::{caps_top_level_block, is_prose_block, list_item_gap};
use crate::markdown::memo::PairHasher;
use crate::markdown::render::{collapsed, collapsed_bottom};
use crate::markdown::table::estimate_table_row_height;
use crate::markdown::{Block, BlockMap, Markdown, MarkdownStyle, MissingImage, Table};

/// Default assumed text width (in points) when neither [`MarkdownStyle::text_width`] nor
/// [`MarkdownStyle::prose_width`] is configured.
const DEFAULT_ESTIMATE_WIDTH: f32 = 600.0;

/// Average glyph advance as a fraction of `font.size` for proportional sans prose/headings
/// (matching `table/window.rs`'s `0.52`).
const PROPORTIONAL_CHAR_EM: f32 = 0.52;
const HEADING_CHAR_EM: f32 = 0.55;
const MONO_CHAR_EM: f32 = 0.60;

/// Maximum rows directly summed when estimating a very large GFM table's total height; larger
/// tables extrapolate from a head + tail sample so estimation stays `O(1)` even for 10k-row tables.
const TABLE_EXACT_SUM_LIMIT: usize = 64;
const TABLE_SAMPLE_HEAD: usize = 32;
const TABLE_SAMPLE_TAIL: usize = 16;

/// Maximum rows scanned to approximate natural column widths for zero-shaping table estimation.
const TABLE_WIDTH_SAMPLE: usize = 24;

#[inline]
fn f32_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else { x.to_bits() }
}

/// Collapsed vertical gap above top-level block `i` given its immediately preceding non-skipped
/// top-level sibling `(prev_idx, prev_block)`.
pub(super) fn top_level_margin_top(
    cur: &Block,
    i: usize,
    prev: Option<(usize, &Block)>,
    style: &MarkdownStyle,
) -> f32 {
    if i == 0 {
        return if style.lead_heading_margin && matches!(cur, Block::Heading(..)) {
            collapsed(cur, style, 0, false).0
        } else {
            0.0
        };
    }
    let Some((prev_i, prev_b)) = prev else {
        return 0.0;
    };
    let prev_mb = collapsed_bottom(prev_b, style, prev_i, false);
    let after_heading = matches!(prev_b, Block::Heading(..));
    let (mt, _) = collapsed(cur, style, i, false);
    match cur {
        Block::Heading(..) | Block::Rule | Block::Image { .. } => mt.max(prev_mb),
        _ if after_heading => prev_mb,
        _ => mt.max(prev_mb),
    }
}

/// Available layout width (in points) for a top-level block `b` under `style`.
pub(super) fn top_level_avail_width(b: &Block, style: &MarkdownStyle) -> f32 {
    let base = style
        .text_width
        .or(style.prose_width)
        .filter(|w| w.is_finite() && *w > 0.0)
        .unwrap_or(DEFAULT_ESTIMATE_WIDTH);
    let cap_prose = caps_top_level_block(b, style);
    let cap = if is_prose_block(b) { style.prose_cap() } else { style.prose_width };
    let w = match cap.filter(|pw| cap_prose && pw.is_finite() && *pw > 0.0) {
        Some(pw) => base.min(pw),
        None => base,
    };
    w.max(60.0)
}

#[inline]
fn line_char_count(line: &str) -> usize {
    if line.is_ascii() { line.len() } else { line.chars().count() }
}

fn estimate_wrapped_lines(
    text: &str,
    font_size: f32,
    avail_w: f32,
    char_em: f32,
    wrap_anywhere: bool,
) -> f32 {
    let char_w = (font_size * char_em).max(1.0);
    let chars_per_line = (avail_w / char_w).max(1.0);
    let mut total = 0.0f32;
    for line in text.split('\n') {
        let len = line_char_count(line);
        if len == 0 || (!wrap_anywhere && line.is_ascii() && !line.contains(char::is_whitespace)) {
            total += 1.0;
        } else {
            total += (len as f32 / chars_per_line).ceil().max(1.0);
        }
    }
    total.max(1.0)
}

/// Zero-shaping height estimate for a GFM [`Table`] reusing [`estimate_table_row_height`].
fn estimate_table_height(t: &Table, avail_w: f32, cfg: &Markdown, style: &MarkdownStyle) -> f32 {
    let cols = t.align.len().max(t.head.len()).max(1);
    let font = style.table_font.unwrap_or(style.body);
    let head_font = rune::TextStyle {
        weight: style.table_head_weight.unwrap_or(style.strong_weight),
        ..font
    };
    let [px, py] = style.table_pad;
    let [hpx, hpy] = style.table_head_pad.unwrap_or(style.table_pad);
    let inset = style.table_frame.map_or(0.0, |f| f.pad);
    let inner_avail = (avail_w - 2.0 * inset).max(40.0);

    // Approximate natural column widths without text shaping from header + head sample rows.
    let mut natural = vec![0.0f32; cols];
    let col_pad = |j: usize, x: f32| if j == 0 && style.table_flush_left { x } else { 2.0 * x };
    for (j, cell) in t.head.iter().take(cols).enumerate() {
        let longest = cell.text.split('\n').map(line_char_count).max().unwrap_or(0);
        let w = longest as f32 * head_font.size * HEADING_CHAR_EM + col_pad(j, hpx);
        natural[j] = natural[j].max(w);
    }
    for row in t.rows.iter().take(TABLE_WIDTH_SAMPLE) {
        for (j, cell) in row.iter().take(cols).enumerate() {
            let longest = cell.text.split('\n').map(line_char_count).max().unwrap_or(0);
            let w = longest as f32 * font.size * PROPORTIONAL_CHAR_EM + col_pad(j, px);
            natural[j] = natural[j].max(w);
        }
    }
    let min_floor = (font.size * 2.0 + 2.0 * px).min(style.table_min_column.max(24.0));
    for w in &mut natural {
        *w = w.max(min_floor);
    }

    let total_nat: f32 = natural.iter().sum();
    let widths: Vec<f32> = if cfg.scroll_wide || total_nat <= inner_avail || total_nat <= 0.0 {
        if style.table_full_width && !cfg.scroll_wide && total_nat > 0.0 && total_nat < inner_avail {
            let scale = inner_avail / total_nat;
            natural.iter().map(|&w| w * scale).collect()
        } else {
            natural.clone()
        }
    } else {
        let scale = inner_avail / total_nat;
        natural.iter().map(|&w| (w * scale).max(min_floor.min(inner_avail / cols as f32))).collect()
    };

    // Header row height.
    let mut head_lines = 1.0f32;
    for (j, (cell, &w)) in t.head.iter().zip(&widths).enumerate() {
        let inner = (w - col_pad(j, hpx)).max(1.0);
        let nat = natural.get(j).copied().unwrap_or(0.0);
        let count: f32 = cell
            .text
            .split('\n')
            .map(|line| {
                if w >= nat || (!cfg.wrap_anywhere && line.is_ascii() && !line.contains(char::is_whitespace)) {
                    1.0
                } else {
                    (line_char_count(line) as f32 * head_font.size * HEADING_CHAR_EM / inner)
                        .ceil()
                        .max(1.0)
                }
            })
            .sum();
        head_lines = head_lines.max(count);
    }
    let head_h = head_lines * head_font.line_px() + 2.0 * hpy;

    // Body rows height via shared `estimate_table_row_height`.
    let n_rows = t.rows.len();
    let body_h = if n_rows == 0 {
        0.0
    } else if n_rows <= TABLE_EXACT_SUM_LIMIT {
        t.rows
            .iter()
            .enumerate()
            .map(|(r, cells)| {
                estimate_table_row_height(cells, &widths, &natural, style, cfg.wrap_anywhere, r > 0, 0.0)
            })
            .sum::<f32>()
    } else {
        let head_n = TABLE_SAMPLE_HEAD.min(n_rows);
        let tail_start = n_rows.saturating_sub(TABLE_SAMPLE_TAIL).max(head_n);
        let mut sample_sum = 0.0f32;
        let mut sample_count = 0usize;
        for r in 0..head_n {
            sample_sum += estimate_table_row_height(
                &t.rows[r],
                &widths,
                &natural,
                style,
                cfg.wrap_anywhere,
                r > 0,
                0.0,
            );
            sample_count += 1;
        }
        for r in tail_start..n_rows {
            sample_sum += estimate_table_row_height(
                &t.rows[r],
                &widths,
                &natural,
                style,
                cfg.wrap_anywhere,
                r > 0,
                0.0,
            );
            sample_count += 1;
        }
        if sample_count > 0 {
            sample_sum * (n_rows as f32 / sample_count as f32)
        } else {
            n_rows as f32 * (font.line_px() + 2.0 * py + 0.5)
        }
    };

    let closing_rule = if style.table_body.is_none() && style.table_outline.is_none() && style.table_frame.is_none() {
        0.5
    } else {
        0.0
    };
    head_h + body_h + 2.0 * inset + closing_rule
}

/// Iterative zero-shaping content height estimate (excluding the top-level block's own leading
/// margin `top`) for any Markdown [`Block`], using an explicit stack so deeply nested quotes/lists
/// stay `O(1)` in call stack depth.
fn estimate_block_content_height(
    root: &Block,
    root_map: &BlockMap,
    avail_w: f32,
    cfg: &Markdown,
    style: &MarkdownStyle,
) -> f32 {
    enum Work<'a> {
        Block {
            block: &'a Block,
            map: &'a BlockMap,
            avail_w: f32,
            list_depth: u32,
        },
        BlockList {
            blocks: &'a [Block],
            maps: &'a [BlockMap],
            avail_w: f32,
            in_item: bool,
            list_depth: u32,
        },
        ListItems {
            start: Option<u64>,
            items: &'a [Vec<Block>],
            item_maps: &'a [Vec<BlockMap>],
            avail_w: f32,
            list_depth: u32,
        },
    }

    const EMPTY_MAP: &BlockMap = &BlockMap::None;
    let mut total = 0.0f32;
    let mut stack = vec![Work::Block {
        block: root,
        map: root_map,
        avail_w,
        list_depth: 0,
    }];

    while let Some(item) = stack.pop() {
        match item {
            Work::Block { block, map, avail_w, list_depth } => match (block, map) {
                (Block::Para(inl), BlockMap::DeepTail { .. }) => {
                    let font = style.code_block;
                    let inner_w = (avail_w - 20.0).max(40.0);
                    let lines = estimate_wrapped_lines(&inl.text, font.size, inner_w, MONO_CHAR_EM, cfg.wrap_anywhere);
                    total += font.line_px() + 4.0 + 16.0 + 1.0 + lines * font.line_px();
                }
                (Block::Para(inl), _) => {
                    let font = if list_depth > 0 { style.list_body() } else { style.body };
                    let lines = estimate_wrapped_lines(
                        &inl.text,
                        font.size,
                        avail_w,
                        PROPORTIONAL_CHAR_EM,
                        cfg.wrap_anywhere,
                    );
                    total += lines * font.line_px();
                }
                (Block::Heading(level, inl), _) => {
                    let idx = (*level as usize).clamp(1, 6) - 1;
                    let font = style.headings[idx];
                    let lines = estimate_wrapped_lines(
                        &inl.text,
                        font.size,
                        avail_w,
                        HEADING_CHAR_EM,
                        cfg.wrap_anywhere,
                    );
                    let rule_h = style.heading_rule[idx].map_or(0.0, |(_, pad)| pad + 1.0);
                    total += lines * font.line_px() + rule_h;
                }
                (Block::Code(code), _) => {
                    let font = style.code_block;
                    let [px, py] = style.code_block_pad;
                    let lines = if cfg.scroll_wide && !cfg.wrap_code {
                        code.split('\n').count().max(1) as f32
                    } else {
                        // The card's hairline border takes no layout space (`render/code.rs`).
                        let inner_w = (avail_w - 2.0 * px).max(40.0);
                        estimate_wrapped_lines(code, font.size, inner_w, MONO_CHAR_EM, true)
                    };
                    total += lines * font.line_px() + 2.0 * py;
                }
                (Block::Diff(src), _) => {
                    let font = style.code_block;
                    let [px, py] = style.code_block_pad;
                    let inner_w = (avail_w - 2.0 * px - 1.0).max(40.0);
                    let lines = estimate_wrapped_lines(src, font.size, inner_w, MONO_CHAR_EM, cfg.wrap_anywhere);
                    total += lines * font.line_px() + 2.0 * py + 1.0;
                }
                (Block::Mermaid(src), _) => {
                    let lines = src.lines().count().clamp(4, 24) as f32;
                    let h = lines * style.code_block.line_px() + 2.0 * style.code_block_pad[1] + 1.0;
                    total += h.max(160.0);
                }
                (Block::Rule, _) => {
                    if style.rule.a > 0.0 {
                        total += 0.5;
                    }
                }
                (Block::Image { alt, .. }, _) => {
                    if cfg.images.is_some() {
                        total += 180.0;
                    } else if cfg.missing_image != MissingImage::Hidden && !alt.is_empty() {
                        total += style.body.line_px().max(16.0);
                    }
                }
                (Block::Table(t), _) => {
                    total += estimate_table_height(t, avail_w, cfg, style);
                }
                (Block::Quote(inner), map) => {
                    let inner_maps = match map {
                        BlockMap::Quote(m, _) => m.as_slice(),
                        _ => &[],
                    };
                    let inner_w = (avail_w - style.quote.width - style.quote.pad).max(40.0);
                    stack.push(Work::BlockList {
                        blocks: inner,
                        maps: inner_maps,
                        avail_w: inner_w,
                        in_item: false,
                        list_depth,
                    });
                }
                (Block::List { start, items }, map) => {
                    let item_maps = match map {
                        BlockMap::List(m) => m.as_slice(),
                        _ => &[],
                    };
                    stack.push(Work::ListItems {
                        start: *start,
                        items,
                        item_maps,
                        avail_w,
                        list_depth,
                    });
                }
            },
            Work::BlockList { blocks, maps, avail_w, in_item, list_depth } => {
                let mut prev_mb = 0.0f32;
                let mut after_heading = false;
                for (k, b) in blocks.iter().enumerate() {
                    let (mt, mb) = collapsed(b, style, k, in_item);
                    let gap = if k == 0 {
                        0.0
                    } else {
                        match b {
                            Block::Heading(..) | Block::Rule | Block::Image { .. } => mt.max(prev_mb),
                            _ if after_heading => prev_mb,
                            _ => mt.max(prev_mb),
                        }
                    };
                    total += gap;
                    prev_mb = mb;
                    after_heading = matches!(b, Block::Heading(..));
                }
                for (k, b) in blocks.iter().enumerate().rev() {
                    stack.push(Work::Block {
                        block: b,
                        map: maps.get(k).unwrap_or(EMPTY_MAP),
                        avail_w,
                        list_depth,
                    });
                }
            }
            Work::ListItems { start, items, item_maps, avail_w, list_depth } => {
                let (indent, _) = style.list_column(start, items.len(), list_depth > 0);
                let item_w = (avail_w - indent).max(40.0);
                for k in 0..items.len() {
                    total += list_item_gap(style, items, k);
                }
                for (k, item) in items.iter().enumerate().rev() {
                    let imap = item_maps.get(k).map_or(&[][..], Vec::as_slice);
                    stack.push(Work::BlockList {
                        blocks: item,
                        maps: imap,
                        avail_w: item_w,
                        in_item: true,
                        list_depth: list_depth.saturating_add(1),
                    });
                }
            }
        }
    }

    total
}

/// Zero-shaping outer height estimate (in points, including top-level collapsed margin padding)
/// for one top-level block in a windowed Markdown document.
pub(in crate::markdown) fn estimate_top_block_height(
    block: &Block,
    map: &BlockMap,
    top_margin: f32,
    skipped_empty_code: bool,
    cfg: &Markdown,
    style: &MarkdownStyle,
) -> f32 {
    if skipped_empty_code {
        return 1.0;
    }
    let avail_w = top_level_avail_width(block, style);
    let content_h = estimate_block_content_height(block, map, avail_w, cfg, style);
    let total = top_margin + content_h;
    if total.is_finite() { total.clamp(1.0, 1_000_000.0) } else { style.body.line_px().max(1.0) }
}

/// Style- and layout-only digest covering every width, font, margin, and wrapping setting that
/// [`estimate_top_block_height`] depends on (independent of `est_epoch`/`prefix_epoch` so
/// persistent per-block estimate caches stay valid across pure streaming appends and partial edits).
pub(in crate::markdown) fn style_estimates_digest(cfg: &Markdown, style: &MarkdownStyle) -> (u64, u64) {
    let mut h = PairHasher::new();
    (
        cfg.wrap_anywhere,
        cfg.word_break,
        cfg.scroll_wide,
        cfg.wrap_code,
        cfg.missing_image,
        cfg.images.is_some(),
        style.text_width.map(f32_bits),
        style.prose_width.map(f32_bits),
        style.prose_center,
        style.prose_center_wide_blocks,
        style.prose_text_width.map(f32_bits),
    )
        .hash(&mut h);
    (
        f32_bits(style.body.size),
        f32_bits(style.body.line_px()),
        style.list_item_line_height.map(f32_bits),
        style.headings.map(|f| (f32_bits(f.size), f32_bits(f.line_px()))),
        style.heading_rule.map(|r| r.map(|(_, pad)| f32_bits(pad))),
        style.lead_heading_margin,
        f32_bits(style.code_block.size),
        f32_bits(style.code_block.line_px()),
        style.code_block_pad.map(f32_bits),
        style.rule.a > 0.0,
    )
        .hash(&mut h);
    (
        style.paragraph_margin.map(f32_bits),
        style.heading_margin.map(|m| m.map(f32_bits)),
        style.image_margin.map(f32_bits),
        style.table_margin.map(f32_bits),
        style.code_margin.map(f32_bits),
        style.block_margin.map(|m| m.map(f32_bits)),
        style.list_nested_margin.map(f32_bits),
    )
        .hash(&mut h);
    (
        f32_bits(style.list_indent),
        f32_bits(style.list_gap),
        style.list_outside,
        style.list_nested.map(|n| n.map(f32_bits)),
        f32_bits(style.quote.width),
        f32_bits(style.quote.pad),
    )
        .hash(&mut h);
    let tfont = style.table_font.unwrap_or(style.body);
    (
        f32_bits(tfont.size),
        f32_bits(tfont.line_px()),
        style.table_pad.map(f32_bits),
        style.table_head_pad.map(|p| p.map(f32_bits)),
        style.table_flush_left,
        style.table_full_width,
        style.table_shrink,
        style.table_bleed,
        f32_bits(style.table_min_column),
        style.table_body.is_some(),
        style.table_frame.map(|f| f32_bits(f.pad)),
        style.table_outline.is_some(),
    )
        .hash(&mut h);
    h.finish128()
}

/// Version digest covering every width, style, layout, and content-edit input that
/// [`estimate_top_block_height`] depends on.
///
/// Stays invariant across pure streaming tail block appends (so Rune's `virtual_rows_append_only`
/// queries only newly appended suffix heights in `O(1)`), while bumping immediately on width or
/// style changes AND on same-width non-append content edits (`est_epoch`).
pub(super) fn estimates_version_digest(
    est_epoch: u64,
    prefix_epoch: u64,
    style_ver: (u64, u64),
) -> (u64, u64) {
    let mut h = PairHasher::new();
    (est_epoch, prefix_epoch, style_ver).hash(&mut h);
    h.finish128()
}