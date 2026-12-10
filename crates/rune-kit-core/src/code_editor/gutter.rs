//! Line-number gutter layout, soft-wrap row alignment, and active-line band geometry.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::fmt::Write as _;
use std::hash::{BuildHasherDefault, Hash as _, Hasher as _};
use std::ops::Range;
use std::rc::Rc;

use rune::text::RichLayoutOptions;
use rune::{Align, Color, El, MotionIntent, Span, Spring, TextStyle, Tx, col, el, text};

use super::fold::{
    FOLD_LANE_WIDTH, FoldMap, FoldMarker, FoldRange, FoldToggleFn, build_fold_controls,
    erase_fold_toggle, map_source_to_display_byte, resolve_line_starts,
};
use crate::Kit;
use crate::budget::Budget;
use crate::syntax::hash_of;

/// Horizontal padding inside the line-number gutter (left and right of the digits).
pub(super) const GUTTER_PAD_X: f32 = 10.0;

/// Maximum cached wrap-width entries per runtime.
const MAX_WRAP_WIDTHS: usize = 64;
/// Byte budget for cached soft-wrap visual row counts per runtime.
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

pub(crate) struct GutterCaches {
    wrap_widths: HashMap<u64, f32, BuildHasherDefault<rune_motion::Fx>>,
    wrap_rows: Budget<u64, WrapRowsEntry>,
}

impl GutterCaches {
    fn new() -> Self {
        Self { wrap_widths: HashMap::default(), wrap_rows: Budget::per_runtime(WRAP_ROWS_BUDGET) }
    }

    fn rest(&mut self, commit_gen: u64) {
        self.wrap_widths.clear();
        self.wrap_widths.shrink_to_fit();
        self.wrap_rows.rest_at(commit_gen);
    }

    pub(crate) fn wrap_width(&self, site: u64) -> Option<f32> {
        self.wrap_widths.get(&site).copied()
    }

    pub(crate) fn update_wrap_width(&mut self, site: u64, width: f32) -> bool {
        if !width.is_finite() || width <= 0.0 {
            return false;
        }
        let at_cap = self.wrap_widths.len() >= MAX_WRAP_WIDTHS;
        match self.wrap_widths.entry(site) {
            std::collections::hash_map::Entry::Occupied(mut occ) => {
                if (*occ.get() - width).abs() <= 0.5 {
                    return false;
                }
                *occ.get_mut() = width;
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(width);
                } else {
                    drop(vac);
                    self.wrap_widths.clear();
                    self.wrap_widths.insert(site, width);
                }
            }
        }
        true
    }

    #[cfg(test)]
    pub(crate) fn wrap_rows_bytes(&self) -> usize {
        self.wrap_rows.bytes()
    }
}

