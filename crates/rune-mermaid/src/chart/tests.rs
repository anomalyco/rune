use super::*;
use crate::canvas::measure;

#[test]
fn ink_reads_on_every_series_fill() {
    for dark in [false, true] {
        let paint = DiagramStyle::neutral(dark);
        for i in 0..12 {
            for fill in [solid(&paint, hue(i)), soft(&paint, hue(i))] {
                let diff = (ink(fill).to_oklab()[0] - fill.to_oklab()[0]).abs();
                assert!(diff > 0.35, "dark={dark} series {i}: {diff}");
            }
        }
    }
}

#[test]
fn axis_labels_stay_inside_and_never_overlap() {
    let paint = DiagramStyle::neutral(false);
    let mut c = Canvas::default();
    let ticks: Vec<(f32, Measured)> = [0.0, 10.0, 60.0, 200.0].iter().map(|&x| (x, measure("2024-01-01", paint.font))).collect();
    axis_x(&mut c, &ticks, [0.0, 200.0], [0.0, 100.0], paint.font, &paint);
    let xs: Vec<f32> = c.labels.iter().map(|l| l.at[0]).collect();
    assert!(c.labels.len() < 4, "the tick at 10 crowds the first: {xs:?}");
    for l in &c.labels {
        assert!(l.at[0] >= 0.0 && l.at[0] + l.size[0] <= 200.0 + 0.01, "{xs:?}");
    }
    for w in c.labels.windows(2) {
        assert!(w[1].at[0] >= w[0].at[0] + w[0].size[0], "{xs:?}");
    }
}

pub(super) fn assert_finite_scene(s: &crate::canvas::Scene, ctx: &str) {
    assert!(s.size.iter().all(|v| v.is_finite() && *v > 0.0), "{ctx}: size={:?}", s.size);
    assert!(s.full.iter().all(|v| v.is_finite() && *v > 0.0), "{ctx}: full={:?}", s.full);
    assert!(s.scale.is_finite() && s.scale > 0.0, "{ctx}: scale={}", s.scale);
    assert!(s.ops_offset.iter().all(|v| v.is_finite()), "{ctx}: ops_offset={:?}", s.ops_offset);
    assert!(
        s.labels.iter().all(|l| l.at.iter().chain(&l.size).all(|v| v.is_finite())),
        "{ctx}: non-finite label",
    );
    assert!(
        s.pieces.iter().all(|p| p.at.iter().chain(&p.size).all(|v| v.is_finite())),
        "{ctx}: non-finite piece",
    );
    for op in &s.ops {
        match op {
            crate::canvas::Op::Fill(pts, _) | crate::canvas::Op::Stroke { points: pts, .. } => {
                assert!(pts.iter().all(|p| p[0].is_finite() && p[1].is_finite()), "{ctx}: non-finite op point");
            }
        }
    }
    let mut buf = Vec::new();
    crate::wire::encode_scene_result(&Ok(s.clone()), None, true, &mut buf)
        .unwrap_or_else(|e| panic!("{ctx}: wire encode failed: {e:?}"));
}

