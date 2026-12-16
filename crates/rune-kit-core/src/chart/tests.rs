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

#[test]
fn scale_handles_extreme_f32_spans_sub_nano_ranges_and_dedups_ulp_ticks() {
    let extreme = Scale::new([f32::MIN, f32::MAX], None);
    assert_eq!((extreme.lo, extreme.hi), (f32::MIN, f32::MAX));
    assert!(!extreme.ticks.is_empty());
    assert!(extreme.ticks.iter().all(|t| t.is_finite()));
    assert!(extreme.ticks.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(extreme.frac(0.0), 0.5);
    assert_eq!(extreme.frac(f32::MIN), 0.0);
    assert_eq!(extreme.frac(f32::MAX), 1.0);
    assert_eq!(extreme.frac(f32::NAN), 0.0);
    assert_eq!(extreme.frac(f32::INFINITY), 1.0);
    assert_eq!(extreme.frac(f32::NEG_INFINITY), 0.0);

    let max_only = Scale::new([f32::MAX], None);
    assert_eq!((max_only.lo, max_only.hi), (0.0, f32::MAX));
    assert!(!max_only.ticks.is_empty() && max_only.ticks.iter().all(|t| t.is_finite()));
    assert!(max_only.ticks.windows(2).all(|w| w[0] < w[1]));
    assert!(nice(f32::MAX).is_finite());
    assert_eq!(nice(f32::MAX), f32::MAX);

    let sub_nano = Scale::new([1e-12, 4e-12], None);
    assert_eq!(sub_nano.lo, 0.0);
    assert!(sub_nano.hi >= 4e-12 && sub_nano.hi < 1e-11, "got {sub_nano:?}");
    assert!(sub_nano.ticks.len() >= 2 && sub_nano.ticks.windows(2).all(|w| w[0] < w[1]));
    assert!((nice(1e-12) - 1e-12).abs() <= 1e-18);

    let sub_nano_range = Scale::new([], Some([2e-12, 5e-12]));
    assert_eq!((sub_nano_range.lo, sub_nano_range.hi), (2e-12, 5e-12));
    assert!(sub_nano_range.ticks.len() >= 2 && sub_nano_range.ticks.windows(2).all(|w| w[0] < w[1]));

    let min_sub = f32::from_bits(1);
    let tiny = Scale::new([min_sub], None);
    assert_eq!((tiny.lo, tiny.hi), (0.0, min_sub));
    assert!(tiny.ticks.windows(2).all(|w| w[0] < w[1]));

    let one_next = f32::from_bits(1.0_f32.to_bits() + 1);
    let ulp = Scale::new([], Some([1.0, one_next]));
    assert_eq!((ulp.lo, ulp.hi), (1.0, one_next));
    assert!(!ulp.ticks.is_empty() && ulp.ticks.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(ulp.frac(1.0), 0.0);
    assert_eq!(ulp.frac(one_next), 1.0);

    let max_prev = f32::from_bits(f32::MAX.to_bits() - 1);
    let high_ulp = Scale::new([], Some([max_prev, f32::MAX]));
    assert!(!high_ulp.ticks.is_empty() && high_ulp.ticks.iter().all(|t| t.is_finite()));
    assert!(high_ulp.ticks.windows(2).all(|w| w[0] < w[1]));

    let degenerate = Scale { lo: 5.0, hi: 5.0, ticks: vec![5.0] };
    assert_eq!(degenerate.frac(5.0), 0.0);
    assert_eq!(degenerate.frac(f32::INFINITY), 1.0);
    assert_eq!(degenerate.frac(f32::NEG_INFINITY), 0.0);
    assert_eq!(degenerate.frac(f32::NAN), 0.0);
}

#[test]
fn chart_builders_ignore_non_finite_height_and_invalid_line_width() {
    let bar = BarChart::new("b").height(200.0).height(f32::NAN).height(f32::INFINITY).height(f32::NEG_INFINITY);
    assert_eq!(bar.height, 200.0);
    assert_eq!(BarChart::new("b").height(f32::NAN).height, 160.0);
    assert_eq!(BarChart::new("b").height(0.0).height, 1.0);
    assert_eq!(BarChart::new("b").height(-25.0).height, 1.0);

    let line = LineChart::new("l")
        .height(220.0)
        .height(f32::NAN)
        .height(f32::INFINITY)
        .height(f32::NEG_INFINITY)
        .line_width(3.5)
        .line_width(0.0)
        .line_width(-2.0)
        .line_width(f32::NAN)
        .line_width(f32::INFINITY)
        .line_width(f32::NEG_INFINITY);
    assert_eq!(line.height, 220.0);
    assert_eq!(line.width, 3.5);
    assert_eq!(LineChart::new("l").height(f32::NAN).height, 160.0);
    assert_eq!(LineChart::new("l").height(-5.0).height, 1.0);
    assert_eq!(LineChart::new("l").line_width(0.0).width, 2.0);
    assert_eq!(LineChart::new("l").line_width(f32::NAN).width, 2.0);

    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            let k = Kit::neutral(true);
            col()
                .child(BarChart::new("hb").bar("a", 1.0).height(120.0).height(f32::NAN).build(&k))
                .child(
                    LineChart::new("hl")
                        .labels(["a", "b"])
                        .series("s", [1.0, 2.0])
                        .height(96.0)
                        .height(f32::INFINITY)
                        .line_width(f32::NAN)
                        .build(&k),
                )
        },
        (320.0, 400.0),
        Env::new(true, 1.0),
    );
    settle_fit(&mut rt);
    let els = rt.elements();
    let hb = els.iter().find(|e| e.key.as_deref() == Some("hb-plot")).unwrap().rect;
    let hl = els.iter().find(|e| e.key.as_deref() == Some("hl-plot")).unwrap().rect;
    assert!((hb[3] - 120.0).abs() < 0.5, "expected bar plot height 120, got {hb:?}");
    assert!((hl[3] - 96.0).abs() < 0.5, "expected line plot height 96, got {hl:?}");
}

