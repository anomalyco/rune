//! First-line and continuation-line hanging indentation resolution for line breaking.

use crate::*;

/// Continuation-line hanging indent for wrapped paragraphs (`El::hanging_indent`,
/// `El::hanging_indent_chars`).
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum HangingIndent {
    /// No hanging indent: continuation lines start flush at the inline-start edge.
    #[default]
    None,
    /// Indent every wrapped continuation line inward by a fixed width in points (`> 0.0`).
    Points(f32),
    /// Indent every wrapped continuation line of a paragraph by the shaped advance of that
    /// paragraph's first `n` Unicode scalar values (`> 0`).
    Chars(u32),
}

impl HangingIndent {
    /// Converts a point width into a [`HangingIndent`]. Non-finite values return `None` (ignored);
    /// zero or negative values return `Some(HangingIndent::None)` (clearing any hanging indent).
    #[inline]
    pub fn points(points: f32) -> Option<Self> {
        if !points.is_finite() {
            None
        } else if points <= 0.0 {
            Some(Self::None)
        } else {
            Some(Self::Points(points))
        }
    }

    /// Converts a character count into a [`HangingIndent`]. Zero clears any hanging indent.
    #[inline]
    pub fn chars(chars: usize) -> Self {
        if chars == 0 {
            Self::None
        } else {
            Self::Chars(chars.min(u32::MAX as usize) as u32)
        }
    }

    #[inline]
    pub const fn is_none(self) -> bool {
        matches!(self, Self::None)
    }

    /// Canonical `(tag, bits)` representation for layout cache hashing.
    #[inline]
    pub fn hash_bits(self) -> (u8, u32) {
        match self {
            Self::None => (0, 0),
            Self::Points(pt) if pt.is_finite() && pt > 0.0 => (1, pt.to_bits()),
            Self::Points(_) => (0, 0),
            Self::Chars(n) if n > 0 => (2, n),
            Self::Chars(_) => (0, 0),
        }
    }
}

/// Per-source-line horizontal layout override for multi-line text and editable text fields
/// (`El::line_layouts`).
///
/// Entries are indexed by zero-based `\n`-delimited source line; lines beyond the supplied slice
/// use [`LineLayout::default()`] (zero offsets, soft-wrapping enabled).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LineLayout {
    /// Horizontal offset in logical points for the first visual line (may be negative for gutter
    /// outdents). Mirrors from the inline-start edge in right-to-left text.
    pub first_line_x: f32,
    /// Horizontal offset in logical points for wrapped continuation lines (visual lines >= 1).
    /// Mirrors from the inline-start edge in right-to-left text.
    pub wrap_x: f32,
    /// When `true`, this source line does not soft-wrap and may overflow horizontally.
    pub nowrap: bool,
}

impl LineLayout {
    /// Returns a copy with non-finite offsets replaced by `0.0` and `-0.0` canonicalised to `0.0`.
    #[inline]
    pub fn normalized(self) -> Self {
        let norm = |v: f32| if !v.is_finite() || v == 0.0 { 0.0 } else { v };
        Self { first_line_x: norm(self.first_line_x), wrap_x: norm(self.wrap_x), nowrap: self.nowrap }
    }

    /// Whether this entry matches [`LineLayout::default()`] (treating non-finite and `-0.0` as `0.0`).
    #[inline]
    pub fn is_default(self) -> bool {
        let n = self.normalized();
        n.first_line_x == 0.0 && n.wrap_x == 0.0 && !n.nowrap
    }

    /// Whether either horizontal offset is finite and strictly negative (gutter outdent).
    #[inline]
    pub fn has_negative_offset(self) -> bool {
        (self.first_line_x.is_finite() && self.first_line_x < 0.0)
            || (self.wrap_x.is_finite() && self.wrap_x < 0.0)
    }

    /// Canonical bit representation for layout cache hashing and equality.
    #[inline]
    pub fn hash_bits(self) -> (u32, u32, bool) {
        let n = self.normalized();
        (n.first_line_x.to_bits(), n.wrap_x.to_bits(), n.nowrap)
    }
}

/// Drops trailing default [`LineLayout`] entries so empty and all-default slices key identically.
#[doc(hidden)]
#[inline]
pub fn trim_line_layouts(layouts: &[LineLayout]) -> &[LineLayout] {
    let mut end = layouts.len();
    while end > 0 && layouts[end - 1].is_default() {
        end -= 1;
    }
    &layouts[..end]
}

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
/// in-flow inline boxes inside that prefix); when all wrapping paragraphs share the same width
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
        HangingIndent::Chars(n) => {
            let n = n as usize;
            let has_boxes = !shaped.inline_boxes.is_empty();
            let para_ranges = crate::paragraph_ranges(text);
            let mut widths = Vec::with_capacity(para_ranges.len());
            let mut uniform: Option<f32> = None;
            let mut all_uniform = true;
            for (para_idx, &(p_start, p_end)) in para_ranges.iter().enumerate() {
                let blk = blocks.get(para_idx).copied().unwrap_or(crate::Block::Paragraph);
                let digits = if blk == crate::Block::Code && code_block.line_numbers {
                    if code_block.digits_override > 0 {
                        code_block.digits_override
                    } else {
                        crate::code_run_digits(blocks, para_idx)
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
                let (para_adv, prefix_w) = shaped_paragraph_prefix_width(shaped, text, p_start, p_end, n);
                let might_wrap = has_boxes || para_adv > line0_room - 1.0;
                if !might_wrap {
                    widths.push(0.0);
                    continue;
                }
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
) -> (f32, f32) {
    if p_start >= p_end || p_end > text.len() {
        return (0.0, 0.0);
    }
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
    for sb in shaped.inline_boxes.iter() {
        let ib = sb.inline_box;
        if ib.kind != crate::engine::InlineBoxKind::InFlow {
            continue;
        }
        let is_trailing_pill = ib.id & PILL_BOX != 0 && ib.id & 1 == 1;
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