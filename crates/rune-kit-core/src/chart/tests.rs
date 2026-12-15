use std::rc::Rc;

use rune::{Cx, Direction, El, Env, Runtime, col};

use super::line::runs;
use super::*;

#[test]
fn scale_rounds_out_and_takes_in_zero() {
    let s = Scale::new([3.0, 17.0, 42.0], None);
    assert_eq!((s.lo, s.hi), (0.0, 60.0));
    assert_eq!(s.ticks, vec![0.0, 20.0, 40.0, 60.0]);
    let s = Scale::new([-7.0, 12.0], None);
    assert_eq!((s.lo, s.hi), (-10.0, 15.0));
    assert_eq!(s.ticks, vec![-10.0, -5.0, 0.0, 5.0, 10.0, 15.0]);
    assert_eq!(s.frac(0.0), 0.4);
}

#[test]
fn scale_survives_flat_empty_and_non_finite_data() {
    let s = Scale::new([], None);
    assert_eq!((s.lo, s.hi), (0.0, 1.0));
    let s = Scale::new([f32::NAN, f32::INFINITY], None);
    assert_eq!((s.lo, s.hi), (0.0, 1.0));
    let s = Scale::new([5.0], Some([10.0, 0.0]));
    assert_eq!((s.lo, s.hi), (0.0, 10.0));
    assert_eq!(s.frac(20.0), 1.0);
}

#[test]
fn plain_trims_zeros() {
    assert_eq!(plain(20.0), "20");
    assert_eq!(plain(1.5), "1.5");
    assert_eq!(plain(-0.001), "0");
    assert_eq!(plain(f32::NAN), "–");
}

#[test]
fn runs_split_at_gaps() {
    let v = [1.0, 2.0, f32::NAN, 3.0, f32::NAN, f32::NAN, 4.0, 5.0];
    let got: Vec<Vec<(usize, f32)>> = runs(&v).map(Iterator::collect).collect();
    assert_eq!(got, vec![vec![(0, 1.0), (1, 2.0)], vec![(3, 3.0)], vec![(6, 4.0), (7, 5.0)]]);
}

#[test]
fn label_stride_keeps_labels_apart() {
    assert_eq!(label_stride(5, 12), 1);
    assert_eq!(label_stride(30, 12), 3);
    assert_eq!(label_stride(0, 12), 1);
}

#[derive(Default)]
struct Harness {
    hover: Option<usize>,
    bar_hover: Option<usize>,
}

fn view(s: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let line = LineChart::new("line")
        .labels(["a", "b", "c", "d"])
        .series("one", [1.0, 4.0, 2.0, 3.0])
        .series("two", [2.0, f32::NAN, 1.0, 5.0])
        .hovered(s.hover)
        .on_hover(|s: &mut Harness, i| s.hover = i);
    let bars = BarChart::new("bars")
        .bars([("x", 3.0), ("y", 7.0)])
        .horizontal()
        .hovered(s.bar_hover)
        .on_hover(|s: &mut Harness, i| s.bar_hover = i);
    col()
        .padding(20.0)
        .gap(20.0)
        .child(line.build(&k))
        .child(bars.build(&k))
        .child(BarChart::new("up").bar("p", -2.0).bar("q", 5.0).build(&k))
}

fn rect_of(rt: &Runtime<Harness>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing {key:?}")).rect
}