#[test]
fn sibling_line_charts_with_duplicate_keys_settle_without_160hz_rebuild_storm_and_clean_up_on_rest() {
    use std::cell::{Cell, RefCell};
    use std::rc::Weak;

    struct DupState {
        mounted: bool,
        builds: Rc<Cell<usize>>,
        slot: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>>,
    }

    fn dup_view(s: &DupState, _: &mut Cx<DupState>) -> El {
        s.builds.set(s.builds.get() + 1);
        *s.slot.borrow_mut() = Some(Rc::downgrade(&plot_widths_slot()));
        if !s.mounted {
            return col().w_full();
        }
        let k = Kit::neutral(true);
        let labels: Vec<String> = (0..60).map(|i| format!("12:{i:02}")).collect();
        let values: Vec<f32> = (0..60).map(|i| (i % 10) as f32 * 10.0).collect();
        let narrow = LineChart::new("cpu").label("CPU narrow").labels(labels.clone()).series("CPU", values.clone());
        let wide = LineChart::new("cpu").label("CPU wide").labels(labels.clone()).series("CPU", values.clone());
        let literal = LineChart::new("cpu#1").label("CPU #1").labels(labels).series("CPU", values);
        col()
            .w_full()
            .items_start()
            .child(col().key("left").w(200.0).child(narrow.build(&k)))
            .child(col().key("right").w(600.0).child(wide.build(&k)))
            .child(col().key("literal").w(400.0).child(literal.build(&k)))
    }

    let builds = Rc::new(Cell::new(0));
    let slot_cap: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>> = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        DupState { mounted: true, builds: Rc::clone(&builds), slot: Rc::clone(&slot_cap) },
        dup_view,
        (700.0, 800.0),
        Env::new(true, 1.0),
    );
    settle_fit(&mut rt);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);

    let weak_slot = slot_cap.borrow().clone().expect("captured runtime PlotWidths slot");
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        let guard = slot.borrow();
        let w0 = guard.get("cpu").expect("first sibling caches width under base key");
        let w1 = guard.get_ordinal("cpu", 1).expect("second sibling caches width under overflow ordinal");
        let w_lit = guard.get("cpu#1").expect("literal cpu#1 chart keeps its own base key");
        assert!(w0 > 0.0 && w0 <= 200.0, "expected narrow width <= 200, got {w0}");
        assert!(w_lit > w0 + 100.0 && w_lit <= 400.0, "expected cpu#1 width in ({}, 400], got {w_lit}", w0 + 100.0);
        assert!(w1 > w_lit + 100.0 && w1 <= 600.0, "expected wide width in ({}, 600], got {w1}", w_lit + 100.0);
    }

    let commits_settled = rt.stats.commits;
    let builds_settled = builds.get();
    for _ in 0..20 {
        let _ = rt.frame(1.0 / 160.0);
    }
    assert_eq!(rt.stats.commits, commits_settled, "duplicate-key siblings must not trigger follow-up commits");
    assert_eq!(builds.get(), builds_settled, "duplicate-key siblings must not rebuild once settled");

    rt.rest();
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        let guard = slot.borrow();
        assert!(guard.get("cpu").is_some() && guard.get("cpu#1").is_some() && guard.get_ordinal("cpu", 1).is_some());
        assert_eq!(guard.1, 0);
        assert!(guard.2.is_empty() && guard.2.capacity() == 0);
    }

    rt.update(|s, _| s.mounted = false);
    settle_fit(&mut rt);
    rt.rest();
    {
        let slot = weak_slot.upgrade().expect("runtime PlotWidths slot live");
        let guard = slot.borrow();
        assert!(guard.0.is_empty() && guard.0.capacity() == 0);
        assert!(guard.3.is_empty() && guard.3.capacity() == 0);
        assert_eq!(guard.1, 0);
        assert!(guard.2.is_empty() && guard.2.capacity() == 0);
    }

    // Same-commit discarded passes reuse the lowest dead ordinal and pop trailing dead entries.
    let mut cache = PlotWidths::default();
    let (p0, p1, p2, p_lit) = (Rc::new(()), Rc::new(()), Rc::new(()), Rc::new(()));
    let (c0, c1, c2) = (cache.claim_cell("cpu", &p0), cache.claim_cell("cpu", &p1), cache.claim_cell("cpu", &p2));
    let c_lit = cache.claim_cell("cpu#1", &p_lit);
    assert!(!Rc::ptr_eq(&c0, &c1) && !Rc::ptr_eq(&c1, &c2) && !Rc::ptr_eq(&c1, &c_lit));
    assert_eq!(cache.2.get("cpu").map(Vec::len), Some(3));
    drop(p1);
    drop(p2);
    let p1_new = Rc::new(());
    let c1_reused = cache.claim_cell("cpu", &p1_new);
    assert!(Rc::ptr_eq(&c1, &c1_reused), "dead slot 1 must be reused");
    assert_eq!(cache.2.get("cpu").map(Vec::len), Some(2), "trailing dead slot 2 must be popped");

    // Shared claim and width budgets stay bounded by MAX_PLOT_WIDTHS across 1,000 duplicate claims.
    let mut capped = PlotWidths::default();
    let (mut live_passes, mut live_cells) = (Vec::with_capacity(1_000), Vec::with_capacity(1_000));
    for i in 0..1_000 {
        let p = Rc::new(());
        live_cells.push(capped.claim_cell(&format!("dup-{}", i % 8), &p));
        live_passes.push(p);
    }
    let retained: usize = capped.2.values().map(Vec::len).sum();
    assert!(retained <= MAX_PLOT_WIDTHS);
    assert_eq!(retained, MAX_PLOT_WIDTHS);
    assert_eq!((capped.0.len(), capped.3.len()), (8, MAX_PLOT_WIDTHS - 8));
    assert_eq!(live_cells[MAX_PLOT_WIDTHS].get(), None);
    assert!(!capped.update("extra-after-cap", 200.0));

    // Dropping the last live entry of one key lets a sibling key reclaim both claim and width slots.
    live_passes.truncate(MAX_PLOT_WIDTHS - 1);
    live_cells.truncate(MAX_PLOT_WIDTHS - 1);
    let reclaim_pass = Rc::new(());
    let reclaimed = capped.claim_cell("dup-0", &reclaim_pass);
    assert!(update_plot_width(&reclaimed, 123.0));
    assert_eq!(capped.get_ordinal("dup-0", 64), Some(123.0));
    assert_eq!(capped.get_ordinal("dup-7", 63), None);
    assert_eq!(capped.2.values().map(Vec::len).sum::<usize>(), MAX_PLOT_WIDTHS);
    assert_eq!(capped.0.len() + capped.3.len(), MAX_PLOT_WIDTHS);

    // Single-key duplicate claims also cap total retained weak tokens at MAX_PLOT_WIDTHS.
    let mut single = PlotWidths::default();
    let (mut s_passes, mut s_cells) = (Vec::with_capacity(1_000), Vec::with_capacity(1_000));
    for _ in 0..1_000 {
        let p = Rc::new(());
        s_cells.push(single.claim_cell("dup", &p));
        s_passes.push(p);
    }
    assert_eq!(single.2.get("dup").map(Vec::len), Some(MAX_PLOT_WIDTHS));
    assert_eq!(single.2.values().map(Vec::len).sum::<usize>(), MAX_PLOT_WIDTHS);
    assert_eq!((single.0.len(), single.3.len()), (1, MAX_PLOT_WIDTHS - 1));
    assert_eq!(s_cells[MAX_PLOT_WIDTHS].get(), None);
}
