//! Line-number gutter layout, soft-wrap row alignment, and active-line band geometry.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{Hash as _, Hasher as _};
use std::ops::Range;
use std::rc::Rc;

use rune::text::RichLayoutOptions;
use rune::{Align, Color, El, MotionIntent, Span, Spring, TextStyle, col, el, text};

use crate::Kit;
use crate::budget::Budget;
use crate::syntax::hash_of;

/// Horizontal padding inside the line-number gutter (left and right of the digits).
pub(super) const GUTTER_PAD_X: f32 = 10.0;

/// Maximum cached wrap-width entries per thread.
const MAX_WRAP_WIDTHS: usize = 64;
/// Byte budget for cached soft-wrap visual row counts.
const WRAP_ROWS_BUDGET: usize = 512 * 1024;

struct WrapRowsEntry {
    src: String,
    style: TextStyle,
    width_q: u32,
    wrap_anywhere: bool,
    line_count: usize,
    line_starts_hash: u64,
    rows: Rc<[usize]>,
}

thread_local! {
    static WRAP_WIDTHS: RefCell<HashMap<(u64, u64), f32>> = {
        crate::budget::register_rest_hook(rest_gutter_caches);
        RefCell::new(HashMap::new())
    };
    static WRAP_ROWS: RefCell<Budget<u64, WrapRowsEntry>> = {
        crate::budget::register_rest_hook(rest_gutter_caches);
        RefCell::new(Budget::new(WRAP_ROWS_BUDGET))
    };
}

fn rest_gutter_caches() {
    WRAP_WIDTHS.try_with(|m| {
        if let Ok(mut m) = m.try_borrow_mut() {
            m.clear();
            m.shrink_to_fit();
        }
    }).ok();
    WRAP_ROWS.try_with(|c| {
        if let Ok(mut c) = c.try_borrow_mut() {
            c.rest();
        }
    }).ok();
}

pub(super) fn cached_wrap_width(runtime_id: u64, site: u64) -> Option<f32> {
    let key = (runtime_id, site);
    WRAP_WIDTHS.with_borrow(|m| m.get(&key).copied())
}

pub(super) fn update_wrap_width(runtime_id: u64, site: u64, width: f32) -> bool {
    if !width.is_finite() || width <= 0.0 {
        return false;
    }
    let key = (runtime_id, site);
    WRAP_WIDTHS.with_borrow_mut(|m| {
        if let Some(&prev) = m.get(&key)
            && (prev - width).abs() <= 0.5
        {
            return false;
        }
        if m.len() >= MAX_WRAP_WIDTHS && !m.contains_key(&key) {
            m.clear();
        }
        m.insert(key, width);
        true
    })
}

/// Computes the outer gutter width in points for a `digits`-wide digit lane in `style`
/// (clamped to at least 1 digit) without formatting or allocating line-number text.
pub fn gutter_width_for_digits(digits: usize, style: TextStyle) -> f32 {
    const EIGHTS: &str = "88888888888888888888";
    let probe = &EIGHTS[..digits.clamp(1, EIGHTS.len())];
    let digits_w = rune::text::measure(probe, &[], style, None).0;
    (digits_w + 2.0 * GUTTER_PAD_X).ceil()
}

/// Computes the outer gutter width in points for up to `line_count` lines in `style` (minimum two
/// digits) without formatting or allocating line-number text.
///
/// Precompute this once for the total line count of a large file and pass it to
/// [`CodeView::gutter_width`](super::CodeView::gutter_width) or
/// [`LineNumberGutter::width`] so virtualized chunks share one consistent gutter lane without
/// re-measuring per chunk.
pub fn gutter_width_for_lines(line_count: usize, style: TextStyle) -> f32 {
    gutter_width_for_digits(digit_count(line_count).max(2), style)
}

pub(super) fn resolve_gutter_digits(
    first_line: usize,
    line_count: usize,
    min_digits: Option<usize>,
) -> usize {
    let first_line = first_line.max(1);
    let last_line = first_line.saturating_add(line_count.max(1) - 1);
    let natural = digit_count(last_line);
    match min_digits {
        Some(d) => d.max(1).max(natural),
        None => natural.max(2),
    }
}

