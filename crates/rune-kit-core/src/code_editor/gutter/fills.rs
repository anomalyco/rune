//! Gutter-only line decorations ([`GutterLineFill`]) and full-bleed row-fill projection for
//! [`LineNumberGutter`](super::LineNumberGutter), [`CodeEditor`](crate::code_editor::CodeEditor),
//! and [`CodeView`](crate::code_editor::CodeView).

use rune::{Align, Color, Direction, El, LineFill, MotionIntent, Span, Spring, TextEdit, TextStyle, Transition, el, text};

use super::GutterPlan;
use super::plan::AlignedGutterLine;
use crate::Kit;

/// Diameter of a [`GutterLineFill::dot`] circular marker in logical points.
const DOT_SIZE: f32 = 5.0;

#[inline]
fn f32_hash_bits(x: f32) -> u32 {
    if x == 0.0 { 0 } else if x.is_nan() { f32::NAN.to_bits() } else { x.to_bits() }
}

/// Per-line gutter decoration over an inclusive 0-based logical line range (`start_line..=end_line`)
/// for [`LineNumberGutter`](super::LineNumberGutter),
/// [`CodeEditor`](crate::code_editor::CodeEditor), and [`CodeView`](crate::code_editor::CodeView).
///
/// Supports a full-bleed gutter background fill ([`Self::bg`]), a flush left-edge vertical bar
/// ([`Self::left_bar`]), a line-number ink override ([`Self::number_color`]), and a `5.0 × 5.0` pt
/// circular marker dot centered horizontally inside the left gutter padding and vertically on each
/// covered line's first visual subrow ([`Self::dot`]) without widening the gutter.
///
/// ```
/// # use rune::Color;
/// # use rune_kit_core::GutterLineFill;
/// let diff_add = GutterLineFill::new(2, 4)
///     .bg(Color { r: 0.1, g: 0.7, b: 0.3, a: 0.15 })
///     .left_bar(2.0, Color { r: 0.1, g: 0.8, b: 0.3, a: 1.0 });
/// let breakpoint = GutterLineFill::line(7).dot(Color { r: 0.9, g: 0.2, b: 0.2, a: 1.0 });
/// ```
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GutterLineFill {
    start_line: usize,
    end_line: usize,
    bg: Option<Color>,
    left_bar: Option<(f32, Color)>,
    number_color: Option<Color>,
    dot: Option<Color>,
}

impl std::hash::Hash for GutterLineFill {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.start_line.hash(state);
        self.end_line.hash(state);
        self.bg.hash(state);
        self.left_bar.map(|(w, c)| (f32_hash_bits(w), c)).hash(state);
        self.number_color.hash(state);
        self.dot.hash(state);
    }
}

impl GutterLineFill {
    /// Creates a gutter decoration covering inclusive 0-based logical lines
    /// `start_line..=end_line`. Reversed ranges (`start_line > end_line`) are ignored cleanly.
    pub const fn new(start_line: usize, end_line: usize) -> Self {
        Self { start_line, end_line, bg: None, left_bar: None, number_color: None, dot: None }
    }

    /// Creates a gutter decoration targeting a single 0-based logical `line`.
    pub const fn line(line: usize) -> Self {
        Self::new(line, line)
    }

    /// Full-bleed background fill behind the covered gutter lines.
    pub const fn bg(mut self, color: Color) -> Self {
        self.bg = Some(color);
        self
    }

    /// Vertical bar `width` points wide along the outer left edge of the covered gutter lines
    /// (ignored when `width` is not finite and positive).
    pub const fn left_bar(mut self, width: f32, color: Color) -> Self {
        self.left_bar = if width.is_finite() && width > 0.0 { Some((width, color)) } else { None };
        self
    }

    /// Overrides the rendered line-number ink colour on covered visible lines.
    pub const fn number_color(mut self, color: Color) -> Self {
        self.number_color = Some(color);
        self
    }

    /// Draws a `5.0 × 5.0` pt circular marker dot centered horizontally inside the gutter's left
    /// padding and vertically on each covered line's first visual subrow without adding gutter width.
    pub const fn dot(mut self, color: Color) -> Self {
        self.dot = Some(color);
        self
    }

    /// Inclusive 0-based start logical line.
    pub const fn start_line(&self) -> usize {
        self.start_line
    }

    /// Inclusive 0-based end logical line.
    pub const fn end_line(&self) -> usize {
        self.end_line
    }

    /// Background fill colour set by [`Self::bg`], if any.
    pub const fn bg_color(&self) -> Option<Color> {
        self.bg
    }

    /// Left vertical bar `(width, color)` set by [`Self::left_bar`], if any.
    pub const fn left_bar_spec(&self) -> Option<(f32, Color)> {
        self.left_bar
    }

    /// Line-number ink colour set by [`Self::number_color`], if any.
    pub const fn line_number_color(&self) -> Option<Color> {
        self.number_color
    }

    /// Marker dot colour set by [`Self::dot`], if any.
    pub const fn dot_color(&self) -> Option<Color> {
        self.dot
    }