pub(crate) fn gutter_caches_slot() -> Rc<RefCell<GutterCaches>> {
    rune::runtime_slot(GutterCaches::new, Some(GutterCaches::rest))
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

pub(super) fn resolve_gutter_width_with_folds(
    first_line: usize,
    line_count: usize,
    style: TextStyle,
    min_digits: Option<usize>,
    explicit_width: Option<f32>,
    has_folds: bool,
) -> f32 {
    match explicit_width.filter(|&w| w.is_finite() && w > 0.0) {
        Some(w) => w,
        None => {
            let base = gutter_width_for_digits(
                resolve_gutter_digits(first_line, line_count, min_digits),
                style,
            );
            if has_folds { base + FOLD_LANE_WIDTH } else { base }
        }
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
    pub(super) has_folds: bool,
    pub(super) fold_markers: Vec<FoldMarker>,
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
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn build_with(
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
    ) -> GutterPlan {
        Self::build_with_folds(display_text, display_text, line_count, style, opts, None)
    }

    /// Like [`Self::build_with`], projecting collapsed [`FoldMap`] lines out of `display_text`
    /// while preserving original 1-based source line numbers and recording aligned fold markers.
    pub(super) fn build_with_folds(
        authored_source: &str,
        display_text: &str,
        line_count: usize,
        style: TextStyle,
        opts: GutterOptions<'_>,
        folds: Option<&FoldMap>,
    ) -> GutterPlan {
        if !opts.format_numbers && opts.active_line.is_none() {
            return GutterPlan::default();
        }
        let folds = folds.filter(|f| f.has_folds());
        let has_folds = folds.is_some();
        let line_starts = opts.line_starts.filter(|s| !s.is_empty());
        let line_count = line_starts.map_or(line_count, <[usize]>::len).max(1);
        let first_line = opts.first_line.max(1);
        let line_px = style.line_px();

        let vis_sources: Option<Vec<usize>> = folds.map(FoldMap::visible_source_lines);
        let vis_count = vis_sources.as_ref().map_or(line_count, Vec::len).max(1);
        let active_vis = opts.active_line.map(|a| {
            let clamped = a.min(line_count - 1);
            folds.map_or(clamped, |f| f.source_to_visible_line(clamped)).min(vis_count - 1)
        });

        let projected_starts: Option<Vec<usize>> = match (folds, line_starts, vis_sources.as_ref()) {
            (Some(fm), Some(ls), Some(vs)) if fm.has_collapsed() && opts.wrap_width.is_some() => {
                let starts = resolve_line_starts(authored_source, Some(ls));
                let concealed = fm.concealed_byte_ranges_with_starts(authored_source, &starts);
                Some(
                    vs.iter()
                        .map(|&src| {
                            let s = starts.get(src).copied().unwrap_or(authored_source.len());
                            map_source_to_display_byte(&concealed, s)
                        })
                        .collect(),
                )
            }
            _ => None,
        };
        let measure_starts = if folds.is_some_and(FoldMap::has_collapsed) {
            projected_starts.as_deref()
        } else {
            line_starts
        };

        let visual_rows = opts
            .wrap_width
            .filter(|&w| w > 0.0 && w.is_finite())
            .map(|w| {
                visual_rows_per_logical_line(
                    display_text,
                    vis_count,
                    style,
                    w,
                    opts.wrap_anywhere,
                    measure_starts,
                )
            });

        if !opts.format_numbers {
            let (active_y, active_h) = match (active_vis, visual_rows.as_deref()) {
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
                has_folds,
                fold_markers: Vec::new(),
            };
        }

        let digits = resolve_gutter_digits(first_line, line_count, opts.min_digits);
        let gutter_width = resolve_gutter_width_with_folds(
            first_line,
            line_count,
            style,
            opts.min_digits,
            opts.explicit_width,
            has_folds,
        );
        let mut gutter_text = String::with_capacity(vis_count.saturating_mul(digits + 1));
        let mut fold_markers = Vec::with_capacity(folds.map_or(0, |f| f.ranges().len()));
        let mut active_num_range = 0..0;
        let mut visual_row = 0usize;
        let mut active_y = 0.0f32;
        let mut active_h = line_px;

        for vis_idx in 0..vis_count {
            let src_line = vis_sources
                .as_ref()
                .and_then(|v| v.get(vis_idx).copied())
                .unwrap_or(vis_idx);
            let rows = visual_rows.as_deref().map_or(1, |v| v[vis_idx]);
            let row_y = visual_row as f32 * line_px;
            let is_active = active_vis == Some(vis_idx);
            if is_active {
                active_y = row_y;
                active_h = rows as f32 * line_px;
            }
            let line_number = first_line.saturating_add(src_line);
            let num_start = gutter_text.len();
            write!(&mut gutter_text, "{line_number}").ok();
            let num_end = gutter_text.len();
            if is_active {
                active_num_range = num_start..num_end;
            }
            if let Some(fold) = folds.and_then(|f| f.fold_at(src_line)) {
                fold_markers.push(FoldMarker {
                    start_line: src_line,
                    line_number,
                    collapsed: fold.collapsed,
                    y: row_y,
                });
            }
            for _ in 1..rows {
                gutter_text.push('\n');
            }
            if vis_idx + 1 < vis_count {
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
            has_folds,
            fold_markers,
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
    let caches = gutter_caches_slot();
    if let Some(hit) = caches
        .borrow_mut()
        .wrap_rows
        .get(&key)
        .filter(|e| {
            e.width_q == width_q
                && e.wrap_anywhere == wrap_anywhere
                && e.line_count == line_count
                && e.line_starts_hash == line_starts_hash
                && e.style == style
                && e.src == display_text
        })
        .map(|e| e.rows.clone())
    {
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
        caches.borrow_mut().wrap_rows.insert(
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
    }
    rows
}

fn digit_count(n: usize) -> usize {
    if n < 10 { 1 } else { (n.ilog10() as usize) + 1 }
}

/// Builds the line-number gutter column aligned row-for-row with the code pane.
///
/// When no folds are present the entire gutter remains `a11y_hidden` (unchanged default). When
/// folds are present only the numeric text and active-line band are `a11y_hidden` so the fold
/// disclosure buttons remain accessible.
#[allow(clippy::too_many_arguments)]
pub(super) fn build_gutter(
    k: &Kit,
    plan: &GutterPlan,
    style: TextStyle,
    pad_y: f32,
    min_inner_h: f32,
    active_bg: Option<Color>,
    on_fold_toggle: Option<&FoldToggleFn>,
    disabled: bool,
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
        .fill(k.c.layer_01)
        .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_muted);

    if plan.has_folds {
        let want_r = FOLD_LANE_WIDTH + 4.0;
        let (pad_l, pad_r) = if plan.gutter_width >= GUTTER_PAD_X + want_r + 4.0 {
            (GUTTER_PAD_X, want_r)
        } else {
            let avail = (plan.gutter_width - 4.0).max(0.0);
            let r = want_r.min(avail);
            let l = GUTTER_PAD_X.min((avail - r).max(0.0));
            (l, r)
        };
        gutter = gutter.pl(pad_l).pr(pad_r);
        numbers = numbers.a11y_hidden();
    } else {
        gutter = gutter.px(GUTTER_PAD_X).a11y_hidden();
    }

    if let Some(bg) = active_bg {
        let mut band = el()
            .key("gutter-active-line")
            .pin(Some(0.0), Some(pad_y + plan.active_y), Some(0.0), None)
            .h(plan.active_h)
            .fill(bg)
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP);
        if plan.has_folds {
            band = band.a11y_hidden();
        }
        gutter = gutter.child(band);
    }

    gutter = gutter.child(numbers);
    if !plan.fold_markers.is_empty() {
        for btn in build_fold_controls(k, &plan.fold_markers, style, pad_y, on_fold_toggle, disabled)
        {
            gutter = gutter.child(btn);
        }
    }
    gutter
}

/// A standalone right-aligned, non-selectable, accessibility-hidden line-number gutter aligned
/// row-for-row with a borrowed `&str` source slice (including wrapped and `wrap_anywhere` lines).
///
/// Pair this with a custom code element, or use [`CodeView`](super::CodeView) for a complete
/// read-only source view with built-in selectable text and syntax highlighting.
///
/// ```
/// # use rune_kit_core::{Kit, LineNumberGutter};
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
    folds: Vec<FoldRange>,
    on_fold_toggle: Option<FoldToggleFn>,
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
            folds: Vec::new(),
            on_fold_toggle: None,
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

    /// Sets collapsible 0-based logical line ranges rendered as aligned disclosure controls.
    pub fn folds(mut self, folds: &[FoldRange]) -> Self {
        self.folds = folds.to_vec();
        self
    }

    /// Appends a single collapsible 0-based [`FoldRange`].
    pub fn fold(mut self, fold: FoldRange) -> Self {
        self.folds.push(fold);
        self
    }

    /// Invoked with the 0-based `start_line` when a gutter fold disclosure button is pressed.
    pub fn on_fold_toggle<S: 'static>(
        mut self,
        f: impl Fn(&mut S, usize, &mut Tx) + 'static,
    ) -> Self {
        self.on_fold_toggle = Some(erase_fold_toggle(f));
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
        let fold_map = (!self.folds.is_empty())
            .then(|| FoldMap::new(line_count, &self.folds))
            .filter(FoldMap::has_folds);
        let display_text = fold_map
            .as_ref()
            .map_or(Cow::Borrowed(self.source), |fm| fm.display_text(self.source, line_starts));
        let plan = GutterPlan::build_with_folds(
            self.source,
            &display_text,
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
            fold_map.as_ref(),
        );
        let active_bg = self.active_line.map(|_| active_line_bg(k));
        build_gutter(
            k,
            &plan,
            style,
            self.pad_y,
            self.min_inner_height,
            active_bg,
            self.on_fold_toggle.as_ref(),
            false,
        )
    }
}

#[cfg(test)]
mod wrap_rows_rest_tests {
    use super::*;

    #[test]
    fn wrap_rows_registers_rest_hook_without_touching_wrap_widths() {
        struct App {
            show: bool,
            slot: Rc<RefCell<Option<Rc<RefCell<GutterCaches>>>>>,
        }
        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            let out = if s.show {
                LineNumberGutter::new("alpha beta gamma delta epsilon zeta eta theta")
                    .wrap_width(Some(40.0))
                    .build(&Kit::neutral(true))
            } else {
                el()
            };
            *s.slot.borrow_mut() = Some(gutter_caches_slot());
            out
        }
        std::thread::spawn(|| {
            let cap = Rc::new(RefCell::new(None));
            let mut rt = rune::Runtime::new(
                App { show: true, slot: Rc::clone(&cap) },
                view,
                (200.0, 120.0),
                rune::Env::new(true, 1.0),
            );
            rt.frame(0.0);
            let slot = cap.borrow().clone().unwrap();
            assert!(slot.borrow().wrap_rows_bytes() > 0, "expected wrap measurement to populate wrap_rows");
            // Advance one commit without the gutter so wrap_rows entries are stale, then rest.
            rt.update(|s, _| s.show = false);
            rt.frame(0.0);
            rt.rest();
            assert_eq!(slot.borrow().wrap_rows_bytes(), 0, "wrap_rows must rest without touching wrap_widths");
            // Updating wrap_widths afterward rests both caches on the runtime's slot.
            assert!(slot.borrow_mut().update_wrap_width(1, 120.0));
            rt.update(|s, _| s.show = true);
            rt.frame(0.0);
            assert!(slot.borrow().wrap_rows_bytes() > 0);
            rt.update(|s, _| s.show = false);
            rt.frame(0.0);
            rt.rest();
            assert_eq!(slot.borrow().wrap_rows_bytes(), 0);
            assert_eq!(slot.borrow().wrap_width(1), None);
        })
        .join()
        .unwrap();
    }
}
