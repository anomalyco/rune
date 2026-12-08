//! Data charts drawn from app values: [`LineChart`] (one or more series over shared x labels)
//! and [`BarChart`] (categories, upright or on their side).
//!
//! Charts read only kit tokens, so they follow the theme's light and dark palettes: series take
//! the accent and then the status colours in turn, gridlines `border_weak`, labels `text_weak`.
//! Points sit at the centres of equal x bands, which also serve as hover targets. Hover is the
//! app's state, as a [`crate::Tooltip`]'s `open` is: pass it back with `.hovered(i)` and update
//! it from `.on_hover(|s, i| ..)`; the chart then draws a guide and a readout of that index.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use rune::{Color, El, Shape, TextStyle, canvas, col, el, row, text};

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

/// A round step near `raw`: 1, 2 or 5 times a power of ten.
pub(crate) fn nice(raw: f32) -> f32 {
    let p = 10f32.powf(raw.max(1e-9).log10().floor());
    let m = raw / p;
    p * if m <= 1.0 {
        1.0
    } else if m <= 2.0 {
        2.0
    } else if m <= 5.0 {
        5.0
    } else {
        10.0
    }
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
        let (lo, hi, step) = match range {
            Some([a, b]) if a.is_finite() && b.is_finite() && a != b => {
                let (lo, hi) = (a.min(b), a.max(b));
                (lo, hi, nice((hi - lo) / 4.0))
            }
            _ => {
                let (lo, hi) = values
                    .into_iter()
                    .filter(|v| v.is_finite())
                    .fold((0.0f32, 0.0f32), |(a, b), v| (a.min(v), b.max(v)));
                let hi = if hi - lo < 1e-9 { lo + 1.0 } else { hi };
                let step = nice((hi - lo) / 4.0);
                ((lo / step).floor() * step, (hi / step).ceil() * step, step)
            }
        };
        let first = (lo / step - 1e-3).ceil();
        let ticks = (0..12)
            .map(|k| (first + k as f32) * step)
            .take_while(|t| *t <= hi + step * 1e-3)
            .map(|t| if t.abs() < step * 1e-3 { 0.0 } else { t })
            .collect();
        Scale { lo, hi, ticks }
    }

    /// Where `v` falls between the ends, 0 at `lo` and 1 at `hi` (clamped).
    pub fn frac(&self, v: f32) -> f32 {
        ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0)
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
    let s = format!("{:.2}", v);
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" { "0".to_owned() } else { s.to_owned() }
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

thread_local! {
    static PLOT_WIDTHS: RefCell<HashMap<u64, HashMap<String, f32>>> = {
        crate::budget::register_rest_hook(rest_plot_widths);
        RefCell::new(HashMap::new())
    };
}

fn rest_plot_widths() {
    if PLOT_WIDTHS
        .try_with(|m| {
            if let Ok(mut m) = m.try_borrow_mut() {
                m.clear();
                m.shrink_to_fit();
            }
        })
        .is_err()
    {}
}

pub(crate) fn cached_plot_width(runtime_id: u64, key: &str) -> Option<f32> {
    PLOT_WIDTHS.with_borrow(|m| m.get(&runtime_id).and_then(|by_key| by_key.get(key).copied()))
}