    #[inline]
    pub(super) const fn is_visible(&self) -> bool {
        self.start_line <= self.end_line
            && (self.bg.is_some() || self.left_bar.is_some() || self.number_color.is_some() || self.dot.is_some())
    }
}

/// One visible [`LineFill`] projected onto exact [`GutterPlan`] vertical coordinates for full-bleed
/// rendering across both the gutter and code pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::code_editor) struct ProjectedRowFill {
    pub(in crate::code_editor) y: f32,
    pub(in crate::code_editor) height: f32,
    pub(in crate::code_editor) bg: Option<Color>,
    pub(in crate::code_editor) left_bar: Option<(f32, Color)>,
}

/// Maps a non-empty UTF-8 byte range `start..end` onto the inclusive 0-based logical line range
/// satisfying `line_byte_start < end && start < line_byte_end`.
fn byte_range_to_source_lines(starts: &[usize], source_len: usize, start: usize, end: usize) -> Option<(usize, usize)> {
    if starts.is_empty() || start >= end {
        return None;
    }
    let p = starts.partition_point(|&s| s <= start);
    if p == 0 {
        return None;
    }
    let first_src = p - 1;
    if p == starts.len() && start >= source_len {
        return None;
    }
    let last_excl = starts.partition_point(|&s| s < end);
    (first_src < last_excl).then(|| (first_src, last_excl - 1))
}

fn visible_index_span_bounds(plan: &GutterPlan, vis_lo: usize, vis_hi: usize) -> Option<(f32, f32)> {
    let (y0, h0, _) = plan.visible_line_bounds(vis_lo)?;
    let height = if vis_lo == vis_hi {
        h0
    } else {
        let (y1, h1, _) = plan.visible_line_bounds(vis_hi)?;
        (y1 + h1 - y0).max(0.0)
    };
    (height > 0.0 && y0.is_finite() && height.is_finite()).then_some((y0, height))
}

fn visible_span_bounds(plan: &GutterPlan, start_line: usize, end_line: usize) -> Option<(f32, f32)> {
    let (vis_lo, vis_hi) = plan.visible_range_for_source_lines(start_line, end_line)?;
    visible_index_span_bounds(plan, vis_lo, vis_hi)
}

/// Projects visible [`LineFill`] byte ranges onto visible logical line bands using pre-resolved
/// line starts and [`GutterPlan`] geometry (suppressing hidden collapsed fold bodies).
pub(in crate::code_editor) fn project_line_fills(
    fills: &[LineFill],
    starts: &[usize],
    source_len: usize,
    plan: &GutterPlan,
) -> Vec<ProjectedRowFill> {
    if fills.is_empty() || starts.is_empty() || plan.visible_line_count() == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(fills.len());
    for fill in fills {
        let r = fill.range();
        let bg = fill.bg_color();
        let left_bar = fill.left_bar_spec();
        if r.start >= r.end || (bg.is_none() && left_bar.is_none()) {
            continue;
        }
        let Some((first_src, last_src)) = byte_range_to_source_lines(starts, source_len, r.start, r.end) else {
            continue;
        };
        let Some((y, height)) = visible_span_bounds(plan, first_src, last_src) else {
            continue;
        };
        out.push(ProjectedRowFill { y, height, bg, left_bar });
    }
    out
}

/// Projects visible [`LineFill`] model byte ranges through `display_edit`'s display/conceal/preedit
/// transforms onto `display_starts` using `bounds_plan`'s display-line geometry. When
/// `collapsed_source` is `Some`, ranges falling strictly inside collapsed fold bodies are suppressed
/// against the fold-aware plan before display projection.
pub(in crate::code_editor) fn project_display_line_fills(
    fills: &[LineFill],
    display_edit: &TextEdit,
    display_starts: &[usize],
    display_len: usize,
    collapsed_source: Option<(&[usize], usize, &GutterPlan)>,
    bounds_plan: &GutterPlan,
) -> Vec<ProjectedRowFill> {
    if fills.is_empty() || display_starts.is_empty() || bounds_plan.visible_line_count() == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(fills.len());
    for fill in fills {
        let r = fill.range();
        let bg = fill.bg_color();
        let left_bar = fill.left_bar_spec();
        if r.start >= r.end || (bg.is_none() && left_bar.is_none()) {
            continue;
        }
        if let Some((src_starts, src_len, fold_plan)) = collapsed_source {
            let Some((first_src, last_src)) = byte_range_to_source_lines(src_starts, src_len, r.start, r.end) else {
                continue;
            };
            if fold_plan.visible_range_for_source_lines(first_src, last_src).is_none() {
                continue;
            }
        }
        let mapped = display_edit.map_range_to_display(r.start, r.end);
        let (Some(&(ds, _)), Some(&(_, de))) = (mapped.first(), mapped.last()) else {
            continue;
        };
        if ds >= de {
            continue;
        }
        let Some((first_row, last_row)) =
            byte_range_to_source_lines(display_starts, display_len, ds as usize, de as usize)
        else {
            continue;
        };
        let Some((y, height)) = visible_index_span_bounds(bounds_plan, first_row, last_row) else {
            continue;
        };
        out.push(ProjectedRowFill { y, height, bg, left_bar });
    }
    out
}