pub(super) fn resolve_gutter_width(
    first_line: usize,
    line_count: usize,
    style: TextStyle,
    min_digits: Option<usize>,
    explicit_width: Option<f32>,
) -> f32 {
    match explicit_width.filter(|&w| w.is_finite() && w > 0.0) {
        Some(w) => w,
        None => gutter_width_for_digits(resolve_gutter_digits(first_line, line_count, min_digits), style),
    }
}

/// Subtle layer tint used for the active-line band across both light and dark themes.
pub(super) fn active_line_bg(k: &Kit) -> Color {
    let c = &k.c;
    c.hover.alpha(if k.dark {
        (c.hover.a * 1.1).clamp(0.05, 0.14)
    } else {
        (c.hover.a * 1.1).clamp(0.04, 0.10)
    })
}

/// Inputs controlling line-number formatting, width, and wrap measurement for [`GutterPlan`].
#[derive(Clone, Copy)]
pub(super) struct GutterOptions<'a> {
    pub(super) first_line: usize,
    pub(super) min_digits: Option<usize>,
    pub(super) explicit_width: Option<f32>,
    pub(super) active_line: Option<usize>,
    pub(super) wrap_width: Option<f32>,
    pub(super) wrap_anywhere: bool,
    pub(super) line_starts: Option<&'a [usize]>,
    pub(super) format_numbers: bool,
}

/// Geometry shared between the line-number gutter and the active-line band behind the editor.
#[derive(Default)]
pub(super) struct GutterPlan {
    pub(super) gutter_width: f32,
    pub(super) gutter_text: String,
    pub(super) active_num_range: Range<usize>,
    pub(super) active_y: f32,
    pub(super) active_h: f32,
}

impl GutterPlan {
    /// Computes gutter text (when `format_numbers` is true), digit width, soft-wrap continuation
    /// lines, and active-line bounds starting from line `1` with word wrapping.
    #[cfg(test)]
    pub(super) fn build(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        active_line: usize,
        wrap_width: Option<f32>,
        format_numbers: bool,
    ) -> GutterPlan {
        Self::build_with(
            display_text,
            line_count,
            style,
            GutterOptions {
                first_line: 1,
                min_digits: None,
                explicit_width: None,
                active_line: Some(active_line),
                wrap_width,
                wrap_anywhere: false,
                line_starts: None,
                format_numbers,
            },
        )
    }

    /// Computes gutter text (when `opts.format_numbers` is true), digit-lane width, soft-wrap
    /// continuation lines, and optional active-line bounds in a single pass.
    pub(super) fn build_with(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
    ) -> GutterPlan {
        if !opts.format_numbers && opts.active_line.is_none() {
            return GutterPlan::default();
        }
        let line_starts = opts.line_starts.filter(|s| !s.is_empty());
        let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
        let first_line = opts.first_line.max(1);
        let active_line = opts.active_line.map(|a| a.min(line_count - 1));
        let line_px = style.line_px();

        let visual_rows = opts
            .wrap_width
            .filter(|&w| w > 0.0 && w.is_finite())
            .map(|w| {
                visual_rows_per_logical_line(
                    display_text,
                    line_count,
                    style,
                    w,
                    opts.wrap_anywhere,
                    line_starts,
                )
            });

        if !opts.format_numbers {
            let (active_y, active_h) = match (active_line, visual_rows.as_deref()) {
                (Some(al), Some(rows)) => {
                    let before: usize = rows[..al].iter().sum();
                    (before as f32 * line_px, rows[al] as f32 * line_px)
                }
                (Some(al), None) => (al as f32 * line_px, line_px),
                (None, _) => (0.0, 0.0),
            };
            return GutterPlan {
                gutter_width: 0.0,
                gutter_text: String::new(),
                active_num_range: 0..0,
                active_y,
                active_h,
            };
        }

        let digits = resolve_gutter_digits(first_line, line_count, opts.min_digits);
        let gutter_width = resolve_gutter_width(
            first_line,
            line_count,
            style,
            opts.min_digits,
            opts.explicit_width,
        );
        let mut gutter_text = String::with_capacity(line_count.saturating_mul(digits + 1));
        let mut active_num_range = 0..0;
        let mut visual_row = 0usize;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;

        for i in 0..line_count {
            let rows = visual_rows.as_deref().map_or(1, |v| v[i]);
            let is_active = active_line == Some(i);
            if is_active {
                active_y = visual_row as f32 * line_px;
                active_h = rows as f32 * line_px;
            }
            let num_start = gutter_text.len();
            write!(&mut gutter_text, "{}", first_line.saturating_add(i)).ok();
            let num_end = gutter_text.len();
            if is_active {
                active_num_range = num_start..num_end;
            }
            for _ in 1..rows {
                gutter_text.push('\n');
            }
            if i + 1 < line_count {
                gutter_text.push('\n');
            }
            visual_row += rows;
        }

        GutterPlan {
            gutter_width,
            gutter_text,
            active_num_range,
            active_y,
            active_h,
        }
    }
}