#[test]
fn bands_split_the_plot_and_hover_follows_the_pointer() {
    let mut rt = Runtime::new(Harness::default(), view, (420.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    let plot = rect_of(&rt, "line-plot");
    let b0 = rect_of(&rt, "line-band-0");
    let b3 = rect_of(&rt, "line-band-3");
    assert!((b0[2] - plot[2] / 4.0).abs() < 0.5, "a quarter of the plot each: {b0:?} in {plot:?}");
    assert!((b3[0] + b3[2] - (plot[0] + plot[2])).abs() < 0.5, "the last band ends with the plot");

    // 0 to 6 in steps of 2: the top label centres on the plot's top, the last on its bottom.
    let mid = |r: [f32; 4]| r[1] + r[3] / 2.0;
    assert!((mid(rect_of(&rt, "y-0")) - plot[1]).abs() < 0.5);
    assert!((mid(rect_of(&rt, "y-3")) - (plot[1] + plot[3])).abs() < 0.5);

    let y = plot[1] + plot[3] / 2.0;
    rt.pointer_move(b3[0] + b3[2] / 2.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover, Some(3));
    rt.pointer_move(b0[0] + b0[2] / 2.0, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover, Some(0));
    rt.pointer_move(plot[0] + plot[2] / 2.0, 590.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hover, None, "leaving the plot clears the hover");

    let r = rect_of(&rt, "bars-band-1");
    rt.pointer_move(r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.bar_hover, Some(1));
}

fn gaps(_: &Harness, _: &mut Cx<Harness>) -> El {
    let k = Kit::neutral(true);
    let pct = |v: f32| format!("{v:.0}%");
    col()
        .child(
            LineChart::new("line")
                .labels(["a", "b"])
                .series("cpu", [1.0, f32::NAN])
                .format(pct)
                .hovered(Some(1))
                .on_hover(|_: &mut Harness, _| {})
                .build(&k),
        )
        .child(
            BarChart::new("bars")
                .bar("x", f32::NAN)
                .format(pct)
                .hovered(Some(0))
                .on_hover(|_: &mut Harness, _| {})
                .build(&k),
        )
}

#[test]
fn gaps_read_as_a_dash_whatever_the_format() {
    assert_eq!(show(&(Rc::new(|v: f32| format!("{v:.0}%")) as Format), f32::NAN), "–");
    let mut rt = Runtime::new(Harness::default(), gaps, (420.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    let tree = serde_json::to_string(&rt.accessibility_json()).unwrap();
    assert!(!tree.contains("NaN"), "no format sees a gap: {tree}");
    assert!(tree.contains("\"cpu –\""), "the hovered readout dashes the gap: {tree}");
    assert!(tree.contains("\"x: –\"") && tree.contains("\"–\""), "so do a bar's item and readout: {tree}");
}

#[test]
fn static_hovered_shows_readout_and_blank_label_is_unnamed() {
    fn static_view(_: &Harness, _: &mut Cx<Harness>) -> El {
        let k = Kit::neutral(true);
        col()
            .child(
                LineChart::new("sline")
                    .label("   ")
                    .labels(["Mon", "Tue"])
                    .series("CPU", [10.0, 25.0])
                    .hovered(Some(1))
                    .build(&k),
            )
            .child(
                BarChart::new("sbar")
                    .label("")
                    .bar("Rust", 42.0)
                    .hovered(Some(0))
                    .build(&k),
            )
    }
    let mut rt = Runtime::new(Harness::default(), static_view, (420.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    let els = rt.elements();
    let sline = els.iter().find(|e| e.key.as_deref() == Some("sline")).unwrap_or_else(|| panic!("missing sline"));
    let sbar = els.iter().find(|e| e.key.as_deref() == Some("sbar")).unwrap_or_else(|| panic!("missing sbar"));
    assert_eq!(sline.label, None, "blank chart label must leave group unnamed");
    assert_eq!(sbar.label, None, "empty bar chart label must leave group unnamed");
    let tree = serde_json::to_string(&rt.accessibility_json()).unwrap_or_else(|e| panic!("json: {e}"));
    assert!(tree.contains("\"CPU 25\""), "static hovered line chart should render readout: {tree}");
    assert!(tree.contains("\"42\""), "static hovered bar chart should render readout: {tree}");
}

fn assert_no_span_overlap(
    bands: usize,
    widths: &[Option<f32>],
    plot_width: f32,
    placed: &[PlacedLabel],
    min_gap: f32,
) {
    let mut prev_idx: Option<usize> = None;
    let mut prev_end: Option<f32> = None;
    for p in placed {
        if let Some(pi) = prev_idx {
            assert!(p.index > pi, "indices must strictly increase: {placed:?}");
        }
        let w = widths[p.index].expect("placed label must be non-empty");
        let (align, span) = x_label_span(p.index, bands, w, plot_width);
        assert_eq!(p.align, align, "alignment mismatch at band {}", p.index);
        if let Some(end) = prev_end {
            assert!(
                span[0] >= end + min_gap - 1e-3,
                "overlap at band {} in width {plot_width}: prev_end={end}, span={span:?}, placed={placed:?}",
                p.index,
            );
            if p.index + 1 < bands {
                assert!(
                    span[1] <= plot_width + 0.5,
                    "interior band {} overflowed right edge {plot_width}: span={span:?}",
                    p.index,
                );
            }
        }
        prev_idx = Some(p.index);
        prev_end = Some(span[1]);
    }
}

#[test]
fn plan_x_labels_handles_empty_blank_and_single_lists() {
    assert!(plan_x_labels(0, &[], Some(200.0), None, X_LABEL_MIN_GAP).is_empty());
    assert!(plan_x_labels(5, &[], Some(200.0), None, X_LABEL_MIN_GAP).is_empty());
    let blanks = vec![None; 5];
    assert!(plan_x_labels(5, &blanks, Some(200.0), None, X_LABEL_MIN_GAP).is_empty());

    let single = vec![Some(30.0)];
    assert_eq!(
        plan_x_labels(1, &single, Some(20.0), None, X_LABEL_MIN_GAP),
        vec![PlacedLabel { index: 0, align: LabelAlign::Center }],
    );

    let sparse_one = vec![None, None, Some(24.0), None, None];
    assert_eq!(
        plan_x_labels(5, &sparse_one, Some(150.0), None, X_LABEL_MIN_GAP),
        vec![PlacedLabel { index: 2, align: LabelAlign::Center }],
    );

    // Pre-layout fallback with leading empty label never drops the only label.
    let leading_blank = vec![None, Some(24.0)];
    assert_eq!(
        plan_x_labels(2, &leading_blank, None, Some(1), X_LABEL_MIN_GAP),
        vec![PlacedLabel { index: 1, align: LabelAlign::Center }],
    );
}

#[test]
fn plan_x_labels_fits_narrow_medium_wide_and_first_last_without_overlap() {
    let widths = vec![Some(30.0); 60];

    // Ultra-narrow (only one label fits without overlap).
    let tiny = plan_x_labels(60, &widths, Some(50.0), None, X_LABEL_MIN_GAP);
    assert_eq!(tiny, vec![PlacedLabel { index: 0, align: LabelAlign::Start }]);

    // Very narrow (first and last both fit and take priority over mid-only stride).
    let pair = plan_x_labels(60, &widths, Some(80.0), None, X_LABEL_MIN_GAP);
    assert_eq!(
        pair,
        vec![
            PlacedLabel { index: 0, align: LabelAlign::Start },
            PlacedLabel { index: 59, align: LabelAlign::End },
        ],
    );
    assert_no_span_overlap(60, &widths, 80.0, &pair, X_LABEL_MIN_GAP);

    // Narrow 230 pt (issue #4023 scenario), medium 400 pt, wide 1000 pt.
    let narrow = plan_x_labels(60, &widths, Some(230.0), None, X_LABEL_MIN_GAP);
    let medium = plan_x_labels(60, &widths, Some(400.0), None, X_LABEL_MIN_GAP);
    let wide = plan_x_labels(60, &widths, Some(1000.0), None, X_LABEL_MIN_GAP);
    assert!(narrow.len() >= 3 && narrow.len() < medium.len(), "narrow={narrow:?} medium={medium:?}");
    assert!(medium.len() < wide.len() && wide.len() == DEFAULT_MAX_X_LABELS, "medium={medium:?} wide={wide:?}");
    assert_no_span_overlap(60, &widths, 230.0, &narrow, X_LABEL_MIN_GAP);
    assert_no_span_overlap(60, &widths, 400.0, &medium, X_LABEL_MIN_GAP);
    assert_no_span_overlap(60, &widths, 1000.0, &wide, X_LABEL_MIN_GAP);
    assert_eq!(narrow.first().map(|p| p.index), Some(0));
    assert_eq!(narrow.last().map(|p| p.index), Some(59));

    // Sweep widths deterministically to ensure zero overlap anywhere.
    for w in (10..=1200).step_by(13) {
        let pw = w as f32;
        let got = plan_x_labels(60, &widths, Some(pw), None, X_LABEL_MIN_GAP);
        assert!(!got.is_empty() && got.len() <= DEFAULT_MAX_X_LABELS);
        assert_no_span_overlap(60, &widths, pw, &got, X_LABEL_MIN_GAP);
    }
}

#[test]
fn plan_x_labels_respects_max_x_labels_and_variable_widths() {
    let widths = vec![Some(30.0); 60];
    assert!(plan_x_labels(60, &widths, Some(1000.0), Some(0), X_LABEL_MIN_GAP).is_empty());
    assert_eq!(plan_x_labels(60, &widths, Some(1000.0), Some(1), X_LABEL_MIN_GAP).len(), 1);
    assert_eq!(
        plan_x_labels(60, &widths, Some(1000.0), Some(2), X_LABEL_MIN_GAP)
            .iter()
            .map(|p| p.index)
            .collect::<Vec<_>>(),
        vec![0, 59],
    );
    let capped = plan_x_labels(60, &widths, Some(1000.0), Some(4), X_LABEL_MIN_GAP);
    assert!(capped.len() <= 4);
    assert_no_span_overlap(60, &widths, 1000.0, &capped, X_LABEL_MIN_GAP);

    // Explicit max above default 12 shows more labels when wide, still avoids overlap when narrow.
    let many_wide = plan_x_labels(60, &widths, Some(1400.0), Some(20), X_LABEL_MIN_GAP);
    assert!(many_wide.len() > DEFAULT_MAX_X_LABELS && many_wide.len() <= 20, "got {many_wide:?}");
    assert_no_span_overlap(60, &widths, 1400.0, &many_wide, X_LABEL_MIN_GAP);

    let many_narrow = plan_x_labels(60, &widths, Some(200.0), Some(20), X_LABEL_MIN_GAP);
    assert!(many_narrow.len() < DEFAULT_MAX_X_LABELS, "got {many_narrow:?}");
    assert_no_span_overlap(60, &widths, 200.0, &many_narrow, X_LABEL_MIN_GAP);

    // Non-finite widths fall back cleanly to default stride without panicking.
    let fallback = plan_x_labels(30, &vec![Some(20.0); 30], Some(f32::NAN), None, X_LABEL_MIN_GAP);
    assert_eq!(fallback.len(), 10);

    // Variable widths: one huge label at index 1 skips cleanly to stride 2 (0, 2, 4).
    let varied = vec![Some(20.0), Some(150.0), Some(20.0), Some(20.0), Some(20.0)];
    let got = plan_x_labels(5, &varied, Some(200.0), None, X_LABEL_MIN_GAP);
    assert_eq!(got.iter().map(|p| p.index).collect::<Vec<_>>(), vec![0, 2, 4]);
    assert_no_span_overlap(5, &varied, 200.0, &got, X_LABEL_MIN_GAP);

    // Large series terminates quickly with zero overlap.
    let huge = vec![Some(30.0); 2_000];
    let got_huge = plan_x_labels(2_000, &huge, Some(240.0), Some(2_000), X_LABEL_MIN_GAP);
    assert!(!got_huge.is_empty());
    assert_no_span_overlap(2_000, &huge, 240.0, &got_huge, X_LABEL_MIN_GAP);
}

#[test]
fn plot_width_cache_ignores_invalid_values_and_sub_half_point_jitter() {
    let mut cache = PlotWidths::default();
    let key = "cache-unit-test";
    assert!(!cache.update(key, f32::NAN));
    assert!(!cache.update(key, 0.0));
    assert!(!cache.update(key, -10.0));
    assert!(cache.update(key, 200.0));
    assert_eq!(cache.get(key), Some(200.0));
    assert!(!cache.update(key, 200.4));
    assert!(cache.update(key, 200.8));
    assert_eq!(cache.get(key), Some(200.8));
}

struct LineFitState {
    width: f32,
    count: usize,
    max_x: Option<usize>,
    hovered: Option<usize>,
    dir: Direction,
    arabic: bool,
}

fn line_fit_view(s: &LineFitState, _: &mut Cx<LineFitState>) -> El {
    let k = Kit::neutral(true);
    let labels: Vec<String> = (0..s.count)
        .map(|i| if s.arabic { format!("س {i:02}") } else { format!("12:{i:02}") })
        .collect();
    let values: Vec<f32> = (0..s.count).map(|i| (i % 10) as f32 * 10.0).collect();
    let mut chart = LineChart::new("cpu")
        .label("CPU")
        .labels(labels)
        .series("CPU", values)
        .hovered(s.hovered);
    if let Some(max) = s.max_x {
        chart = chart.max_x_labels(max);
    }
    col().items_start().child(col().dir(s.dir).w(s.width).child(chart.build(&k)))
}

fn settle_fit<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

fn rendered_x_labels<S: 'static>(rt: &Runtime<S>, prefix: &str) -> Vec<(usize, [f32; 4])> {
    let mut out: Vec<(usize, [f32; 4])> = rt
        .elements()
        .into_iter()
        .filter_map(|e| {
            let key = e.key.as_deref()?;
            let idx = key.strip_prefix(prefix)?.parse::<usize>().ok()?;
            Some((idx, e.rect))
        })
        .collect();
    out.sort_by_key(|&(i, _)| i);
    out
}

fn assert_physical_rects_non_overlapping(plot: [f32; 4], labels: &[(usize, [f32; 4])]) {
    let mut by_x: Vec<(usize, [f32; 4])> = labels.to_vec();
    by_x.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
    for (idx, r) in &by_x {
        assert!(r[2] > 0.0, "rendered label {idx} must have positive width: {r:?}");
        if by_x.len() > 1 {
            assert!(
                r[0] >= plot[0] - 1.0 && r[0] + r[2] <= plot[0] + plot[2] + 1.0,
                "label {idx} {r:?} spilled outside plot {plot:?}",
            );
        }
    }
    for pair in by_x.windows(2) {
        let (li, lr) = pair[0];
        let (ri, rr) = pair[1];
        assert!(
            rr[0] >= lr[0] + lr[2] + X_LABEL_MIN_GAP - 1.0,
            "labels {li} ({lr:?}) and {ri} ({rr:?}) overlap or crowd below gap {X_LABEL_MIN_GAP}",
        );
    }
}

#[test]
fn line_chart_auto_fits_x_labels_across_widths_and_keeps_hover_and_a11y() {
    let state = LineFitState {
        width: 230.0,
        count: 60,
        max_x: None,
        hovered: Some(7),
        dir: Direction::Ltr,
        arabic: false,
    };
    let mut rt = Runtime::new(state, line_fit_view, (1200.0, 400.0), Env::new(true, 1.0));
    settle_fit(&mut rt);

    let plot_narrow = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    assert!(plot_narrow[2] <= 230.0 && plot_narrow[2] > 150.0, "expected narrow plot inside 230 pt column: {plot_narrow:?}");
    let narrow_labels = rendered_x_labels(&rt, "cpu-x-");
    assert!(
        !narrow_labels.is_empty() && narrow_labels.len() < DEFAULT_MAX_X_LABELS,
        "230 pt column must thin below 12 labels, got {}",
        narrow_labels.len(),
    );
    assert_physical_rects_non_overlapping(plot_narrow, &narrow_labels);

    // Every label stays in the hover readout and accessible band list even when hidden on the axis.
    let tree = serde_json::to_string(&rt.accessibility_json()).unwrap();
    assert!(tree.contains("\"12:07\""), "hover readout keeps hidden label: {tree}");
    assert!(tree.contains("\"12:07: CPU 70\""), "band a11y name keeps hidden label: {tree}");
    assert!(tree.contains("\"12:59: CPU 90\""), "last band a11y name kept: {tree}");

    // Growing to medium and wide dynamically shows more non-overlapping labels.
    rt.update(|s, _| s.width = 480.0);
    settle_fit(&mut rt);
    let plot_med = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    let med_labels = rendered_x_labels(&rt, "cpu-x-");
    assert!(med_labels.len() > narrow_labels.len(), "med={} narrow={}", med_labels.len(), narrow_labels.len());
    assert_physical_rects_non_overlapping(plot_med, &med_labels);

    rt.update(|s, _| s.width = 1000.0);
    settle_fit(&mut rt);
    let plot_wide = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    let wide_labels = rendered_x_labels(&rt, "cpu-x-");
    assert_eq!(wide_labels.len(), DEFAULT_MAX_X_LABELS);
    assert_physical_rects_non_overlapping(plot_wide, &wide_labels);

    // max_x_labels(0) hides the x-axis strip while keeping readout + a11y band names.
    rt.update(|s, _| s.max_x = Some(0));
    settle_fit(&mut rt);
    assert!(rt.elements().into_iter().all(|e| e.key.as_deref() != Some("x-axis")));
    assert!(rendered_x_labels(&rt, "cpu-x-").is_empty());
    let tree = serde_json::to_string(&rt.accessibility_json()).unwrap();
    assert!(tree.contains("\"12:07\""), "readout survives max_x_labels(0)");
    assert!(tree.contains("\"12:07: CPU 70\""), "a11y survives max_x_labels(0)");

    // max_x_labels(4) caps wide chart cleanly.
    rt.update(|s, _| s.max_x = Some(4));
    settle_fit(&mut rt);
    let capped = rendered_x_labels(&rt, "cpu-x-");
    assert!(capped.len() <= 4 && !capped.is_empty());
    assert_physical_rects_non_overlapping(plot_wide, &capped);

    // Shrinking back to 230 pt with high max_x_labels still prevents overlap.
    rt.update(|s, _| {
        s.width = 230.0;
        s.max_x = Some(20);
    });
    settle_fit(&mut rt);
    let plot_shrunk = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    let shrunk = rendered_x_labels(&rt, "cpu-x-");
    assert!(shrunk.len() < DEFAULT_MAX_X_LABELS, "expected narrow chart to ignore excess cap: {}", shrunk.len());
    assert_physical_rects_non_overlapping(plot_shrunk, &shrunk);
}

#[test]
fn line_chart_auto_fits_rtl_x_labels_without_overlap() {
    let state = LineFitState {
        width: 230.0,
        count: 60,
        max_x: None,
        hovered: None,
        dir: Direction::Rtl,
        arabic: true,
    };
    let mut rt = Runtime::new(state, line_fit_view, (400.0, 400.0), Env::new(true, 1.0));
    settle_fit(&mut rt);

    let plot = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    assert!(plot[2] <= 230.0 && plot[2] > 150.0, "expected narrow RTL plot inside 230 pt column: {plot:?}");
    let labels = rendered_x_labels(&rt, "cpu-x-");
    assert!(labels.len() >= 2 && labels.len() < DEFAULT_MAX_X_LABELS, "rtl labels: {labels:?}");
    // In RTL, band 0 sits to the right of later bands and stays inside the plot.
    assert!(
        labels[0].1[0] > labels[labels.len() - 1].1[0],
        "expected RTL right-to-left order, got {labels:?}",
    );
    assert_physical_rects_non_overlapping(plot, &labels);
}

#[test]
fn line_chart_single_and_empty_labels_render_cleanly() {
    let state = LineFitState {
        width: 120.0,
        count: 1,
        max_x: None,
        hovered: None,
        dir: Direction::Ltr,
        arabic: false,
    };
    let mut rt = Runtime::new(state, line_fit_view, (300.0, 300.0), Env::new(true, 1.0));
    settle_fit(&mut rt);
    assert_eq!(rendered_x_labels(&rt, "cpu-x-").len(), 1);

    rt.update(|s, _| s.count = 0);
    settle_fit(&mut rt);
    assert!(rendered_x_labels(&rt, "cpu-x-").is_empty());
}

#[test]
fn line_chart_keeps_fitted_x_labels_across_rest_and_non_resize_updates() {
    struct RestState {
        tick: usize,
        hovered: Option<usize>,
    }

    fn rest_view(s: &RestState, _: &mut Cx<RestState>) -> El {
        let k = Kit::neutral(true);
        let labels: Vec<String> = (0..60).map(|i| format!("12:{i:02}")).collect();
        let values: Vec<f32> = (0..60).map(|i| ((i + s.tick) % 10) as f32 * 10.0).collect();
        let chart = LineChart::new("cpu")
            .label("CPU")
            .labels(labels)
            .series("CPU", values)
            .hovered(s.hovered)
            .on_hover(|s: &mut RestState, i| s.hovered = i);
        col().w_full().child(chart.build(&k))
    }

    let mut rt = Runtime::new(RestState { tick: 0, hovered: None }, rest_view, (240.0, 320.0), Env::new(true, 1.0));
    settle_fit(&mut rt);

    let plot = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    let fitted = rendered_x_labels(&rt, "cpu-x-");
    let fitted_indices: Vec<usize> = fitted.iter().map(|&(i, _)| i).collect();
    assert!(
        !fitted.is_empty() && fitted.len() < DEFAULT_MAX_X_LABELS,
        "240 pt runtime must thin below 12 labels, got {}",
        fitted.len(),
    );
    assert_physical_rects_non_overlapping(plot, &fitted);

    // Consecutive rests retain the mounted chart's cached width idempotently.
    rt.rest();
    rt.rest();

    // Update series values and hover without resizing or shifting the plot.
    rt.update(|s, _| {
        s.tick = 1;
        s.hovered = Some(5);
    });
    settle_fit(&mut rt);

    let plot_after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    assert!((plot_after[2] - plot[2]).abs() < 0.01 && (plot_after[1] - plot[1]).abs() < 0.01);
    let after = rendered_x_labels(&rt, "cpu-x-");
    let after_indices: Vec<usize> = after.iter().map(|&(i, _)| i).collect();
    assert_eq!(after_indices, fitted_indices, "x labels must keep exact fitted indices after rest");
    assert_physical_rects_non_overlapping(plot_after, &after);
}

#[test]
fn memoized_line_chart_keeps_fitted_x_labels_after_outer_commits_and_rest() {
    struct MemoState {
        outer: usize,
        chart_ver: usize,
    }

    fn memo_view(s: &MemoState, _: &mut Cx<MemoState>) -> El {
        let ver = s.chart_ver;
        let chart = rune::memo("cpu-memo", ver, move || {
            let k = Kit::neutral(true);
            let labels: Vec<String> = (0..60).map(|i| format!("12:{i:02}")).collect();
            let values: Vec<f32> = (0..60).map(|i| ((i + ver) % 10) as f32 * 10.0).collect();
            col().w_full().child(LineChart::new("cpu").label("CPU").labels(labels).series("CPU", values).build(&k))
        });
        col().w_full().child(rune::text(format!("outer-{}", s.outer)).key("outer-label")).child(chart)
    }

    let mut rt = Runtime::new(MemoState { outer: 0, chart_ver: 0 }, memo_view, (240.0, 320.0), Env::new(true, 1.0));
    settle_fit(&mut rt);
    // Rebuild the memo once after initial layout records the plot width so it settles into fitted labels.
    rt.update(|s, _| s.chart_ver = 1);
    settle_fit(&mut rt);

    let plot = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    let fitted = rendered_x_labels(&rt, "cpu-x-");
    let fitted_indices: Vec<usize> = fitted.iter().map(|&(i, _)| i).collect();
    assert!(
        !fitted.is_empty() && fitted.len() < DEFAULT_MAX_X_LABELS,
        "memoized narrow chart must thin below 12 labels, got {}",
        fitted.len(),
    );
    assert_physical_rects_non_overlapping(plot, &fitted);

    // Unrelated outer commits reuse the memoized chart subtree without rebuilding LineChart.
    for next in 1..=3 {
        rt.update(|s, _| s.outer = next);
        rt.frame(1.0 / 60.0);
    }
    rt.rest();

    // Later memo invalidation at the same width still sees the retained plot width.
    rt.update(|s, _| s.chart_ver = 2);
    settle_fit(&mut rt);

    let plot_after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("cpu-plot")).unwrap().rect;
    assert!((plot_after[2] - plot[2]).abs() < 0.01);
    let after = rendered_x_labels(&rt, "cpu-x-");
    let after_indices: Vec<usize> = after.iter().map(|&(i, _)| i).collect();
    assert_eq!(after_indices, fitted_indices, "memo invalidation after rest must keep fitted x labels");
    assert_physical_rects_non_overlapping(plot_after, &after);
}

#[test]
fn unmounting_line_chart_evicts_cached_plot_width_on_rest() {
    use std::cell::RefCell;
    use std::rc::Weak;

    struct MountState {
        mounted: bool,
        slot: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>>,
    }

    fn mount_view(s: &MountState, _: &mut Cx<MountState>) -> El {
        *s.slot.borrow_mut() = Some(Rc::downgrade(&plot_widths_slot()));
        if !s.mounted {
            return col().w_full();
        }
        let k = Kit::neutral(true);
        let labels: Vec<String> = (0..60).map(|i| format!("12:{i:02}")).collect();
        let values: Vec<f32> = (0..60).map(|i| (i % 10) as f32 * 10.0).collect();
        col().w_full().child(LineChart::new("cpu").label("CPU").labels(labels).series("CPU", values).build(&k))
    }

    let slot_cap: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>> = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        MountState { mounted: true, slot: Rc::clone(&slot_cap) },
        mount_view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    settle_fit(&mut rt);

    let weak_slot = slot_cap.borrow().clone().expect("captured runtime PlotWidths slot");
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        let w = slot.borrow().get("cpu").expect("mounted chart caches plot width");
        assert!(w > 0.0 && w <= 240.0, "expected positive narrow plot width, got {w}");
    }

    rt.rest();
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        assert!(slot.borrow().get("cpu").is_some(), "mounted chart must retain cached width across rest");
    }

    rt.update(|s, _| s.mounted = false);
    settle_fit(&mut rt);
    rt.rest();
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        let guard = slot.borrow();
        assert_eq!(guard.get("cpu"), None, "unmounted chart must be evicted on rest");
        assert_eq!(guard.0.capacity(), 0, "empty PlotWidths map must drop backing capacity on rest");
    }
}

#[test]
fn plot_width_cache_preserves_live_entries_at_capacity() {
    let mut cache = PlotWidths::default();
    let mut live = Vec::with_capacity(MAX_PLOT_WIDTHS);
    for i in 0..MAX_PLOT_WIDTHS {
        let key = format!("chart-{i}");
        let cell = cache.cell(&key);
        assert!(update_plot_width(&cell, 100.0 + i as f32));
        live.push(cell);
    }
    assert_eq!(cache.0.len(), MAX_PLOT_WIDTHS);

    // Overflowing while all 512 handles are live returns an uncached cell and skips unmounted inserts.
    let overflow = cache.cell("chart-512");
    assert_eq!(overflow.get(), None);
    assert!(update_plot_width(&overflow, 240.0));
    assert_eq!(cache.get("chart-512"), None);
    assert!(!cache.update("chart-513", 240.0));
    assert_eq!(cache.get("chart-513"), None);
    assert_eq!(cache.0.len(), MAX_PLOT_WIDTHS);

    // Every mounted live entry stays intact and shares its exact handle.
    for (i, handle) in live.iter().enumerate() {
        let key = format!("chart-{i}");
        assert_eq!(cache.get(&key), Some(100.0 + i as f32));
        assert!(Rc::ptr_eq(&cache.cell(&key), handle));
    }

    // Dropping one live handle lets capacity pressure prune only that dead entry.
    drop(live.pop());
    let reclaimed = cache.cell("chart-512");
    assert!(update_plot_width(&reclaimed, 240.0));
    assert_eq!(cache.get("chart-512"), Some(240.0));
    assert_eq!(cache.get(&format!("chart-{}", MAX_PLOT_WIDTHS - 1)), None);
    assert_eq!(cache.get("chart-0"), Some(100.0));
    assert_eq!(cache.0.len(), MAX_PLOT_WIDTHS);
}