/// Stack-allocated UTF-8 buffer for formatting short prefixed keys and labels with decimal suffixes
/// without heap allocation or `core::fmt` overhead.
pub(super) struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: u8,
}

/// 48-byte stack buffer covering every gutter line/fill key and fallback marker label through `u64::MAX`.
pub(super) type StackKey = StackBuf<48>;

impl<const N: usize> StackBuf<N> {
    #[inline]
    pub(super) const fn new() -> Self {
        const { assert!(N <= u8::MAX as usize) };
        Self { buf: [0u8; N], len: 0 }
    }

    #[inline]
    pub(super) fn try_push_str(&mut self, s: &str) -> bool {
        let start = usize::from(self.len);
        let Some(end) = start.checked_add(s.len()) else { return false };
        if end > N {
            return false;
        }
        self.buf[start..end].copy_from_slice(s.as_bytes());
        self.len = end as u8;
        true
    }

    #[inline]
    pub(super) fn try_push_usize(&mut self, mut n: usize) -> bool {
        let mut digits = [0u8; 20];
        let mut pos = digits.len();
        loop {
            pos -= 1;
            digits[pos] = b'0' + (n % 10) as u8;
            n /= 10;
            if n == 0 {
                break;
            }
        }
        let slice = &digits[pos..];
        let start = usize::from(self.len);
        let end = start + slice.len();
        if end > N {
            return false;
        }
        self.buf[start..end].copy_from_slice(slice);
        self.len = end as u8;
        true
    }

    #[inline]
    pub(super) fn prefixed(prefix: &str, value: usize) -> Self {
        let mut out = Self::new();
        let fits = out.try_push_str(prefix) && out.try_push_usize(value);
        debug_assert!(fits, "StackBuf capacity ({N} B) exceeded for prefix {prefix:?}");
        out
    }

    #[inline]
    pub(super) fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..usize::from(self.len)])
            .expect("StackBuf only stores valid UTF-8 slices and ASCII digits")
    }
}

enum FillKey {
    Static(&'static str),
    Stack(StackKey),
}

impl FillKey {
    #[inline]
    fn resolve(table: &[&'static str; 64], prefix: &str, idx: usize) -> Self {
        match table.get(idx) {
            Some(&s) => Self::Static(s),
            None => Self::Stack(StackKey::prefixed(prefix, idx)),
        }
    }

    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Stack(buf) => buf.as_str(),
        }
    }
}

#[rustfmt::skip]
const CODE_LINE_FILL_BG_KEYS: [&str; 64] = [
    "code-line-fill-bg-0", "code-line-fill-bg-1", "code-line-fill-bg-2", "code-line-fill-bg-3",
    "code-line-fill-bg-4", "code-line-fill-bg-5", "code-line-fill-bg-6", "code-line-fill-bg-7",
    "code-line-fill-bg-8", "code-line-fill-bg-9", "code-line-fill-bg-10", "code-line-fill-bg-11",
    "code-line-fill-bg-12", "code-line-fill-bg-13", "code-line-fill-bg-14", "code-line-fill-bg-15",
    "code-line-fill-bg-16", "code-line-fill-bg-17", "code-line-fill-bg-18", "code-line-fill-bg-19",
    "code-line-fill-bg-20", "code-line-fill-bg-21", "code-line-fill-bg-22", "code-line-fill-bg-23",
    "code-line-fill-bg-24", "code-line-fill-bg-25", "code-line-fill-bg-26", "code-line-fill-bg-27",
    "code-line-fill-bg-28", "code-line-fill-bg-29", "code-line-fill-bg-30", "code-line-fill-bg-31",
    "code-line-fill-bg-32", "code-line-fill-bg-33", "code-line-fill-bg-34", "code-line-fill-bg-35",
    "code-line-fill-bg-36", "code-line-fill-bg-37", "code-line-fill-bg-38", "code-line-fill-bg-39",
    "code-line-fill-bg-40", "code-line-fill-bg-41", "code-line-fill-bg-42", "code-line-fill-bg-43",
    "code-line-fill-bg-44", "code-line-fill-bg-45", "code-line-fill-bg-46", "code-line-fill-bg-47",
    "code-line-fill-bg-48", "code-line-fill-bg-49", "code-line-fill-bg-50", "code-line-fill-bg-51",
    "code-line-fill-bg-52", "code-line-fill-bg-53", "code-line-fill-bg-54", "code-line-fill-bg-55",
    "code-line-fill-bg-56", "code-line-fill-bg-57", "code-line-fill-bg-58", "code-line-fill-bg-59",
    "code-line-fill-bg-60", "code-line-fill-bg-61", "code-line-fill-bg-62", "code-line-fill-bg-63",
];