/// Counts visual lines per logical line at `wrap_width` points using Parley's own line breaker,
/// cached by content, style, quantized width, wrap mode, and optional line-start offsets.
pub(super) fn visual_rows_per_logical_line(
    display_text: &str,
    line_count: usize,
    style: TextStyle,
    wrap_width: f32,
    wrap_anywhere: bool,
    line_starts: Option<&[usize]>,
) -> Rc<[usize]> {
    let line_starts = line_starts.filter(|s| !s.is_empty());
    let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
    if display_text.is_empty() {
        return Rc::from(vec![1usize; line_count]);
    }
    let width_q = (wrap_width * 2.0).round() as u32;
    let line_starts_hash = match line_starts {
        None => 0,
        Some(starts) => {
            let base = starts[0];
            let mut h = DefaultHasher::new();
            starts.len().hash(&mut h);
            for &s in starts {
                s.saturating_sub(base).hash(&mut h);
            }
            h.finish() | 1
        }
    };
    let key = hash_of((style, width_q, wrap_anywhere, line_count, line_starts_hash, display_text));
    if let Some(hit) = WRAP_ROWS.with_borrow_mut(|c| {
        c.get(&key)
            .filter(|e| {
                e.width_q == width_q
                    && e.wrap_anywhere == wrap_anywhere
                    && e.line_count == line_count
                    && e.line_starts_hash == line_starts_hash
                    && e.style == style
                    && e.src == display_text
            })
            .map(|e| e.rows.clone())
    }) {
        return hit;
    }

    let options = if wrap_anywhere {
        RichLayoutOptions::new().wrap_anywhere()
    } else {
        RichLayoutOptions::default()
    };
    let lines = rune::text::measure_lines_with(display_text, style, Some(wrap_width), options);
    let mut counts = vec![0usize; line_count];
    if !lines.is_empty() {
        let bytes = display_text.as_bytes();
        if let Some(starts) = line_starts {
            let base = starts[0];
            let last_rel = starts[starts.len() - 1].saturating_sub(base);
            let trailing_nl = bytes.last() == Some(&b'\n');
            let mut logical = 0usize;
            for (range, _) in lines {
                let start = range.start.min(bytes.len());
                if range.is_empty()
                    && start == bytes.len()
                    && trailing_nl
                    && last_rel < bytes.len()
                {
                    continue;
                }
                while logical + 1 < starts.len()
                    && starts[logical + 1].saturating_sub(base) <= start
                {
                    logical += 1;
                }
                counts[logical] += 1;
            }
        } else {
            // Walk forward once in O(len) instead of rescanning from byte 0 per visual line.
            let mut cursor = 0usize;
            let mut logical = 0usize;
            for (range, _) in lines {
                let start = range.start.min(bytes.len());
                while cursor < start {
                    if bytes[cursor] == b'\n' {
                        logical += 1;
                    }
                    cursor += 1;
                }
                if let Some(slot) = counts.get_mut(logical) {
                    *slot += 1;
                }
            }
        }
    }
    for c in &mut counts {
        if *c == 0 {
            *c = 1;
        }
    }
    let rows: Rc<[usize]> = counts.into();
    let bytes = display_text.len() + rows.len() * size_of::<usize>() + 96;
    if bytes <= WRAP_ROWS_BUDGET {
        WRAP_ROWS.with_borrow_mut(|c| {
            c.insert(
                key,
                WrapRowsEntry {
                    src: display_text.to_owned(),
                    style,
                    width_q,
                    wrap_anywhere,
                    line_count,
                    line_starts_hash,
                    rows: rows.clone(),
                },
                bytes,
            );
        });
    }
    rows
}

