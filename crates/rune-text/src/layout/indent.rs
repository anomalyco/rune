//! First-line and continuation-line hanging indentation resolution for line breaking.

use crate::*;

pub use rune_text_types::spec::{HangingIndent, LineLayout, trim_line_layouts};

/// Normalized [`LineLayout`] for source line `para_idx` (`Default` past `layouts.len()`).
#[inline]
pub(crate) fn line_layout_at(layouts: &[LineLayout], para_idx: usize) -> LineLayout {
    layouts.get(para_idx).copied().unwrap_or_default().normalized()
}

/// Canonical bit-equality of two [`LineLayout`] slices ignoring trailing defaults and `-0.0`/`NaN`.
#[inline]
pub(crate) fn same_line_layouts(a: &[LineLayout], b: &[LineLayout]) -> bool {
    let (a, b) = (trim_line_layouts(a), trim_line_layouts(b));
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.hash_bits() == y.hash_bits())
}

/// Resolves per-visual-line horizontal origin and wrap width in device px.
/// Returns `(line_x, line_max, nowrap)`.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(crate) fn resolve_line_box(
    line_layouts: &[LineLayout],
    para_idx: usize,
    line_in_para: usize,
    blk_indent: f32,
    right_pad: f32,
    extra_hang: f32,
    is_rtl: bool,
    scale: f32,
    max_width: Option<f32>,
    layout_max: f32,
) -> (f32, f32, bool) {
    let ll = line_layout_at(line_layouts, para_idx);
    let ll_px = indent_px(if line_in_para == 0 { ll.first_line_x } else { ll.wrap_x }, scale);
    let total_extra = extra_hang + ll_px;
    let line_x = blk_indent + if is_rtl { 0.0 } else { total_extra };
    let line_max = if total_extra != 0.0 || ll.nowrap {
        // Negative offsets widen available advance past `layout_max` so the opposite edge stays aligned.
        max_width.map_or(f32::MAX, |w| (w - blk_indent - right_pad - total_extra).max(0.0))
    } else {
        max_width.map_or(f32::MAX, |w| (w - blk_indent - right_pad).max(1.0)).min(layout_max)
    };
    (line_x, line_max, ll.nowrap)
}

/// First-line `text_indent` in whole device pixels (finite and clamped to keep layout arithmetic
/// finite even for huge inputs).
pub(crate) fn indent_px(text_indent: f32, scale: f32) -> f32 {
    if text_indent == 0.0 || !text_indent.is_finite() {
        0.0
    } else {
        (text_indent * scale).clamp(-1e7, 1e7).round()
    }
}

/// Continuation-line hanging indent resolved into device pixels for a layout break pass.
pub(crate) enum ResolvedHanging {
    None,
    /// Same continuation-line indent (`> 0.0` device px) for every wrapping paragraph.
    Uniform(f32),
    /// Per-paragraph continuation-line indent (`>= 0.0` device px), indexed by `para_idx`.
    PerParagraph(Vec<f32>),
}

impl ResolvedHanging {
    #[inline]
    pub(crate) fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    #[inline]
    pub(crate) fn uniform(&self) -> Option<f32> {
        match *self {
            Self::Uniform(h) => Some(h),
            _ => None,
        }
    }

    #[inline]
    pub(crate) fn for_para(&self, para_idx: usize) -> f32 {
        match self {
            Self::None => 0.0,
            Self::Uniform(h) => *h,
            Self::PerParagraph(v) => v.get(para_idx).copied().unwrap_or(0.0),
        }
    }
}

/// Resolves `hanging` into device-pixel continuation indents for `layout`.
///
/// Unwrapped layouts (`max_width.is_none()`) cannot soft-wrap and therefore have no continuation
/// lines. For [`HangingIndent::Chars`], performs one unwrapped line pass to measure the shaped
/// advance of each wrapping paragraph's first `n` non-isolate Unicode scalar values (plus any
/// in-flow inline boxes inside that prefix); [`HangingIndent::LeadingWhitespace`] measures the
/// paragraph's leading spaces and tabs plus `extra_cols` more scalar values the same way, clamped
/// to half the first line's room; when all wrapping paragraphs share the same width
/// (such as single-paragraph text or fixed-pitch logs), simplifies to [`ResolvedHanging::Uniform`]
/// so Parley's native hanging-indent path applies directly.
#[allow(clippy::too_many_arguments)]
pub(crate) fn resolve_hanging(
    shaped: &crate::engine::ShapedParagraph,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: HangingIndent,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
) -> ResolvedHanging {
    let Some(w) = max_width else {
        return ResolvedHanging::None;
    };
    match hanging {
        HangingIndent::None => ResolvedHanging::None,
        HangingIndent::Points(pt) => {
            let px = indent_px(pt, scale).max(0.0);
            if px > 0.0 {
                ResolvedHanging::Uniform(px)
            } else {
                ResolvedHanging::None
            }
        }
        HangingIndent::Chars(0) => ResolvedHanging::None,
        HangingIndent::Chars(n) => resolve_prefix_hanging(
            shaped, text, blocks, code_block, first_indent, line_layouts, font_size, scale, w,
            |_| n as usize,
            false,
        ),
        HangingIndent::LeadingWhitespace { extra_cols } => resolve_prefix_hanging(
            shaped, text, blocks, code_block, first_indent, line_layouts, font_size, scale, w,
            |para| leading_whitespace_chars(para.as_bytes()) + usize::from(extra_cols),
            true,
        ),
    }
}