#[inline]
fn code_line_fill_bg_key(idx: usize) -> FillKey {
    FillKey::resolve(&CODE_LINE_FILL_BG_KEYS, "code-line-fill-bg-", idx)
}

#[rustfmt::skip]
const CODE_LINE_FILL_BAR_KEYS: [&str; 64] = [
    "code-line-fill-bar-0", "code-line-fill-bar-1", "code-line-fill-bar-2", "code-line-fill-bar-3",
    "code-line-fill-bar-4", "code-line-fill-bar-5", "code-line-fill-bar-6", "code-line-fill-bar-7",
    "code-line-fill-bar-8", "code-line-fill-bar-9", "code-line-fill-bar-10", "code-line-fill-bar-11",
    "code-line-fill-bar-12", "code-line-fill-bar-13", "code-line-fill-bar-14", "code-line-fill-bar-15",
    "code-line-fill-bar-16", "code-line-fill-bar-17", "code-line-fill-bar-18", "code-line-fill-bar-19",
    "code-line-fill-bar-20", "code-line-fill-bar-21", "code-line-fill-bar-22", "code-line-fill-bar-23",
    "code-line-fill-bar-24", "code-line-fill-bar-25", "code-line-fill-bar-26", "code-line-fill-bar-27",
    "code-line-fill-bar-28", "code-line-fill-bar-29", "code-line-fill-bar-30", "code-line-fill-bar-31",
    "code-line-fill-bar-32", "code-line-fill-bar-33", "code-line-fill-bar-34", "code-line-fill-bar-35",
    "code-line-fill-bar-36", "code-line-fill-bar-37", "code-line-fill-bar-38", "code-line-fill-bar-39",
    "code-line-fill-bar-40", "code-line-fill-bar-41", "code-line-fill-bar-42", "code-line-fill-bar-43",
    "code-line-fill-bar-44", "code-line-fill-bar-45", "code-line-fill-bar-46", "code-line-fill-bar-47",
    "code-line-fill-bar-48", "code-line-fill-bar-49", "code-line-fill-bar-50", "code-line-fill-bar-51",
    "code-line-fill-bar-52", "code-line-fill-bar-53", "code-line-fill-bar-54", "code-line-fill-bar-55",
    "code-line-fill-bar-56", "code-line-fill-bar-57", "code-line-fill-bar-58", "code-line-fill-bar-59",
    "code-line-fill-bar-60", "code-line-fill-bar-61", "code-line-fill-bar-62", "code-line-fill-bar-63",
];

#[inline]
fn code_line_fill_bar_key(idx: usize) -> FillKey {
    FillKey::resolve(&CODE_LINE_FILL_BAR_KEYS, "code-line-fill-bar-", idx)
}

#[rustfmt::skip]
const GUTTER_LINE_FILL_BG_KEYS: [&str; 64] = [
    "gutter-line-fill-bg-0", "gutter-line-fill-bg-1", "gutter-line-fill-bg-2", "gutter-line-fill-bg-3",
    "gutter-line-fill-bg-4", "gutter-line-fill-bg-5", "gutter-line-fill-bg-6", "gutter-line-fill-bg-7",
    "gutter-line-fill-bg-8", "gutter-line-fill-bg-9", "gutter-line-fill-bg-10", "gutter-line-fill-bg-11",
    "gutter-line-fill-bg-12", "gutter-line-fill-bg-13", "gutter-line-fill-bg-14", "gutter-line-fill-bg-15",
    "gutter-line-fill-bg-16", "gutter-line-fill-bg-17", "gutter-line-fill-bg-18", "gutter-line-fill-bg-19",
    "gutter-line-fill-bg-20", "gutter-line-fill-bg-21", "gutter-line-fill-bg-22", "gutter-line-fill-bg-23",
    "gutter-line-fill-bg-24", "gutter-line-fill-bg-25", "gutter-line-fill-bg-26", "gutter-line-fill-bg-27",
    "gutter-line-fill-bg-28", "gutter-line-fill-bg-29", "gutter-line-fill-bg-30", "gutter-line-fill-bg-31",
    "gutter-line-fill-bg-32", "gutter-line-fill-bg-33", "gutter-line-fill-bg-34", "gutter-line-fill-bg-35",
    "gutter-line-fill-bg-36", "gutter-line-fill-bg-37", "gutter-line-fill-bg-38", "gutter-line-fill-bg-39",
    "gutter-line-fill-bg-40", "gutter-line-fill-bg-41", "gutter-line-fill-bg-42", "gutter-line-fill-bg-43",
    "gutter-line-fill-bg-44", "gutter-line-fill-bg-45", "gutter-line-fill-bg-46", "gutter-line-fill-bg-47",
    "gutter-line-fill-bg-48", "gutter-line-fill-bg-49", "gutter-line-fill-bg-50", "gutter-line-fill-bg-51",
    "gutter-line-fill-bg-52", "gutter-line-fill-bg-53", "gutter-line-fill-bg-54", "gutter-line-fill-bg-55",
    "gutter-line-fill-bg-56", "gutter-line-fill-bg-57", "gutter-line-fill-bg-58", "gutter-line-fill-bg-59",
    "gutter-line-fill-bg-60", "gutter-line-fill-bg-61", "gutter-line-fill-bg-62", "gutter-line-fill-bg-63",
];