fn digit_count(n: usize) -> usize {
    if n < 10 { 1 } else { (n.ilog10() as usize) + 1 }
}

/// Builds the non-interactive line-number gutter column aligned row-for-row with the code pane.
pub(super) fn build_gutter(
    k: &Kit,
    plan: &GutterPlan,
    style: TextStyle,
    pad_y: f32,
    min_inner_h: f32,
    active_bg: Option<Color>,
) -> El {
    let mut numbers = text(plan.gutter_text.clone())
        .key("gutter-numbers")
        .font(style)
        .align(Align::End)
        .color(k.c.text_faint)
        .w_full();
    if active_bg.is_some() && plan.active_num_range.start < plan.active_num_range.end {
        numbers = numbers.spans(vec![
            Span::new(plan.active_num_range.start, plan.active_num_range.end).color(k.c.text_base),
        ]);
    }

    let mut gutter = col()
        .key("gutter")
        .w(plan.gutter_width)
        .min_w(plan.gutter_width)
        .min_h(min_inner_h + 2.0 * pad_y)
        .py(pad_y)
        .px(GUTTER_PAD_X)
        .fill(k.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted)
        .a11y_hidden();

    if let Some(bg) = active_bg {
        gutter = gutter.child(
            el().key("gutter-active-line")
                .pin(Some(0.0), Some(pad_y + plan.active_y), Some(0.0), None)
                .h(plan.active_h)
                .fill(bg)
                .motion(Spring::NONE)
                .motion_intent(MotionIntent::STEP),
        );
    }

    gutter.child(numbers)
}

/// A standalone right-aligned, non-selectable, accessibility-hidden line-number gutter aligned
/// row-for-row with a borrowed `&str` source slice (including wrapped and `wrap_anywhere` lines).
///
/// Pair this with a custom code element, or use [`CodeView`](super::CodeView) for a complete
/// read-only source view with built-in selectable text and syntax highlighting.
///
/// ```
/// # use rune_kit::{Kit, LineNumberGutter};
/// # let k = Kit::neutral(true);
/// drop(
///     LineNumberGutter::new("fn a() {}\nfn b() {}")
///         .first_line(4201)
///         .digits(5)
///         .build(&k),
/// );
/// ```
pub struct LineNumberGutter<'a> {
    source: &'a str,
    style: Option<TextStyle>,
    first_line: usize,
    digits: Option<usize>,
    width: Option<f32>,
    line_starts: Option<&'a [usize]>,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    active_line: Option<usize>,
    pad_y: f32,
    min_inner_height: f32,
}

impl<'a> LineNumberGutter<'a> {
    /// Creates a line-number gutter measuring `source` starting at line `1`.
    pub fn new(source: &'a str) -> Self {
        Self {
            source,
            style: None,
            first_line: 1,
            digits: None,
            width: None,
            line_starts: None,
            wrap_width: None,
            wrap_anywhere: false,
            active_line: None,
            pad_y: 0.0,
            min_inner_height: 0.0,
        }
    }

