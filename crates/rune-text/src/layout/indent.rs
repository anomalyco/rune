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
    layout: &mut Layout<Ink>,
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
            layout.set_text_indent(0.0, parley::IndentOptions::default());
            layout.break_all_lines(None);
            let has_boxes = layout.inline_boxes().next().is_some();
            let box_map: Option<FxHashMap<u64, (usize, bool)>> = has_boxes.then(|| {
                layout
                    .inline_boxes()
                    .map(|b| (b.id, (b.index, b.id & PILL_BOX != 0 && b.id & 1 == 1)))
                    .collect()
            });
            let line_count = layout.len();
            let mut widths = Vec::with_capacity(line_count);
            let mut uniform: Option<f32> = None;
            let mut all_uniform = true;
            for (para_idx, line) in layout.lines().enumerate() {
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
                let m = line.metrics();
                let might_wrap = has_boxes || (m.advance - m.hanging_advance) > line0_room - 1.0;
                if !might_wrap {
                    widths.push(0.0);
                    continue;
                }
                let prefix_w = line_prefix_width(&line, text, n, box_map.as_ref());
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

/// Shaped advance (device px) of the first `n` non-isolate Unicode scalar values of unwrapped
/// paragraph `line` (plus any in-flow inline boxes within that prefix).
fn line_prefix_width(
    line: &parley::Line<'_, Ink>,
    text: &str,
    n: usize,
    box_map: Option<&FxHashMap<u64, (usize, bool)>>,
) -> f32 {
    let lr = line.text_range();
    if lr.start >= lr.end || lr.end > text.len() {
        return 0.0;
    }
    let slice = text[lr.start..lr.end].trim_end_matches(['\r', '\n']);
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
    let cutoff = lr.start + rel_end;
    if cutoff <= lr.start {
        return 0.0;
    }
    let mut sum = 0.0f32;
    for run in line.runs() {
        if crate::is_hidden_size(run.font_size()) {
            continue;
        }
        for cl in run.clusters() {
            if cl.is_hard_line_break() {
                continue;
            }
            if cl.text_range().start < cutoff {
                sum += cl.advance();
            }
        }
    }
    if let Some(map) = box_map {
        for item in line.items() {
            if let PositionedLayoutItem::InlineBox(ib) = item
                && ib.kind == parley::InlineBoxKind::InFlow
                && let Some(&(idx, is_trailing_pill)) = map.get(&ib.id)
            {
                let inside = if is_trailing_pill {
                    idx > lr.start && idx <= cutoff
                } else {
                    idx < cutoff
                };
                if inside {
                    sum += ib.width;
                }
            }
        }
    }
    if sum.is_finite() { sum.clamp(0.0, 1e7) } else { 0.0 }
}

#[cfg(test)]
#[path = "hanging_indent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line_layout_tests.rs"]
mod line_layout_tests;