#[inline]
fn gutter_line_fill_bg_key(idx: usize) -> FillKey {
    FillKey::resolve(&GUTTER_LINE_FILL_BG_KEYS, "gutter-line-fill-bg-", idx)
}

#[rustfmt::skip]
const GUTTER_LINE_FILL_BAR_KEYS: [&str; 64] = [
    "gutter-line-fill-bar-0", "gutter-line-fill-bar-1", "gutter-line-fill-bar-2", "gutter-line-fill-bar-3",
    "gutter-line-fill-bar-4", "gutter-line-fill-bar-5", "gutter-line-fill-bar-6", "gutter-line-fill-bar-7",
    "gutter-line-fill-bar-8", "gutter-line-fill-bar-9", "gutter-line-fill-bar-10", "gutter-line-fill-bar-11",
    "gutter-line-fill-bar-12", "gutter-line-fill-bar-13", "gutter-line-fill-bar-14", "gutter-line-fill-bar-15",
    "gutter-line-fill-bar-16", "gutter-line-fill-bar-17", "gutter-line-fill-bar-18", "gutter-line-fill-bar-19",
    "gutter-line-fill-bar-20", "gutter-line-fill-bar-21", "gutter-line-fill-bar-22", "gutter-line-fill-bar-23",
    "gutter-line-fill-bar-24", "gutter-line-fill-bar-25", "gutter-line-fill-bar-26", "gutter-line-fill-bar-27",
    "gutter-line-fill-bar-28", "gutter-line-fill-bar-29", "gutter-line-fill-bar-30", "gutter-line-fill-bar-31",
    "gutter-line-fill-bar-32", "gutter-line-fill-bar-33", "gutter-line-fill-bar-34", "gutter-line-fill-bar-35",
    "gutter-line-fill-bar-36", "gutter-line-fill-bar-37", "gutter-line-fill-bar-38", "gutter-line-fill-bar-39",
    "gutter-line-fill-bar-40", "gutter-line-fill-bar-41", "gutter-line-fill-bar-42", "gutter-line-fill-bar-43",
    "gutter-line-fill-bar-44", "gutter-line-fill-bar-45", "gutter-line-fill-bar-46", "gutter-line-fill-bar-47",
    "gutter-line-fill-bar-48", "gutter-line-fill-bar-49", "gutter-line-fill-bar-50", "gutter-line-fill-bar-51",
    "gutter-line-fill-bar-52", "gutter-line-fill-bar-53", "gutter-line-fill-bar-54", "gutter-line-fill-bar-55",
    "gutter-line-fill-bar-56", "gutter-line-fill-bar-57", "gutter-line-fill-bar-58", "gutter-line-fill-bar-59",
    "gutter-line-fill-bar-60", "gutter-line-fill-bar-61", "gutter-line-fill-bar-62", "gutter-line-fill-bar-63",
];

#[inline]
fn gutter_line_fill_bar_key(idx: usize) -> FillKey {
    FillKey::resolve(&GUTTER_LINE_FILL_BAR_KEYS, "gutter-line-fill-bar-", idx)
}

#[rustfmt::skip]
const GUTTER_LINE_FILL_DOT_KEYS: [&str; 64] = [
    "gutter-line-fill-dot-0", "gutter-line-fill-dot-1", "gutter-line-fill-dot-2", "gutter-line-fill-dot-3",
    "gutter-line-fill-dot-4", "gutter-line-fill-dot-5", "gutter-line-fill-dot-6", "gutter-line-fill-dot-7",
    "gutter-line-fill-dot-8", "gutter-line-fill-dot-9", "gutter-line-fill-dot-10", "gutter-line-fill-dot-11",
    "gutter-line-fill-dot-12", "gutter-line-fill-dot-13", "gutter-line-fill-dot-14", "gutter-line-fill-dot-15",
    "gutter-line-fill-dot-16", "gutter-line-fill-dot-17", "gutter-line-fill-dot-18", "gutter-line-fill-dot-19",
    "gutter-line-fill-dot-20", "gutter-line-fill-dot-21", "gutter-line-fill-dot-22", "gutter-line-fill-dot-23",
    "gutter-line-fill-dot-24", "gutter-line-fill-dot-25", "gutter-line-fill-dot-26", "gutter-line-fill-dot-27",
    "gutter-line-fill-dot-28", "gutter-line-fill-dot-29", "gutter-line-fill-dot-30", "gutter-line-fill-dot-31",
    "gutter-line-fill-dot-32", "gutter-line-fill-dot-33", "gutter-line-fill-dot-34", "gutter-line-fill-dot-35",
    "gutter-line-fill-dot-36", "gutter-line-fill-dot-37", "gutter-line-fill-dot-38", "gutter-line-fill-dot-39",
    "gutter-line-fill-dot-40", "gutter-line-fill-dot-41", "gutter-line-fill-dot-42", "gutter-line-fill-dot-43",
    "gutter-line-fill-dot-44", "gutter-line-fill-dot-45", "gutter-line-fill-dot-46", "gutter-line-fill-dot-47",
    "gutter-line-fill-dot-48", "gutter-line-fill-dot-49", "gutter-line-fill-dot-50", "gutter-line-fill-dot-51",
    "gutter-line-fill-dot-52", "gutter-line-fill-dot-53", "gutter-line-fill-dot-54", "gutter-line-fill-dot-55",
    "gutter-line-fill-dot-56", "gutter-line-fill-dot-57", "gutter-line-fill-dot-58", "gutter-line-fill-dot-59",
    "gutter-line-fill-dot-60", "gutter-line-fill-dot-61", "gutter-line-fill-dot-62", "gutter-line-fill-dot-63",
];