/// Number of leading `' '` / `'\t'` bytes in a source line.
#[inline]
pub(crate) fn leading_whitespace_chars(line: &[u8]) -> usize {
    line.iter().take_while(|&&b| b == b' ' || b == b'\t').count()
}

/// Per-paragraph prefix-advance hanging indent: `prefix_chars` picks each paragraph's prefix
/// length from its text, and `half_clamp` caps it at half the paragraph's first-line room.
#[allow(clippy::too_many_arguments)]
fn resolve_prefix_hanging(
    shaped: &crate::engine::ShapedParagraph,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    w: f32,
    prefix_chars: impl Fn(&str) -> usize,
    half_clamp: bool,
) -> ResolvedHanging {
    let has_boxes = !shaped.inline_boxes.is_empty();
    let para_ranges = crate::paragraph_ranges(text);
    let mut widths = Vec::with_capacity(para_ranges.len());
    let mut uniform: Option<f32> = None;
    let mut all_uniform = true;
    let mut cursor = PrefixSweepCursor::new(shaped, para_ranges.len() > 1);
    let mut code_run_end = 0usize;
    let mut code_run_digits_cached = 0u8;
    for (para_idx, &(p_start, p_end)) in para_ranges.iter().enumerate() {
        let blk = blocks.get(para_idx).copied().unwrap_or(crate::Block::Paragraph);
        let digits = if blk == crate::Block::Code && code_block.line_numbers {
            if code_block.digits_override > 0 {
                code_block.digits_override
            } else {
                if para_idx >= code_run_end {
                    let mut end = para_idx + 1;
                    while end < blocks.len() && blocks[end] == crate::Block::Code {
                        end += 1;
                    }
                    code_run_end = end;
                    code_run_digits_cached = crate::code_run_digits(blocks, para_idx);
                }
                code_run_digits_cached
            }
        } else {
            0
        };
        let ll = line_layout_at(line_layouts, para_idx);
        if ll.nowrap {
            widths.push(0.0);
            continue;
        }
        let [blk_indent, right_pad] = blk.pad_px_with(font_size, scale, code_block, digits);
        let line0_indent = (if para_idx == 0 { first_indent } else { 0.0 }) + indent_px(ll.first_line_x, scale);
        let line0_room = (w - blk_indent - right_pad - line0_indent).max(0.0);
        let n = prefix_chars(text.get(p_start..p_end).unwrap_or(""));
        let (para_adv, prefix_w) =
            shaped_paragraph_prefix_width(shaped, text, p_start, p_end, n, &mut cursor);
        let might_wrap = has_boxes || para_adv > line0_room - 1.0;
        if !might_wrap {
            widths.push(0.0);
            continue;
        }
        let prefix_w = if half_clamp { prefix_w.min(line0_room * 0.5) } else { prefix_w };
        widths.push(prefix_w);
        match uniform {
            None => uniform = Some(prefix_w),
            Some(u) if (prefix_w - u).abs() > 1e-3 => all_uniform = false,
            Some(_) => {}
        }
    }
    match uniform {
        None => ResolvedHanging::None,
        Some(u) if all_uniform => {
            if u > 0.0 {
                ResolvedHanging::Uniform(u)
            } else {
                ResolvedHanging::None
            }
        }
        Some(_) => ResolvedHanging::PerParagraph(widths),
    }
}

/// Monotonic sweep cursor keeping multi-paragraph prefix-width measurement `O(N + R + B + P)`.
struct PrefixSweepCursor {
    runs_ordered: bool,
    boxes_ordered: bool,
    run_idx: usize,
    cluster_idx: usize,
    box_idx: usize,
    prev_start: usize,
}

impl PrefixSweepCursor {
    fn new(shaped: &crate::engine::ShapedParagraph, multi_para: bool) -> Self {
        let runs_ordered = multi_para
            && shaped.runs.windows(2).all(|w| w[0].byte_range().end <= w[1].byte_range().start)
            && shaped.clusters.windows(2).all(|w| w[0].byte_start <= w[1].byte_start);
        let boxes_ordered = multi_para
            && shaped
                .inline_boxes
                .windows(2)
                .all(|w| w[0].inline_box.index <= w[1].inline_box.index);
        Self { runs_ordered, boxes_ordered, run_idx: 0, cluster_idx: 0, box_idx: 0, prev_start: 0 }
    }
}

