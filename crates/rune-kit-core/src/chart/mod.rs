//! Data charts drawn from app values: [`LineChart`] (one or more series over shared x labels)
//! and [`BarChart`] (categories, upright or on their side).
//!
//! Charts read only kit tokens, so they follow the theme's light and dark palettes: series take
//! the accent and then the status colours in turn, gridlines `border_weak`, labels `text_weak`.
//! Points sit at the centres of equal x bands, which also serve as hover targets. Hover is the
//! app's state, as a [`crate::Tooltip`]'s `open` is: pass it back with `.hovered(i)` and update
//! it from `.on_hover(|s, i| ..)`; the chart then draws a guide and a readout of that index.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::{Rc, Weak};

use rune::{Color, El, Shape, TextStyle, canvas, col, el, row, text};
use rune_core::FxHashMap;

use crate::Kit;

mod bar;
mod line;

pub use bar::BarChart;
pub use line::LineChart;

/// Attaches the app's hover handler to a band (`Some(i)`, on entry) or to the plot (`None`,
/// on leaving it).
pub(crate) type Hover = Rc<dyn Fn(El, Option<usize>) -> El>;

/// Formats a value for axis ticks and readouts.
pub(crate) type Format = Rc<dyn Fn(f32) -> String>;

pub(crate) fn hover<S: 'static>(f: impl Fn(&mut S, Option<usize>) + 'static) -> Hover {
    let f = Rc::new(f);
    Rc::new(move |e: El, at: Option<usize>| {
        let f = f.clone();
        match at {
            Some(i) => e.on_hover(move |s: &mut S| f(s, Some(i))),
            None => e.on_hover_change(move |s: &mut S, inside: bool, _| {
                if !inside {
                    f(s, None)
                }
            }),
        }
    })
}

fn nice_f64(raw: f64) -> f64 {
    if !raw.is_finite() || raw <= 0.0 {
        return 1.0;
    }
    let raw = raw.max(f64::MIN_POSITIVE);
    let p = 10f64.powi(raw.log10().floor() as i32);
    if p == 0.0 || !p.is_finite() {
        return raw;
    }
    let m = raw / p;
    p * [1.0, 2.0, 5.0].into_iter().find(|&s| m <= s).unwrap_or(10.0)
}

/// A round step near `raw`: 1, 2 or 5 times a power of ten.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn nice(raw: f32) -> f32 {
    nice_f64(f64::from(raw)).min(f64::from(f32::MAX)) as f32
}

/// A value axis: its ends, rounded out to whole steps and taking in zero, and the ticks between.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Scale {
    pub lo: f32,
    pub hi: f32,
    pub ticks: Vec<f32>,
}

impl Scale {
    /// The scale over the finite `values` (zero and one when there are none), or over `range`.
    pub fn new(values: impl IntoIterator<Item = f32>, range: Option<[f32; 2]>) -> Scale {
        let (fmin, fmax) = (f64::from(f32::MIN), f64::from(f32::MAX));
        let (lo, hi, step) = match range {
            Some([a, b]) if a.is_finite() && b.is_finite() && a != b => {
                let (a, b) = (f64::from(a), f64::from(b));
                let (lo, hi) = (a.min(b), a.max(b));
                (lo, hi, nice_f64((hi - lo) / 4.0))
            }
            _ => {
                let (lo, hi) = values.into_iter().filter(|v| v.is_finite()).fold((0.0f64, 0.0f64), |(a, b), v| {
                    let v = f64::from(v);
                    (a.min(v), b.max(v))
                });
                let hi = if hi <= lo { lo + 1.0 } else { hi };
                let step = nice_f64((hi - lo) / 4.0);
                (((lo / step).floor() * step).clamp(fmin, fmax), ((hi / step).ceil() * step).clamp(fmin, fmax), step)
            }
        };
        let first = (lo / step - 1e-3).ceil();
        let mut ticks: Vec<f32> = (0_i32..12)
            .map(|k| (first + f64::from(k)) * step)
            .take_while(|t| *t <= hi + step * 1e-3)
            .map(|t| (if t.abs() < step * 1e-3 { 0.0 } else { t }) as f32)
            .filter(|t| t.is_finite())
            .collect();
        ticks.dedup();
        Scale { lo: lo as f32, hi: hi as f32, ticks }
    }