#[inline]
fn gutter_line_fill_dot_key(idx: usize) -> FillKey {
    FillKey::resolve(&GUTTER_LINE_FILL_DOT_KEYS, "gutter-line-fill-dot-", idx)
}

#[inline]
fn pinned_bg_band(key: &str, top: f32, height: f32, color: Color) -> El {
    el().key(key)
        .pin(Some(0.0), Some(top), Some(0.0), None)
        .h(height)
        .fill(color)
        .inert()
        .a11y_hidden()
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::STEP)
        .transition(Transition::none())
}

#[inline]
fn pinned_left_bar(key: &str, top: f32, width: f32, height: f32, color: Color) -> El {
    el().key(key)
        .pin(Some(0.0), Some(top), None, None)
        .w(width)
        .h(height)
        .fill(color)
        .inert()
        .a11y_hidden()
        .motion(Spring::NONE)
        .motion_intent(MotionIntent::STEP)
        .transition(Transition::none())
}

/// Builds full-bleed background bands (and outer-edge `left_bar`s when `include_left_bar` is true,
/// i.e. when the gutter is hidden) for `code-pane` in `bg -> left_bar` Z-order.
pub(in crate::code_editor) fn build_code_pane_row_fills(
    rows: &[ProjectedRowFill],
    pad_y: f32,
    include_left_bar: bool,
) -> Vec<El> {
    if rows.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(rows.len() * if include_left_bar { 2 } else { 1 });
    for (idx, row) in rows.iter().enumerate() {
        if let Some(bg) = row.bg {
            out.push(pinned_bg_band(code_line_fill_bg_key(idx).as_str(), pad_y + row.y, row.height, bg));
        }
    }
    if include_left_bar {
        for (idx, row) in rows.iter().enumerate() {
            if let Some((bar_w, color)) = row.left_bar {
                out.push(pinned_left_bar(code_line_fill_bar_key(idx).as_str(), pad_y + row.y, bar_w, row.height, color));
            }
        }
    }
    out
}

/// Builds pinned gutter background bands, outer-left vertical bars, and centered `5.0 × 5.0` pt
/// marker dots in strict `bg -> left_bar / dot` Z-order.
pub(in crate::code_editor) fn build_gutter_fills(
    plan: &GutterPlan,
    row_fills: &[ProjectedRowFill],
    gutter_fills: &[GutterLineFill],
    pad_l: f32,
    pad_y: f32,
) -> Vec<El> {
    if row_fills.is_empty() && gutter_fills.is_empty() {
        return Vec::new();
    }
    let mut cap = 0usize;
    for row in row_fills {
        cap += usize::from(row.bg.is_some()) + usize::from(row.left_bar.is_some());
    }
    for fill in gutter_fills {
        if !fill.is_visible() || (fill.bg.is_none() && fill.left_bar.is_none() && fill.dot.is_none()) {
            continue;
        }
        let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line) else {
            continue;
        };
        cap += usize::from(fill.bg.is_some()) + usize::from(fill.left_bar.is_some());
        if fill.dot.is_some() {
            cap = cap.saturating_add(vis_hi - vis_lo + 1);
        }
    }
    if cap == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(cap);
    let mut bg_idx = 0usize;
    for row in row_fills {
        if let Some(bg) = row.bg {
            out.push(pinned_bg_band(gutter_line_fill_bg_key(bg_idx).as_str(), pad_y + row.y, row.height, bg));
            bg_idx += 1;
        }
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(bg) = fill.bg else { continue };
        let Some((y, height)) = visible_span_bounds(plan, fill.start_line, fill.end_line) else {
            continue;
        };
        out.push(pinned_bg_band(gutter_line_fill_bg_key(bg_idx).as_str(), pad_y + y, height, bg));
        bg_idx += 1;
    }

    let mut bar_idx = 0usize;
    for row in row_fills {
        if let Some((bar_w, color)) = row.left_bar {
            out.push(pinned_left_bar(gutter_line_fill_bar_key(bar_idx).as_str(), pad_y + row.y, bar_w, row.height, color));
            bar_idx += 1;
        }
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some((bar_w, color)) = fill.left_bar else { continue };
        let Some((y, height)) = visible_span_bounds(plan, fill.start_line, fill.end_line) else {
            continue;
        };
        out.push(pinned_left_bar(gutter_line_fill_bar_key(bar_idx).as_str(), pad_y + y, bar_w, height, color));
        bar_idx += 1;
    }

    let dot_x = (pad_l - DOT_SIZE) * 0.5;
    let mut dot_idx = 0usize;
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(color) = fill.dot else { continue };
        let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line) else {
            continue;
        };
        for vis_idx in vis_lo..=vis_hi {
            let Some((y, _, first_subrow_h)) = plan.visible_line_bounds(vis_idx) else {
                continue;
            };
            let dot_y = pad_y + y + (first_subrow_h - DOT_SIZE) * 0.5;
            out.push(
                el().key(gutter_line_fill_dot_key(dot_idx).as_str())
                    .pin(Some(dot_x), Some(dot_y), None, None)
                    .size(DOT_SIZE, DOT_SIZE)
                    .radius(DOT_SIZE * 0.5)
                    .fill(color)
                    .inert()
                    .a11y_hidden()
                    .motion(Spring::NONE)
                    .motion_intent(MotionIntent::STEP)
                    .transition(Transition::none()),
            );
            dot_idx += 1;
        }
    }
    out
}