    /// Overrides the monospace text style (defaults to `k.ty.mono`).
    pub fn style(mut self, style: TextStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Sets the 1-based line number for the first logical line in `source` (clamped to `>= 1`).
    pub fn first_line(mut self, line: usize) -> Self {
        self.first_line = line.max(1);
        self
    }

    /// Sets a minimum digit-lane width in characters (clamped to `>= 1`, expands automatically if
    /// the last line in `source` requires more digits).
    pub fn digits(mut self, digits: usize) -> Self {
        self.digits = Some(digits.max(1));
        self
    }

    /// Sets an explicit outer gutter width in points (finite values `> 0.0` skip digit
    /// measurement; other values revert to automatic sizing).
    pub fn width(mut self, width: f32) -> Self {
        self.width = (width.is_finite() && width > 0.0).then_some(width);
        self
    }

    /// Supplies precomputed ascending byte offsets for each logical line in `source` (either
    /// 0-based relative to `source` or a borrowed sub-slice of a parent file's line-start index;
    /// `starts[0]` is subtracted automatically). An empty slice falls back to scanning `'\n'`.
    pub fn line_starts(mut self, starts: &'a [usize]) -> Self {
        self.line_starts = Some(starts);
        self
    }

    /// Sets the code text's wrap width in points (`None` keeps one visual row per logical line).
    pub fn wrap_width(mut self, width: Option<f32>) -> Self {
        self.wrap_width = width.filter(|&w| w.is_finite() && w > 0.0);
        self
    }

    /// Matches [`El::wrap_anywhere`](rune::El::wrap_anywhere) when measuring wrapped visual rows
    /// (`false` by default).
    pub fn wrap_anywhere(mut self, on: bool) -> Self {
        self.wrap_anywhere = on;
        self
    }

    /// Highlights the 0-based logical line index within `source`, or `None` (default).
    pub fn active_line(mut self, line: Option<usize>) -> Self {
        self.active_line = line;
        self
    }

    /// Vertical padding above and below the gutter numbers in points (`0.0` by default).
    pub fn pad_y(mut self, pad_y: f32) -> Self {
        self.pad_y = if pad_y.is_finite() { pad_y.max(0.0) } else { 0.0 };
        self
    }

    /// Minimum inner height (excluding vertical padding) in points (`0.0` by default).
    pub fn min_inner_height(mut self, h: f32) -> Self {
        self.min_inner_height = if h.is_finite() { h.max(0.0) } else { 0.0 };
        self
    }

    /// Builds the gutter element using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let style = self.style.unwrap_or(k.ty.mono);
        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let line_count = line_starts.map_or_else(
            || self.source.bytes().filter(|&b| b == b'\n').count() + 1,
            <[usize]>::len,
        );
        let plan = GutterPlan::build_with(
            self.source,
            line_count,
            style,
            GutterOptions {
                first_line: self.first_line,
                min_digits: self.digits,
                explicit_width: self.width,
                active_line: self.active_line,
                wrap_width: self.wrap_width,
                wrap_anywhere: self.wrap_anywhere,
                line_starts,
                format_numbers: true,
            },
        );
        let active_bg = self.active_line.map(|_| active_line_bg(k));
        build_gutter(k, &plan, style, self.pad_y, self.min_inner_height, active_bg)
    }
}

#[cfg(test)]
mod wrap_rows_rest_tests {
    use super::*;

    #[test]
    fn wrap_rows_registers_rest_hook_without_touching_wrap_widths() {
        std::thread::spawn(|| {
            fn view(show: &bool, _: &mut rune::Cx<bool>) -> El {
                if *show {
                    let k = Kit::neutral(true);
                    LineNumberGutter::new("alpha beta gamma delta epsilon zeta eta theta")
                        .wrap_width(Some(40.0))
                        .build(&k)
                } else {
                    el()
                }
            }

            let mut rt = rune::Runtime::new(true, view, (200.0, 120.0), rune::Env::new(true, 1.0));
            rt.frame(0.0);
            assert!(
                WRAP_ROWS.with_borrow(|c| c.bytes()) > 0,
                "expected LineNumberGutter wrap measurement to populate WRAP_ROWS"
            );

            // Advance one commit without the gutter so WRAP_ROWS entries are stale, then rest.
            rt.update(|show, _| *show = false);
            rt.frame(0.0);
            rt.rest();
            assert_eq!(
                WRAP_ROWS.with_borrow(|c| c.bytes()),
                0,
                "WRAP_ROWS must rest even when WRAP_WIDTHS was never touched first"
            );

            // Initializing WRAP_WIDTHS afterward remains idempotent and rests both caches.
            assert!(update_wrap_width(1, 1, 120.0));
            rt.update(|show, _| *show = true);
            rt.frame(0.0);
            assert!(WRAP_ROWS.with_borrow(|c| c.bytes()) > 0);
            rt.update(|show, _| *show = false);
            rt.frame(0.0);
            rt.rest();
            assert_eq!(WRAP_ROWS.with_borrow(|c| c.bytes()), 0);
            assert_eq!(cached_wrap_width(1, 1), None);
        })
        .join()
        .unwrap();
    }
}