    /// Where `v` falls between the ends, 0 at `lo` and 1 at `hi` (clamped).
    pub fn frac(&self, v: f32) -> f32 {
        if v.is_nan() {
            return 0.0;
        }
        if v.is_infinite() {
            return if v.is_sign_positive() { 1.0 } else { 0.0 };
        }
        let lo = f64::from(self.lo);
        let span = f64::from(self.hi) - lo;
        if !span.is_finite() || span <= 0.0 {
            return 0.0;
        }
        ((f64::from(v) - lo) / span).clamp(0.0, 1.0) as f32
    }
}

/// Series `i`'s colour: the accent, then success, warning, danger and info, then round again.
pub(crate) fn series_color(k: &Kit, i: usize) -> Color {
    let c = &k.c;
    [c.icon_accent, c.success.icon, c.warning.icon, c.danger.icon, c.info.icon][i % 5]
}

/// Up to two decimals, without trailing zeros (`1.5`, `20`, `-0.25`).
pub(crate) fn plain(v: f32) -> String {
    if !v.is_finite() {
        return "–".to_owned();
    }
    let mut s = format!("{v:.2}");
    let trimmed_len = s.trim_end_matches('0').trim_end_matches('.').len();
    s.truncate(trimmed_len);
    if s == "-0" {
        s.remove(0);
    }
    s
}

/// `v` through the app's format, or a dash for a gap (a non-finite value), which no format sees.
pub(crate) fn show(format: &Format, v: f32) -> String {
    if v.is_finite() { format(v) } else { "–".to_owned() }
}

pub(crate) fn label_font(k: &Kit) -> TextStyle {
    let t = k.ty.small.lh(k.text_size(16.0));
    if t.features.is_empty() { t.features("'tnum' 1") } else { t }
}

/// Default upper bound on visible x-axis labels when `max_x_labels` is unset.
pub(crate) const DEFAULT_MAX_X_LABELS: usize = 12;

/// Minimum horizontal gap in points between consecutive rendered x-axis labels.
pub(crate) const X_LABEL_MIN_GAP: f32 = 8.0;

/// Maximum cached `(runtime_id, chart_key)` plot widths per thread.
const MAX_PLOT_WIDTHS: usize = 512;

/// Ignore sub-half-point width changes (matches `El::on_layout`'s report threshold).
const PLOT_WIDTH_EPS: f32 = 0.5;

/// Fallback cap on sequential stride probes before jumping to a widest-label bound.
const MAX_STRIDE_PROBES: usize = 64;

#[derive(Default)]
pub(crate) struct PlotWidths(
    FxHashMap<Box<str>, Rc<Cell<Option<f32>>>>,
    u64,
    FxHashMap<Box<str>, Vec<Weak<()>>>,
    FxHashMap<(Box<str>, usize), Rc<Cell<Option<f32>>>>,
);

fn trim_trailing_dead(pins: &mut Vec<Weak<()>>) {
    while pins.last().is_some_and(|w| w.strong_count() == 0) {
        pins.pop();
    }
}

fn prune_width_map<K: Eq + Hash>(map: &mut FxHashMap<K, Rc<Cell<Option<f32>>>>) {
    map.retain(|_, cell| Rc::strong_count(cell) > 1);
    if map.is_empty() {
        *map = FxHashMap::default();
    } else {
        let cap = map.len().saturating_mul(2).max(8);
        if map.capacity() > cap.saturating_mul(2) {
            map.shrink_to(cap);
        }
    }
}

fn update_plot_width(cell: &Cell<Option<f32>>, width: f32) -> bool {
    if !width.is_finite() || width <= 0.0 || cell.get().is_some_and(|prev| (prev - width).abs() <= PLOT_WIDTH_EPS) {
        return false;
    }
    cell.set(Some(width));
    true
}

impl PlotWidths {
    fn rest(&mut self, _commit_gen: u64) {
        prune_width_map(&mut self.0);
        prune_width_map(&mut self.3);
        self.1 = 0;
        self.2 = FxHashMap::default();
    }

    fn reserve_width_slot(&mut self) -> bool {
        if self.0.len() + self.3.len() >= MAX_PLOT_WIDTHS {
            self.0.retain(|_, cell| Rc::strong_count(cell) > 1);
            self.3.retain(|_, cell| Rc::strong_count(cell) > 1);
        }
        self.0.len() + self.3.len() < MAX_PLOT_WIDTHS
    }