/// Resolves deduplicated, strictly ascending `(vis_idx, Color)` overrides combining optional
/// active-line highlighting with explicit [`GutterLineFill::number_color`] overrides (explicit
/// `number_color` overrides `active_line`, and later fills override earlier fills).
pub(in crate::code_editor) fn resolve_gutter_number_colors(
    plan: &GutterPlan,
    active_vis: Option<usize>,
    active_color: Color,
    gutter_fills: &[GutterLineFill],
) -> Vec<(usize, Color)> {
    let vis_count = plan.visible_line_count();
    let active_vis = active_vis.filter(|&v| v < vis_count);
    let mut fill_entries = 0usize;
    for fill in gutter_fills {
        if fill.is_visible()
            && fill.number_color.is_some()
            && let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line)
        {
            fill_entries = fill_entries.saturating_add(vis_hi - vis_lo + 1);
        }
    }
    if fill_entries == 0 {
        return match active_vis {
            Some(v) => vec![(v, active_color)],
            None => Vec::new(),
        };
    }
    let mut entries: Vec<(usize, usize, Color)> =
        Vec::with_capacity(fill_entries.saturating_add(usize::from(active_vis.is_some())));
    let mut seq = 0usize;
    if let Some(av) = active_vis {
        entries.push((av, seq, active_color));
        seq += 1;
    }
    for fill in gutter_fills {
        if !fill.is_visible() {
            continue;
        }
        let Some(color) = fill.number_color else { continue };
        let Some((vis_lo, vis_hi)) = plan.visible_range_for_source_lines(fill.start_line, fill.end_line) else {
            continue;
        };
        for vis_idx in vis_lo..=vis_hi {
            entries.push((vis_idx, seq, color));
        }
        seq += 1;
    }
    rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| (a.0, a.1) < (b.0, b.1));
    let mut out: Vec<(usize, Color)> = Vec::with_capacity(entries.len());
    for (vis_idx, _, color) in entries {
        if let Some(last) = out.last_mut()
            && last.0 == vis_idx
        {
            last.1 = color;
        } else {
            out.push((vis_idx, color));
        }
    }
    out
}

/// Converts sorted unique `(vis_idx, Color)` pairs into strictly ascending, non-overlapping
/// [`Span`]s over `plan.gutter_text`.
pub(in crate::code_editor) fn build_gutter_number_spans(
    plan: &GutterPlan,
    resolved: &[(usize, Color)],
) -> Vec<Span> {
    if resolved.is_empty() {
        return Vec::new();
    }
    if let &[(vis_idx, color)] = resolved
        && plan.active_vis == Some(vis_idx)
        && plan.active_num_range.start < plan.active_num_range.end
    {
        return vec![Span::new(plan.active_num_range.start, plan.active_num_range.end).color(color)];
    }
    let mut spans = Vec::with_capacity(resolved.len());
    let mut prev_end = 0usize;
    for &(vis_idx, color) in resolved {
        let Some((start, end)) = plan.visible_num_range(vis_idx) else {
            continue;
        };
        if start < end && start >= prev_end {
            spans.push(Span::new(start, end).color(color));
            prev_end = end;
        }
    }
    spans
}