/// Computes `(trimmed_paragraph_advance, prefix_advance)` directly over [`ShapedParagraph`]
/// without a dummy Stage-2 break pass.
fn shaped_paragraph_prefix_width(
    shaped: &crate::engine::ShapedParagraph,
    text: &str,
    p_start: usize,
    p_end: usize,
    n: usize,
    cursor: &mut PrefixSweepCursor,
) -> (f32, f32) {
    if p_start >= p_end || p_end > text.len() {
        return (0.0, 0.0);
    }
    if p_start < cursor.prev_start {
        cursor.run_idx = 0;
        cursor.cluster_idx = 0;
        cursor.box_idx = 0;
    }
    cursor.prev_start = p_start;
    let slice = text[p_start..p_end].trim_end_matches(['\r', '\n']);
    let mut count = 0usize;
    let mut rel_end = slice.len();
    for (bi, ch) in slice.char_indices() {
        if matches!(ch, '\u{2066}'..='\u{2069}') {
            continue;
        }
        if count == n {
            rel_end = bi;
            break;
        }
        count += 1;
    }
    let cutoff = p_start + rel_end;
    let mut total = 0.0f32;
    let mut trailing_ws = 0.0f32;
    let mut prefix = 0.0f32;

    if cursor.runs_ordered {
        while cursor.run_idx < shaped.runs.len()
            && shaped.runs[cursor.run_idx].byte_range().end <= p_start
        {
            cursor.run_idx += 1;
            cursor.cluster_idx = 0;
        }
        let mut ri = cursor.run_idx;
        while ri < shaped.runs.len() {
            let run = &shaped.runs[ri];
            let rr = run.byte_range();
            if rr.start >= p_end {
                break;
            }
            let cr = run.cluster_range();
            let hidden = crate::is_hidden_size(run.font_size);
            let mut ci = if ri == cursor.run_idx {
                cursor.cluster_idx.clamp(cr.start, cr.end)
            } else {
                cr.start
            };
            while ci < cr.end && (shaped.clusters[ci].byte_start as usize) < p_start {
                ci += 1;
            }
            if ri == cursor.run_idx {
                cursor.cluster_idx = ci;
            }
            while ci < cr.end {
                let cl = shaped.clusters[ci];
                let bs = cl.byte_start as usize;
                if bs >= p_end {
                    break;
                }
                if !cl.is_hard_line_break() {
                    let adv = cl.advance;
                    total += adv;
                    if cl.whitespace().is_whitespace() {
                        trailing_ws += adv;
                    } else {
                        trailing_ws = 0.0;
                    }
                    if !hidden && bs < cutoff {
                        prefix += adv;
                    }
                }
                ci += 1;
            }
            if rr.end > p_end {
                cursor.run_idx = ri;
                cursor.cluster_idx = ci;
                break;
            }
            ri += 1;
        }
    } else {
        for run in shaped.runs.iter() {
            let rr = run.byte_range();
            if rr.end <= p_start || rr.start >= p_end {
                continue;
            }
            let hidden = crate::is_hidden_size(run.font_size);
            for ci in run.cluster_range() {
                let cl = shaped.clusters[ci];
                if cl.is_hard_line_break() {
                    continue;
                }
                let bs = cl.byte_start as usize;
                if bs < p_start || bs >= p_end {
                    continue;
                }
                let adv = cl.advance;
                total += adv;
                if cl.whitespace().is_whitespace() {
                    trailing_ws += adv;
                } else {
                    trailing_ws = 0.0;
                }
                if !hidden && bs < cutoff {
                    prefix += adv;
                }
            }
        }
    }
    let boxes = if cursor.boxes_ordered {
        while cursor.box_idx < shaped.inline_boxes.len()
            && shaped.inline_boxes[cursor.box_idx].inline_box.index < p_start
        {
            cursor.box_idx += 1;
        }
        &shaped.inline_boxes[cursor.box_idx..]
    } else {
        shaped.inline_boxes.as_slice()
    };
    for sb in boxes {
        let ib = sb.inline_box;
        if cursor.boxes_ordered && ib.index > p_end {
            break;
        }
        if ib.kind != crate::engine::InlineBoxKind::InFlow {
            continue;
        }
        let is_trailing_pill = ib.id & (PILL_BOX | SPAN_BOX) != 0 && ib.id & 1 == 1;
        let in_para = if is_trailing_pill {
            ib.index > p_start && ib.index <= p_end
        } else {
            ib.index >= p_start && ib.index < p_end
        };
        if !in_para {
            continue;
        }
        total += ib.width;
        trailing_ws = 0.0;
        let inside = if is_trailing_pill {
            ib.index > p_start && ib.index <= cutoff
        } else {
            ib.index < cutoff
        };
        if inside {
            prefix += ib.width;
        }
    }
    let trimmed = (total - trailing_ws).max(0.0);
    let clamped = if prefix.is_finite() { prefix.clamp(0.0, 1e7) } else { 0.0 };
    (trimmed, clamped)
}

#[cfg(test)]
#[path = "hanging_indent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line_layout_tests.rs"]
mod line_layout_tests;