    fn prune_claims(&mut self) -> usize {
        self.2.retain(|_, pins| {
            trim_trailing_dead(pins);
            !pins.is_empty()
        });
        self.2.values().map(Vec::len).sum()
    }

    fn cell_for_ordinal(&mut self, key: &str, ordinal: usize) -> Rc<Cell<Option<f32>>> {
        if ordinal == 0 {
            return self.cell(key);
        }
        let slot = (Box::<str>::from(key), ordinal);
        if let Some(cell) = self.3.get(&slot) {
            return Rc::clone(cell);
        }
        if !self.reserve_width_slot() {
            return Rc::new(Cell::new(None));
        }
        let cell = Rc::new(Cell::new(None));
        self.3.insert(slot, Rc::clone(&cell));
        cell
    }

    /// Claims a plot-width cell for `key` within the current runtime commit, disambiguating live
    /// sibling charts that share `key` via `pass` tokens while reusing discarded-pass slots.
    pub(crate) fn claim_cell(&mut self, key: &str, pass: &Rc<()>) -> Rc<Cell<Option<f32>>> {
        let commit_gen = rune::runtime_commit_generation();
        if commit_gen == 0 {
            return self.cell(key);
        }
        if commit_gen != self.1 {
            self.1 = commit_gen;
            self.2.clear();
        }
        let reused = self.2.get_mut(key).and_then(|pins| {
            let pos = pins.iter().position(|w| w.strong_count() == 0)?;
            pins[pos] = Rc::downgrade(pass);
            trim_trailing_dead(pins);
            Some(pos)
        });
        if let Some(ordinal) = reused {
            return self.cell_for_ordinal(key, ordinal);
        }
        let total_claims: usize = self.2.values().map(Vec::len).sum();
        if total_claims >= MAX_PLOT_WIDTHS && self.prune_claims() >= MAX_PLOT_WIDTHS {
            return Rc::new(Cell::new(None));
        }
        let weak = Rc::downgrade(pass);
        let ordinal = if let Some(pins) = self.2.get_mut(key) {
            if pins.len() >= MAX_PLOT_WIDTHS {
                return Rc::new(Cell::new(None));
            }
            let pos = pins.len();
            pins.push(weak);
            pos
        } else {
            self.2.insert(key.into(), vec![weak]);
            0
        };
        self.cell_for_ordinal(key, ordinal)
    }

    pub(crate) fn cell(&mut self, key: &str) -> Rc<Cell<Option<f32>>> {
        if let Some(cell) = self.0.get(key) {
            return Rc::clone(cell);
        }
        if !self.reserve_width_slot() {
            return Rc::new(Cell::new(None));
        }
        let cell = Rc::new(Cell::new(None));
        self.0.insert(key.into(), Rc::clone(&cell));
        cell
    }

    #[cfg(test)]
    pub(crate) fn get(&self, key: &str) -> Option<f32> {
        self.0.get(key).and_then(|cell| cell.get())
    }

    #[cfg(test)]
    fn get_ordinal(&self, key: &str, ordinal: usize) -> Option<f32> {
        self.3.get(&(Box::<str>::from(key), ordinal)).and_then(|cell| cell.get())
    }

    #[cfg(test)]
    pub(crate) fn update(&mut self, key: &str, width: f32) -> bool {
        if !width.is_finite() || width <= 0.0 {
            return false;
        }
        if let Some(cell) = self.0.get(key) {
            return update_plot_width(cell, width);
        }
        if !self.reserve_width_slot() {
            return false;
        }
        self.0.insert(key.into(), Rc::new(Cell::new(Some(width))));
        true
    }
}

pub(crate) fn plot_widths_slot() -> Rc<RefCell<PlotWidths>> {
    rune::runtime_slot(PlotWidths::default, Some(PlotWidths::rest))
}

/// Every how many bands an x label shows, so at most `max` of `n` do.
pub(crate) fn label_stride(n: usize, max: usize) -> usize {
    n.div_ceil(max.max(1)).max(1)
}

/// Logical inline alignment of a visible x label inside its equal-width band slot.
/// Because flex rows reverse in `Direction::Rtl`, `Start` and `End` mirror automatically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LabelAlign {
    Start,
    Center,
    End,
}

/// One rendered x-axis label: its band index and logical alignment inside its slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlacedLabel {
    pub index: usize,
    pub align: LabelAlign,
}

