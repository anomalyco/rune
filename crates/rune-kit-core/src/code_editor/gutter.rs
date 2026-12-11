//! Line-number gutter layout, soft-wrap row alignment, and active-line band geometry.

mod plan;
mod wrap_rows;
#[cfg(test)]
mod wrap_rows_tests;
#[cfg(test)]
#[path = "gutter/wrap_rows_rest_tests.rs"]
mod wrap_rows_rest_tests;

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::BuildHasherDefault;
use std::rc::Rc;

use rune::{Align, Color, Direction, El, MotionIntent, Span, Spring, TextStyle, Tx, col, el, text};

pub(super) use self::plan::{GutterOptions, GutterPlan};
pub(super) use self::wrap_rows::visual_rows_per_logical_line;
use self::wrap_rows::{WRAP_ROWS_BUDGET, WrapRowsBucket};
use super::fold::{
    FOLD_LANE_WIDTH, FoldLabel, FoldLabelsFn, FoldMap, FoldRange, FoldToggleFn, build_fold_controls, erase_fold_toggle,
};
use crate::Kit;
use crate::budget::Budget;

/// Horizontal padding inside the line-number gutter (left and right of the digits).
pub(super) const GUTTER_PAD_X: f32 = 10.0;

/// Maximum cached wrap-width entries per runtime.
const MAX_WRAP_WIDTHS: usize = 64;

pub(crate) struct GutterCaches {
    wrap_widths: HashMap<u64, f32, BuildHasherDefault<rune_motion::Fx>>,
    wrap_rows: Budget<u64, WrapRowsBucket>,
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

    fn trim_unused(&mut self, commit_gen: u64) {
        self.wrap_rows.trim_unused_at(commit_gen);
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
                if occ.get().to_bits() == width.to_bits() {
                    return false;
                }
                *occ.get_mut() = width;
                return true;
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(width);
                    return true;
                }
            }
        }
        self.wrap_widths.clear();
        self.wrap_widths.insert(site, width);
        true
    }

    #[cfg(test)]
    pub(crate) fn wrap_rows_bytes(&self) -> usize {
        self.wrap_rows.bytes()
    }
}

pub(crate) fn gutter_caches_slot() -> Rc<RefCell<GutterCaches>> {
    rune::runtime_slot_with_trim(
        GutterCaches::new,
        Some(GutterCaches::rest),
        Some(GutterCaches::trim_unused),
    )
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

pub(super) fn resolve_gutter_digits(first_line: usize, line_count: usize, min_digits: Option<usize>) -> usize {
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
            let base = gutter_width_for_digits(resolve_gutter_digits(first_line, line_count, min_digits), style);
            if has_folds { base + FOLD_LANE_WIDTH } else { base }
        }
    }
}

/// Subtle layer tint used for the active-line band across both light and dark themes.
pub(super) fn active_line_bg(k: &Kit) -> Color {
    let c = &k.c;
    c.hover.alpha(if k.dark { (c.hover.a * 1.1).clamp(0.05, 0.14) } else { (c.hover.a * 1.1).clamp(0.04, 0.10) })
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
    fold_labels: Option<&FoldLabelsFn>,
    disabled: bool,
) -> El {
    let mut numbers = text(plan.gutter_text.clone())
        .key("gutter-numbers")
        .dir(Direction::Ltr)
        .font(style)
        .align(Align::End)
        .color(k.c.text_faint)
        .w_full()
        .by_line();
    if active_bg.is_some() && plan.active_num_range.start < plan.active_num_range.end {
        numbers =
            numbers.spans(vec![Span::new(plan.active_num_range.start, plan.active_num_range.end).color(k.c.text_base)]);
    }

    let mut gutter = col()
        .key("gutter")
        .dir(Direction::Ltr)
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
        for btn in build_fold_controls(k, &plan.fold_markers, style, pad_y, on_fold_toggle, fold_labels, disabled) {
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
    fold_labels: Option<FoldLabelsFn>,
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
            fold_labels: None,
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
    pub fn on_fold_toggle<S: 'static>(mut self, f: impl Fn(&mut S, usize, &mut Tx) + 'static) -> Self {
        self.on_fold_toggle = Some(erase_fold_toggle(f));
        self
    }

    /// Customizes accessible labels for gutter fold disclosure buttons.
    ///
    /// Returning `None` or a blank string falls back to [`rune::labels::label`]
    /// ([`rune::Label::ExpandFold`] / [`rune::Label::CollapseFold`]) and then English
    /// (`"Expand fold at line {line}"` / `"Collapse fold at line {line}"`).
    pub fn fold_labels(mut self, f: impl Fn(FoldLabel) -> Option<String> + 'static) -> Self {
        self.fold_labels = Some(Rc::new(f));
        self
    }

    /// Builds the gutter element using tokens from `k`.
    pub fn build(self, k: &Kit) -> El {
        let style = self.style.unwrap_or(k.ty.mono);
        let line_starts = self.line_starts.filter(|s| !s.is_empty());
        let line_count =
            line_starts.map_or_else(|| self.source.bytes().filter(|&b| b == b'\n').count() + 1, <[usize]>::len);
        let fold_map =
            (!self.folds.is_empty()).then(|| FoldMap::new(line_count, &self.folds)).filter(FoldMap::has_folds);
        let byte_map = fold_map
            .as_ref()
            .filter(|fm| fm.has_collapsed())
            .map(|fm| fm.byte_map(self.source, line_starts));
        let display_text = byte_map.as_ref().map_or(Cow::Borrowed(self.source), |bm| bm.display_text(self.source));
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
            byte_map.as_ref(),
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
            self.fold_labels.as_ref(),
            false,
        )
    }
}