#[test]
fn degenerate_font_metrics_stay_finite_positive_and_round_trip() {
    use crate::canvas::model::{mono_size, title_font};

    let base = DiagramStyle::neutral(false);
    let clean = sanitize_font(TextStyle {
        size: f32::NAN,
        weight: f32::NAN,
        line_height: -3.0,
        ..base.font
    });
    assert_eq!((clean.size, clean.weight, clean.line_height), (13.0, 400.0, 0.0));
    let clamped = sanitize_font(TextStyle {
        size: 0.1,
        weight: 2000.0,
        line_height: f32::MAX,
        ..base.font
    });
    assert_eq!((clamped.size, clamped.weight, clamped.line_height), (0.5, 1000.0, 4096.0));
    let neg_weight = sanitize_font(TextStyle {
        size: f32::MAX,
        weight: -10.0,
        line_height: f32::INFINITY,
        ..base.font
    });
    assert_eq!((neg_weight.size, neg_weight.weight, neg_weight.line_height), (1024.0, 0.0, 0.0));
    assert_eq!(mono_size(TextStyle::new(0.5, 400.0)), 0.5);
    assert_eq!(mono_size(TextStyle::new(f32::NAN, 400.0)), 12.0);
    let max_paint = DiagramStyle { font: TextStyle::new(f32::MAX, 400.0).lh(f32::MAX), ..base };
    let tf = title_font(&max_paint);
    assert_eq!((tf.size, tf.weight, tf.line_height), (1024.0, 600.0, 4096.0));
    let auto_tf = title_font(&DiagramStyle { font: TextStyle::new(13.0, 400.0), ..base });
    assert_eq!((auto_tf.size, auto_tf.line_height), (14.0, 0.0));

    let diagrams = [
        ("class", "classDiagram\n  class Service {\n    <<interface>>\n    +field\n    +run()\n  }\n  Service --> Repo"),
        ("requirement", "requirementDiagram\n  requirement r {\n    id: 1\n  }\n  element e {\n    type: code\n  }\n  e - verifies -> r"),
        ("sequence", "sequenceDiagram\n  autonumber\n  Alice->>Bob: ping\n  Note over Alice,Bob: sync\n  Bob-->>Alice: pong"),
        ("pie", "pie showData\n  title Share\n  \"A\" : 60\n  \"B\" : 40"),
        ("git", "gitGraph\n  commit id: \"A\" tag: \"v1\"\n  branch dev\n  checkout dev\n  commit id: \"B\""),
        ("quadrant", "quadrantChart\n  title Matrix\n  x-axis Low --> High\n  y-axis Cold --> Hot\n  quadrant-1 Q1\n  quadrant-3 Q3\n  P: [0.5, 0.5]"),
    ];
    let mut buf = Vec::new();
    for (kind, src) in diagrams {
        for size in [0.5_f32, 1.0, 2.0, f32::NAN, -4.0, f32::MAX] {
            for line_height in [0.0_f32, 1.0, f32::NAN, f32::MAX] {
                let mut paint = base;
                paint.font = TextStyle { size, line_height, ..base.font };
                let ctx = format!("{kind} size={size} lh={line_height}");
                let s = crate::scene(src, &paint, None).unwrap_or_else(|| panic!("{ctx}: no scene"));
                assert_finite_scene(&s, &ctx);
                assert!(!s.labels.is_empty(), "{ctx}: expected labels");
                buf.clear();
                crate::wire::encode_scene_result(&Ok(s.clone()), None, true, &mut buf)
                    .unwrap_or_else(|e| panic!("{ctx}: encode failed: {e:?}"));
                let dec = crate::wire::decode_scene_result(&buf, base.font)
                    .unwrap_or_else(|e| panic!("{ctx}: decode failed: {e:?}"))
                    .result
                    .unwrap_or_else(|e| panic!("{ctx}: decoded err: {e:?}"));
                assert_eq!(dec.labels.len(), s.labels.len(), "{ctx}: label count mismatch");
                for (l, d) in s.labels.iter().zip(&dec.labels) {
                    assert!(
                        l.font.size.is_finite() && (0.5..=1024.0).contains(&l.font.size),
                        "{ctx}: size={}",
                        l.font.size,
                    );
                    assert!(
                        l.font.weight.is_finite() && (0.0..=1000.0).contains(&l.font.weight),
                        "{ctx}: weight={}",
                        l.font.weight,
                    );
                    assert!(
                        l.font.line_height.is_finite() && (0.0..=4096.0).contains(&l.font.line_height),
                        "{ctx}: lh={}",
                        l.font.line_height,
                    );
                    let ms = mono_size(l.font);
                    assert!(ms.is_finite() && ms > 0.0, "{ctx}: mono_size={ms}");
                    assert_eq!(
                        (d.font.size, d.font.weight, d.font.line_height),
                        (l.font.size, l.font.weight, l.font.line_height),
                        "{ctx}: wire font mismatch",
                    );
                }
            }
        }
    }
}

#[test]
fn pie_legend_rows_scale_with_large_auto_line_height_and_sanitized_style_encodes() {
    let base = DiagramStyle::neutral(false);
    let mut paint = base;
    paint.font = TextStyle::new(f32::MAX, 400.0); // line_height == 0.0 (auto)
    let s = crate::scene("pie showData\n  \"A\" : 60\n  \"B\" : 40", &paint, None).expect("pie scene");
    assert_finite_scene(&s, "pie large auto lh");
    let find = |t: &str| s.labels.iter().find(|l| l.text == t).unwrap_or_else(|| panic!("missing {t}"));
    let (a, b) = (find("A"), find("B"));
    assert!(b.at[1] >= a.at[1] + a.size[1], "legend rows overlap: a={a:?} b={b:?}");
    assert!(b.at[1] - a.at[1] >= 1024.0, "legend pitch did not scale: dy={}", b.at[1] - a.at[1]);

    // Sanitized fonts and non-negative/infinite widths satisfy strict wire style encoding.
    let mut buf = Vec::new();
    for size in [0.0_f32, -4.0, f32::NAN, f32::MAX] {
        for max_width in [0.0_f32, 680.0, f32::INFINITY, f32::MAX] {
            let style = DiagramStyle {
                font: sanitize_font(TextStyle { size, weight: f32::NAN, line_height: f32::NAN, ..base.font }),
                max_width,
                min_scale: 0.75,
                ..base
            };
            buf.clear();
            crate::wire::encode_style_request(&style, None, None, &mut buf).expect("sanitized style encodes");
            let dec = crate::wire::decode_style_request(&buf).expect("sanitized style decodes");
            assert_eq!(dec.style.font.size, style.font.size);
            assert_eq!(dec.style.max_width, max_width);
        }
    }
}