/// Logical alignment and `[start, end]` span of band `i`'s label measured from the plot's
/// inline start edge (`0.0..=plot_width`).
pub(crate) fn x_label_span(i: usize, bands: usize, label_width: f32, plot_width: f32) -> (LabelAlign, [f32; 2]) {
    let band_w = plot_width / bands.max(1) as f32;
    let w = if label_width.is_finite() { label_width.max(0.0) } else { 0.0 };
    if bands > 1 && i == 0 && w > band_w {
        (LabelAlign::Start, [0.0, w])
    } else if bands > 1 && i + 1 == bands && w > band_w {
        (LabelAlign::End, [plot_width - w, plot_width])
    } else {
        let center = (i as f32 + 0.5) * band_w;
        (LabelAlign::Center, [center - w * 0.5, center + w * 0.5])
    }
}

/// The finite label widths, floored at zero.
fn finite_widths(widths: &[Option<f32>]) -> impl Iterator<Item = f32> + '_ {
    widths.iter().flatten().copied().filter(|w| w.is_finite()).map(|w| w.max(0.0))
}

/// The fewest bands that span `w` plus `gap`, at least one and at most `bands`.
fn stride_over(w: f32, gap: f32, band_w: f32, bands: usize) -> usize {
    let raw = ((w + gap - 1e-3).max(0.0) / band_w).ceil();
    if raw >= bands as f32 { bands } else { (raw as usize).max(1) }
}

/// Picks non-overlapping x-axis labels in ascending band order for `plot_width`.
///
/// - `max_labels == Some(0)` returns empty (caller hides the x-label strip).
/// - `plot_width == None` falls back to `label_stride(bands, cap)` until layout reports width.
/// - Edge labels wider than one band align flush to the plot's start/end edges so they stay
///   inside the plot bounds and clear of the y axis in both LTR and RTL.
pub(crate) fn plan_x_labels(
    bands: usize,
    label_widths: &[Option<f32>],
    plot_width: Option<f32>,
    max_labels: Option<usize>,
    min_gap: f32,
) -> Vec<PlacedLabel> {
    if bands == 0 || max_labels == Some(0) {
        return Vec::new();
    }
    let cap = max_labels.unwrap_or(DEFAULT_MAX_X_LABELS);
    let widths = &label_widths[..bands.min(label_widths.len())];
    let Some(first) = widths.iter().position(Option::is_some) else {
        return Vec::new();
    };
    let last = widths.iter().rposition(Option::is_some).unwrap_or(first);
    let Some(pw) = plot_width.filter(|w| w.is_finite() && *w > 0.0) else {
        let stride = label_stride(bands, cap);
        let out: Vec<PlacedLabel> = (0..widths.len())
            .step_by(stride)
            .filter(|&i| widths[i].is_some())
            .map(|index| PlacedLabel { index, align: LabelAlign::Center })
            .collect();
        return if out.is_empty() { vec![PlacedLabel { index: first, align: LabelAlign::Center }] } else { out };
    };
    let span_of = |i: usize| x_label_span(i, bands, widths[i].unwrap_or(0.0), pw);
    let (first_align, first_span) = span_of(first);
    if first == last || cap == 1 {
        return vec![PlacedLabel { index: first, align: first_align }];
    }

    let gap = if min_gap.is_finite() { min_gap.max(0.0) } else { 0.0 };
    let band_w = pw / bands as f32;
    let min_stride = label_stride(bands, cap);
    let all_present = widths.len() == bands && widths.iter().all(Option::is_some);
    let min_w = finite_widths(widths).fold(f32::INFINITY, f32::min);
    let start_stride = if all_present && band_w > 0.0 && min_w.is_finite() {
        min_stride.max(stride_over(min_w, gap, band_w, bands))
    } else {
        min_stride
    };
    // Places every `stride`-th label in order; fails on an overlap, an overflow past the plot, or
    // more than `cap` labels.
    let fits = |stride: usize, placed: &mut Vec<PlacedLabel>| {
        placed.clear();
        let mut prev_end: Option<f32> = None;
        for i in (0..widths.len()).step_by(stride.max(1)).filter(|&i| widths[i].is_some()) {
            let (align, span) = span_of(i);
            if placed.len() >= cap
                || prev_end.is_some_and(|end| span[0] < end + gap - 1e-3 || (i + 1 < bands && span[1] > pw + 0.5))
            {
                return false;
            }
            placed.push(PlacedLabel { index: i, align });
            prev_end = Some(span[1]);
        }
        true
    };

    let mut stride = start_stride;
    let mut probes = 0usize;
    let mut chosen = None;
    let mut placed = Vec::with_capacity(cap.min(widths.len().div_ceil(start_stride.max(1))));
    while stride <= bands {
        if fits(stride, &mut placed) {
            chosen = Some(stride);
            break;
        }
        probes += 1;
        stride = if probes == MAX_STRIDE_PROBES && band_w > 0.0 {
            let max_w = finite_widths(widths).fold(0.0_f32, f32::max);
            (stride + 1).max(stride_over(1.5 * max_w, gap, band_w, bands))
        } else {
            stride + 1
        };
    }
    if chosen.is_none() || placed.is_empty() {
        placed.clear();
        placed.push(PlacedLabel { index: first, align: first_align });
    }

    let (last_align, last_span) = span_of(last);
    let last_in_bounds = last + 1 == bands || last_span[1] <= pw + 0.5;
    if placed.len() <= 2 && cap >= 2 {
        if (first == 0 || first_span[0] >= -0.5) && last_in_bounds && last_span[0] >= first_span[1] + gap - 1e-3 {
            return vec![
                PlacedLabel { index: first, align: first_align },
                PlacedLabel { index: last, align: last_align },
            ];
        }
    } else if placed.len() < cap
        && last + 1 == bands
        && let Some(prev) = placed.last().copied()
        && prev.index < last
        && (last - prev.index).saturating_mul(3) >= chosen.unwrap_or(bands).saturating_mul(2)
        && last_span[0] >= span_of(prev.index).1[1] + gap - 1e-3
    {
        placed.push(PlacedLabel { index: last, align: last_align });
    }

    placed
}

