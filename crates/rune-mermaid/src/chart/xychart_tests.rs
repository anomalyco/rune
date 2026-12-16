use super::*;
use crate::MAX_ITEMS;

fn chart(src: &str) -> XyChart {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::XyChart(x)) => x,
        _ => panic!("not an xy chart: {src:?}"),
    }
}

#[test]
fn axes_and_series() {
    let x = chart(
        "xychart-beta\n    title \"Sales Revenue\"\n    x-axis [jan, feb, \"mar, apr\", may]\n    y-axis \"Revenue (in $)\" 4000 --> 11000\n    bar [5000, 6000, 7500, 8200]\n    line \"Trend\" [5000, 6000.5, -7500, 8200]\n    line [1, two, 3]\n    bar oops",
    );
    assert_eq!(x.title.as_deref(), Some("Sales Revenue"));
    assert!(!x.horizontal);
    assert_eq!(x.bands, ["jan", "feb", "mar, apr", "may"]);
    assert_eq!(x.y_title, "Revenue (in $)");
    assert_eq!(x.y_range, Some([4000.0, 11000.0]));
    assert_eq!(x.series.len(), 2, "series that don't read are skipped");
    assert_eq!((x.series[1].kind, x.series[1].name.as_str()), (Kind::Line, "Trend"));
    assert_eq!(x.series[1].values[2], -7500.0);

    let h = chart("xychart-beta horizontal\n    x-axis \"Score\" 10 --> 0\n    y-axis Votes\n    bar [3, 5]");
    assert!(h.horizontal);
    assert_eq!((h.x_title.as_str(), h.x_range), ("Score", Some([0.0, 10.0])));
    assert_eq!((h.y_title.as_str(), h.y_range), ("Votes", None));
    assert!(crate::parse("xychart-beta\n    title Nothing\n    x-axis [a, b]").is_none());
    let budget = format!("xychart-beta\n    bar [{}]", vec!["1"; MAX_ITEMS + 1].join(", "));
    assert!(crate::parse(&budget).is_none());
}

#[test]
fn the_value_axis_rounds_out_and_takes_in_zero() {
    let series = |v: &[f32]| vec![Series { kind: Kind::Bar, name: String::new(), values: v.to_vec() }];
    assert_eq!(scale(None, &series(&[3.0, 47.0])), ([0.0, 50.0], vec![0.0, 10.0, 20.0, 30.0, 40.0, 50.0]));
    let ([lo, hi], ticks) = scale(None, &series(&[-12.0, 30.0]));
    assert!(lo <= -12.0 && hi >= 30.0 && ticks.contains(&0.0));
    assert_eq!(scale(Some([4000.0, 11000.0]), &series(&[5000.0])).1.first(), Some(&4000.0));

    // Data spanning -0.1..=4.9 snaps outward by step=1.0 to [-1.0, 5.0] without recomputing step=2.0,
    // keeping ticks aligned to both endpoints and zero.
    assert_eq!(
        scale(None, &series(&[-0.1, 4.9])),
        ([-1.0, 5.0], vec![-1.0, 0.0, 1.0, 2.0, 3.0, 4.0, 5.0])
    );

    // Decimal lower bound `0.6` with `step = 0.2` (`0.6f32 / 0.2f32 == 3.0000002`) keeps its boundary tick.
    let ([lo_d, hi_d], ticks_d) = scale(Some([0.6, 1.4]), &series(&[1.0]));
    assert_eq!([lo_d, hi_d], [0.6, 1.4]);
    assert!((ticks_d[0] - 0.6).abs() < 1e-5, "ticks_d={ticks_d:?}");
    assert!((ticks_d.last().copied().unwrap() - 1.4).abs() < 1e-5, "ticks_d={ticks_d:?}");
}

#[test]
fn bars_rise_with_their_values_upright_and_on_their_side() {
    let paint = DiagramStyle::neutral(false);
    for (src, horizontal) in [("xychart-beta\nx-axis [low, high]\nbar [1, 9]", false), ("xychart-beta horizontal\nx-axis [low, high]\nbar [1, 9]", true)] {
        let s = crate::scene(src, &paint, None).unwrap();
        let at = |t: &str| s.labels.iter().find(|l| l.text == t).unwrap().at;
        if horizontal {
            assert!(at("low")[1] < at("high")[1], "bands run down");
        } else {
            assert!(at("low")[0] < at("high")[0], "bands run across");
        }
    }
}

#[test]
fn scales_and_draws_extreme_ranges_and_infinite_width() {
    let series = vec![Series { kind: Kind::Bar, name: String::new(), values: vec![-3e38, 3e38] }];
    let ([lo, hi], ticks) = scale(None, &series);
    assert!(lo.is_finite() && hi.is_finite() && lo <= -3e38 && hi >= 3e38);
    assert!(!ticks.is_empty());
    assert!(ticks.iter().all(|t| t.is_finite() && *t >= lo && *t <= hi));
    assert!(ticks.contains(&0.0), "ticks={ticks:?}");

    for horizontal in [false, true] {
        let header = if horizontal { "xychart-beta horizontal" } else { "xychart-beta" };
        let src = format!("{header}\nx-axis -3e38 --> 3e38\ny-axis -3e38 --> 3e38\nbar [-3e38, 3e38]");
        let paint = DiagramStyle { max_width: f32::INFINITY, ..DiagramStyle::neutral(false) };
        let s = crate::scene(&src, &paint, None).unwrap();
        assert!(s.size.iter().all(|v| v.is_finite() && *v > 0.0), "horizontal={horizontal}: {:?}", s.size);
        assert!(s.labels.iter().all(|l| l.at[0].is_finite() && l.at[1].is_finite()));
        super::super::tests::assert_finite_scene(&s, &format!("xychart horizontal={horizontal}"));
        for max_width in [f32::NAN, f32::NEG_INFINITY, 34.0, f32::MAX] {
            let paint = DiagramStyle { max_width, ..DiagramStyle::neutral(false) }.min_scale(0.0);
            let s = crate::scene(&src, &paint, None).unwrap();
            super::super::tests::assert_finite_scene(
                &s,
                &format!("xychart horizontal={horizontal} max_width={max_width}"),
            );
        }
    }
}