pub(crate) fn update_plot_width(runtime_id: u64, key: &str, width: f32) -> bool {
    if !width.is_finite() || width <= 0.0 {
        return false;
    }
    PLOT_WIDTHS.with_borrow_mut(|m| {
        if let Some(&prev) = m.get(&runtime_id).and_then(|by_key| by_key.get(key))
            && (prev - width).abs() <= PLOT_WIDTH_EPS
        {
            return false;
        }
        let exists = m.get(&runtime_id).is_some_and(|by_key| by_key.contains_key(key));
        if !exists && m.values().map(HashMap::len).sum::<usize>() >= MAX_PLOT_WIDTHS {
            m.clear();
        }
        m.entry(runtime_id).or_default().insert(key.to_owned(), width);
        true
    })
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
    let n = bands.max(1) as f32;
    let band_w = plot_width / n;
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

fn try_x_label_stride(
    bands: usize,
    widths: &[Option<f32>],
    plot_width: f32,
    stride: usize,
    gap: f32,
    cap: usize,
) -> Option<Vec<PlacedLabel>> {
    let mut placed = Vec::new();
    let mut prev_end: Option<f32> = None;
    for i in (0..widths.len()).step_by(stride.max(1)) {
        let Some(w) = widths[i] else { continue };
        let (align, span) = x_label_span(i, bands, w, plot_width);
        if let Some(end) = prev_end {
            if span[0] < end + gap - 1e-3 {
                return None;
            }
            if i + 1 < bands && span[1] > plot_width + 0.5 {
                return None;
            }
        }
        placed.push(PlacedLabel { index: i, align });
        if placed.len() > cap {
            return None;
        }
        prev_end = Some(span[1]);
    }
    Some(placed)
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
    let first_w = widths[first].unwrap_or(0.0);
    let Some(pw) = plot_width.filter(|w| w.is_finite() && *w > 0.0) else {
        let stride = label_stride(bands, cap);
        let mut out: Vec<PlacedLabel> = (0..widths.len())
            .step_by(stride)
            .filter(|&i| widths[i].is_some())
            .map(|index| PlacedLabel { index, align: LabelAlign::Center })
            .collect();
        if out.is_empty() {
            out.push(PlacedLabel { index: first, align: LabelAlign::Center });
        }
        return out;
    };
    let (first_align, first_span) = x_label_span(first, bands, first_w, pw);
    if first == last || cap == 1 {
        return vec![PlacedLabel { index: first, align: first_align }];
    }

    let gap = if min_gap.is_finite() { min_gap.max(0.0) } else { 0.0 };
    let band_w = pw / bands as f32;
    let min_stride = label_stride(bands, cap);
    let all_present = widths.len() == bands && widths.iter().all(Option::is_some);
    let start_stride = if all_present && band_w > 0.0 {
        let min_w = widths
            .iter()
            .flatten()
            .copied()
            .filter(|w| w.is_finite())
            .map(|w| w.max(0.0))
            .fold(f32::INFINITY, f32::min);
        if min_w.is_finite() {
            let raw = ((min_w + gap - 1e-3).max(0.0) / band_w).ceil();
            min_stride.max(if raw >= bands as f32 { bands } else { (raw as usize).max(1) })
        } else {
            min_stride
        }
    } else {
        min_stride
    };

    let mut stride = start_stride;
    let mut probes = 0usize;
    let mut chosen_stride = bands;
    let mut placed = Vec::new();
    while stride <= bands {
        if let Some(found) = try_x_label_stride(bands, widths, pw, stride, gap, cap) {
            chosen_stride = stride;
            placed = found;
            break;
        }
        probes += 1;
        if probes == MAX_STRIDE_PROBES && band_w > 0.0 {
            let max_w = widths
                .iter()
                .flatten()
                .copied()
                .filter(|w| w.is_finite())
                .map(|w| w.max(0.0))
                .fold(0.0_f32, f32::max);
            let jump = ((1.5 * max_w + gap - 1e-3).max(0.0) / band_w).ceil();
            let jump = if jump >= bands as f32 { bands } else { (jump as usize).max(1) };
            stride = (stride + 1).max(jump);
        } else {
            stride += 1;
        }
    }

    if placed.is_empty() {
        placed.push(PlacedLabel { index: first, align: first_align });
    }

    let last_w = widths[last].unwrap_or(0.0);
    let (last_align, last_span) = x_label_span(last, bands, last_w, pw);
    let last_in_bounds = last + 1 == bands || last_span[1] <= pw + 0.5;
    if placed.len() <= 2 && cap >= 2 {
        let first_in_bounds = first == 0 || first_span[0] >= -0.5;
        if first_in_bounds && last_in_bounds && last_span[0] >= first_span[1] + gap - 1e-3 {
            return vec![
                PlacedLabel { index: first, align: first_align },
                PlacedLabel { index: last, align: last_align },
            ];
        }
        if placed.len() == 1 {
            return placed;
        }
    } else if placed.len() < cap
        && last + 1 == bands
        && let Some(prev) = placed.last().copied()
        && prev.index < last
        && (last - prev.index).saturating_mul(3) >= chosen_stride.saturating_mul(2)
    {
        let prev_w = widths[prev.index].unwrap_or(0.0);
        let (_, prev_span) = x_label_span(prev.index, bands, prev_w, pw);
        if last_span[0] >= prev_span[1] + gap - 1e-3 {
            placed.push(PlacedLabel { index: last, align: last_align });
        }
    }

    placed
}

fn measure_x_labels(labels: &[String], bands: usize, font: TextStyle) -> Rc<[Option<f32>]> {
    let limit = bands.min(labels.len());
    labels[..limit]
        .iter()
        .map(|s| if s.is_empty() { None } else { Some(rune::text::measure(s, &[], font, None).0) })
        .collect::<Vec<_>>()
        .into()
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
            axis = axis.child(el().h((at - top).max(0.0)));
            axis = axis
                .child(text((self.format)(t)).key(format!("y-{i}")).font(font).color(c.text_weak).single_line().h(lh));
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
            let band = el()
                .key(format!("{}-band-{i}", self.key))
                .role("listitem")
                .label(item)
                .position_in_set(i + 1, self.bands)
                .w_frac(1.0 / n as f32)
                .h_full();
            hits = hits.child(match self.hover {
                Some(h) => h(band, Some(i)),
                None => band,
            });
        }
        plot = plot.child(hits);
        if let Some(h) = self.hover {
            plot = h(plot, None);
        }
        let mut body = col().grow(1.0).min_w(0.0);
        if self.auto_fit_x {
            let hide_strip = self.max_x_labels == Some(0);
            let widths = if hide_strip {
                Rc::from([])
            } else {
                measure_x_labels(self.labels, self.bands, font)
            };
            let has_labels = widths.iter().any(Option::is_some);
            let runtime_id = rune::current_runtime_id();
            let plot_width = if has_labels { cached_plot_width(runtime_id, self.key) } else { None };
            let placed = plan_x_labels(self.bands, &widths, plot_width, self.max_x_labels, X_LABEL_MIN_GAP);
            if self.bands > 1 && has_labels && !hide_strip {
                let cache_key = self.key.to_owned();
                let bands = self.bands;
                let max_x = self.max_x_labels;
                let rendered = placed.clone();
                let widths_for_layout = Rc::clone(&widths);
                plot = plot.on_layout_any(move |rect, tx| {
                    if !update_plot_width(runtime_id, &cache_key, rect[2]) {
                        tx.live_only();
                        return;
                    }
                    let next = plan_x_labels(bands, &widths_for_layout, Some(rect[2]), max_x, X_LABEL_MIN_GAP);
                    if next == rendered {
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
                            slot = slot.child(
                                text(words.clone())
                                    .key(format!("{}-x-{i}", self.key))
                                    .font(font)
                                    .color(c.text_weak)
                                    .single_line()
                                    .shrink_by(0.0),
                            );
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
                let words = if i % stride == 0 { self.labels.get(i).cloned().unwrap_or_default() } else { String::new() };
                xs = xs.child(
                    row()
                        .w_frac(1.0 / n as f32)
                        .justify_center()
                        .child(text(words).font(font).color(c.text_weak).single_line()),
                );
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