fn measure_x_labels(labels: &[String], bands: usize, font: TextStyle) -> Rc<[Option<f32>]> {
    labels
        .iter()
        .take(bands)
        .map(|s| if s.is_empty() { None } else { Some(rune::text::measure(s, &[], font, None).0) })
        .collect()
}

/// A coloured key and its text: `● name` or `● name value`.
pub(crate) fn key_item(k: &Kit, color: Color, words: String) -> El {
    row()
        .gap(4.0)
        .center_y()
        .child(el().size(k.text_size(8.0), k.text_size(8.0)).radius(2.0).fill(color).a11y_hidden())
        .child(text(words).font(label_font(k)).color(k.c.text_base).single_line())
}

/// The frame shared by line and upright bar charts: y ticks on the left, gridlines and `marks`
/// in the plot, x labels under their bands, and a band per x label. Assistive technology reads
/// the bands as a list whose items say their label and values (`items`); with a hover handler
/// they are also the hover targets.
pub(crate) struct Frame<'a> {
    pub key: &'a str,
    pub scale: &'a Scale,
    pub labels: &'a [String],
    pub items: Vec<String>,
    pub bands: usize,
    pub height: f32,
    pub format: &'a Format,
    pub hover: Option<&'a Hover>,
    pub max_x_labels: Option<usize>,
    pub auto_fit_x: bool,
}

/// The plot's coordinates: `[0, 100]` both ways, y down.
pub(crate) const VIEW: f32 = 100.0;