/// Builds pinned right-aligned line-number elements at each visible line's measured `y` coordinate
/// when CJK/fallback font metrics inflate one or more rows above `line_px`, applying the same
/// deduplicated `number_colors` resolved for standard `gutter-numbers`.
pub(super) fn build_aligned_gutter_lines(
    k: &Kit,
    lines: &[AlignedGutterLine],
    style: TextStyle,
    pad_l: f32,
    pad_r: f32,
    pad_y: f32,
    number_colors: &[(usize, Color)],
) -> Vec<El> {
    let mut color_idx = 0usize;
    lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            while color_idx < number_colors.len() && number_colors[color_idx].0 < idx {
                color_idx += 1;
            }
            let color = if number_colors.get(color_idx).is_some_and(|&(v, _)| v == idx) {
                number_colors[color_idx].1
            } else {
                k.c.text_faint
            };
            text(format_args!("{}", line.line_number))
                .key(StackKey::prefixed("gutter-line-", idx).as_str())
                .dir(Direction::Ltr)
                .font(style)
                .align(Align::End)
                .color(color)
                .pin(Some(pad_l), Some(pad_y + line.y), Some(pad_r), None)
                .h(line.height)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP)
                .a11y_hidden()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use rune::TextStr;

    use super::{
        AlignedGutterLine, Color, FillKey, GutterLineFill, GutterPlan, Kit, ProjectedRowFill, StackBuf, StackKey,
        build_aligned_gutter_lines, build_code_pane_row_fills, build_gutter_fills, code_line_fill_bar_key,
        code_line_fill_bg_key, gutter_line_fill_bar_key, gutter_line_fill_bg_key, gutter_line_fill_dot_key,
    };

    #[test]
    fn fill_keys_match_formatted_strings() {
        for i in (0..=200).chain([1000, usize::MAX]) {
            for (got, expected) in [
                (code_line_fill_bg_key(i), format!("code-line-fill-bg-{i}")),
                (code_line_fill_bar_key(i), format!("code-line-fill-bar-{i}")),
                (gutter_line_fill_bg_key(i), format!("gutter-line-fill-bg-{i}")),
                (gutter_line_fill_bar_key(i), format!("gutter-line-fill-bar-{i}")),
                (gutter_line_fill_dot_key(i), format!("gutter-line-fill-dot-{i}")),
            ] {
                assert_eq!(got.as_str(), expected);
                assert_eq!(matches!(got, FillKey::Static(_)), i < 64, "idx={i} expected={expected}");
            }
        }
    }

    #[test]
    fn stack_buf_and_aligned_or_tall_fill_builders_match_formatted_strings() {
        let mut small = StackBuf::<8>::new();
        assert!(small.try_push_str("ab"));
        assert!(!small.try_push_str("1234567"));
        assert_eq!(small.as_str(), "ab");
        assert!(!small.try_push_str("éééé"));
        assert_eq!(small.as_str(), "ab");
        assert!(small.try_push_usize(123_456));
        assert_eq!(small.as_str(), "ab123456");
        assert!(!small.try_push_usize(0));
        assert_eq!(small.as_str(), "ab123456");
        assert_eq!(StackKey::prefixed("gutter-line-", usize::MAX).as_str(), format!("gutter-line-{}", usize::MAX));

        let k = Kit::neutral(true);
        let nums: Vec<usize> = (0..=200).chain([1000, usize::MAX]).collect();
        let aligned: Vec<AlignedGutterLine> =
            nums.iter().map(|&line_number| AlignedGutterLine { line_number, y: 0.0, height: 18.0 }).collect();
        let line_els = build_aligned_gutter_lines(&k, &aligned, k.ty.mono, 4.0, 4.0, 0.0, &[]);
        assert_eq!(line_els.len(), nums.len());
        for (idx, (el, &line_num)) in line_els.iter().zip(&nums).enumerate() {
            assert_eq!(el.key_ref(), Some(format!("gutter-line-{idx}").as_str()));
            let content = &el.text.as_deref().expect("aligned gutter line text").content;
            assert_eq!(content.as_str(), line_num.to_string());
            assert!(matches!(content, TextStr::Inline(_)), "line_num={line_num} must stay inline");
        }

        let rows = vec![
            ProjectedRowFill { y: 0.0, height: 18.0, bg: Some(Color::WHITE), left_bar: Some((2.0, Color::WHITE)) };
            201
        ];
        let pane_els = build_code_pane_row_fills(&rows, 0.0, true);
        assert_eq!(pane_els.len(), 402);
        for i in 0..=200 {
            assert_eq!(pane_els[i].key_ref(), Some(format!("code-line-fill-bg-{i}").as_str()));
            assert_eq!(pane_els[201 + i].key_ref(), Some(format!("code-line-fill-bar-{i}").as_str()));
        }

        let plan = GutterPlan { vis_count: 201, uniform_rows: Some((201, 18.0)), line_px: 18.0, ..GutterPlan::default() };
        let gutter_els = build_gutter_fills(&plan, &rows, &[GutterLineFill::new(0, 200).dot(Color::WHITE)], 8.0, 0.0);
        assert_eq!(gutter_els.len(), 603);
        for i in 0..=200 {
            assert_eq!(gutter_els[i].key_ref(), Some(format!("gutter-line-fill-bg-{i}").as_str()));
            assert_eq!(gutter_els[201 + i].key_ref(), Some(format!("gutter-line-fill-bar-{i}").as_str()));
            assert_eq!(gutter_els[402 + i].key_ref(), Some(format!("gutter-line-fill-dot-{i}").as_str()));
        }
    }
}