impl Frame<'_> {
    pub fn build(self, k: &Kit, marks: Shape) -> El {
        let c = &k.c;
        let font = label_font(k);
        let lh = font.line_height;
        let s = self.scale;
        let mut grid = Shape::new();
        for &t in &s.ticks {
            let y = (1.0 - s.frac(t)) * VIEW;
            let ink = if t == 0.0 && s.lo < 0.0 { c.border_base } else { c.border_weak };
            grid = grid.line([0.0, y], [VIEW, y], 1.0, rune::LineCap::Butt, ink);
        }
        // Each label is a line tall and centred on its gridline: the column starts half a line
        // above the plot, and fixed spacers put each label's top at its line's height.
        let mut axis = col().key("y-axis").h(self.height + lh).offset(0.0, -lh / 2.0).mr(6.0).items_end().a11y_hidden();
        let mut top = 0.0;
        for (i, &t) in s.ticks.iter().rev().enumerate() {
            let at = (1.0 - s.frac(t)) * self.height;
            let label = text((self.format)(t)).key(format!("y-{i}")).font(font).color(c.text_weak).single_line();
            axis = axis.child(el().h((at - top).max(0.0))).child(label.h(lh));
            top = at.max(top) + lh;
        }
        let mut plot = el()
            .key(format!("{}-plot", self.key))
            .w_full()
            .h(self.height)
            .child(canvas(grid.view_box(VIEW, VIEW)).key("grid").absolute(0.0, 0.0).w_full().h_full().a11y_hidden())
            .child(canvas(marks.view_box(VIEW, VIEW)).key("marks").absolute(0.0, 0.0).w_full().h_full().a11y_hidden());
        let n = self.bands.max(1);
        let mut hits = row().key("bands").role("list").absolute(0.0, 0.0).w_full().h_full();
        for (i, item) in self.items.into_iter().enumerate() {
            let band = el().key(format!("{}-band-{i}", self.key)).role("listitem").label(item);
            let band = band.position_in_set(i + 1, self.bands).w_frac(1.0 / n as f32).h_full();
            hits = hits.child(if let Some(h) = self.hover { h(band, Some(i)) } else { band });
        }
        plot = plot.child(hits);
        if let Some(h) = self.hover {
            plot = h(plot, None);
        }
        let mut body = col().grow(1.0).min_w(0.0);
        if self.auto_fit_x {
            let hide_strip = self.max_x_labels == Some(0);
            let widths = if hide_strip { Rc::from([]) } else { measure_x_labels(self.labels, self.bands, font) };
            let width_claim = (self.bands > 1 && !hide_strip && widths.iter().any(Option::is_some)).then(|| {
                let pass = Rc::new(());
                let cell = plot_widths_slot().borrow_mut().claim_cell(self.key, &pass);
                (cell, pass)
            });
            let plot_width = width_claim.as_ref().and_then(|(c, _)| c.get());
            let placed = plan_x_labels(self.bands, &widths, plot_width, self.max_x_labels, X_LABEL_MIN_GAP);
            if let Some((width_cell, pass)) = width_claim {
                let rendered = placed.clone();
                let (bands, max_x) = (self.bands, self.max_x_labels);
                plot = plot.on_layout_any(move |rect, tx| {
                    let _keep_alive = &pass;
                    // Only a width change that moves the labels needs a rebuild.
                    if !update_plot_width(&width_cell, rect[2])
                        || plan_x_labels(bands, &widths, Some(rect[2]), max_x, X_LABEL_MIN_GAP) == rendered
                    {
                        tx.live_only();
                    }
                });
            }
            body = body.child(plot);
            if !hide_strip {
                let mut xs = row().key("x-axis").w_full().pt(4.0).a11y_hidden();
                if !placed.is_empty() {
                    xs = xs.min_h(lh);
                }
                let mut cursor = 0usize;
                for i in 0..self.bands {
                    let mut slot = row().w_frac(1.0 / n as f32).min_w(0.0);
                    if let Some(p) = placed.get(cursor).filter(|p| p.index == i) {
                        cursor += 1;
                        slot = match p.align {
                            LabelAlign::Start => slot.justify_start(),
                            LabelAlign::Center => slot.justify_center(),
                            LabelAlign::End => slot.justify_end(),
                        };
                        if let Some(words) = self.labels.get(i) {
                            let label = text(words.clone()).key(format!("{}-x-{i}", self.key)).font(font);
                            slot = slot.child(label.color(c.text_weak).single_line().shrink_by(0.0));
                        }
                    }
                    xs = xs.child(slot);
                }
                body = body.child(xs);
            }
        } else {
            body = body.child(plot);
            let stride = label_stride(self.bands, DEFAULT_MAX_X_LABELS);
            let mut xs = row().key("x-axis").w_full().pt(4.0).a11y_hidden();
            for i in 0..self.bands {
                let words =
                    if i % stride == 0 { self.labels.get(i).cloned().unwrap_or_default() } else { String::new() };
                let label = text(words).font(font).color(c.text_weak).single_line();
                xs = xs.child(row().w_frac(1.0 / n as f32).justify_center().child(label));
            }
            body = body.child(xs);
        }
        row().key("frame").w_full().items_start().child(axis).child(body)
    }
}

/// The x of band `i`'s centre in [`VIEW`] units.
pub(crate) fn band_x(i: usize, n: usize) -> f32 {
    (i as f32 + 0.5) / n.max(1) as f32 * VIEW
}

#[cfg(test)]
mod tests;
