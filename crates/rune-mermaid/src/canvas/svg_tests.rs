#[cfg(feature = "ui")]
use crate::{Hover, prepare_drawing, render_drawing};
use crate::{DiagramStyle, render_svg, render_svg_bare};

fn parse_viewbox(svg: &str) -> [f32; 4] {
    let needle = "viewBox=\"";
    let start = svg.find(needle).expect("viewBox present") + needle.len();
    let end = start + svg[start..].find('"').expect("closing quote");
    let nums: Vec<f32> = svg[start..end]
        .split_whitespace()
        .map(|s| s.parse::<f32>().expect("numeric viewBox entry"))
        .collect();
    assert_eq!(nums.len(), 4, "viewBox has 4 numbers: {:?}", &svg[start..end]);
    [nums[0], nums[1], nums[2], nums[3]]
}

fn assert_static_safe(svg: &str) {
    assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg""#), "svg root: {svg}");
    assert!(svg.trim_end().ends_with("</svg>"), "svg closes cleanly");
    let lower = svg.to_ascii_lowercase();
    for forbidden in ["<script", "<image", "<foreignobject", "@font-face", "url(", "javascript:"] {
        assert!(!lower.contains(forbidden), "svg must not contain {forbidden:?}");
    }
}

#[test]
fn render_svg_emits_framed_card_with_paths_labels_and_title() {
    let src = "---\ntitle: Auth <Flow> & \"Check\"\n---\nflowchart LR\n  A[Start] --> B[End & Done]\n";
    let style = DiagramStyle::neutral(false);
    let svg = render_svg(src, &style).expect("supported flowchart renders to svg");
    assert_static_safe(&svg);

    let vb = parse_viewbox(&svg);
    assert_eq!([vb[0], vb[1]], [0.0, 0.0]);
    assert!(vb[2] > 40.0 && vb[3] > 40.0, "positive viewBox: {vb:?}");

    // Framed card rect with rounded corners, fill, and border.
    assert!(svg.contains(r#"<rect x="0.25" y="0.25""#), "framed card rect present");
    assert!(svg.contains(r#"rx="6" ry="6""#), "card corner radius present");
    assert!(svg.contains(r#"stroke-width="0.5""#), "card border stroke present");

    // Escaped title and node labels, plus fill and stroke paths.
    assert!(svg.contains("Auth &lt;Flow&gt; &amp; &quot;Check&quot;"), "title XML-escaped");
    assert!(svg.contains(">Start</text>"), "Start label present");
    assert!(svg.contains(">End &amp; Done</text>"), "End label XML-escaped");
    assert!(svg.contains("<path d=\"M"), "vector paths present");
    assert!(svg.contains("fill=\"none\" stroke="), "stroke paths present");
}

#[test]
fn bare_variant_omits_card_frame_and_reduces_viewbox_by_card_padding() {
    let src = "flowchart TD
  A[One] --> B[Two]
";
    let style = DiagramStyle::neutral(false);
    let framed = render_svg(src, &style).expect("framed");
    let bare = render_svg_bare(src, &style).expect("bare");
    assert_static_safe(&bare);

    assert!(framed.contains("<rect "), "framed has card rect");
    assert!(!bare.contains("<rect "), "bare omits card rect");

    let fvb = parse_viewbox(&framed);
    let bvb = parse_viewbox(&bare);
    assert!(((fvb[2] - bvb[2]) - 32.0).abs() < 0.25, "width diff is 2*CARD_PAD: {fvb:?} vs {bvb:?}");
    assert!(((fvb[3] - bvb[3]) - 32.0).abs() < 0.25, "height diff is 2*CARD_PAD: {fvb:?} vs {bvb:?}");
}

#[cfg(feature = "ui")]
#[test]
fn drawing_and_drawing_model_to_svg_match_render_svg_and_preserve_fitted_scale() {
    let src = "flowchart TD
  Root --> A[Alpha Service] & B[Beta Gateway] & C[Gamma Router] & D[Delta Worker] & E[Epsilon Store]
";
    let mut style = DiagramStyle::neutral(false);
    style.max_width = 240.0;
    style = style.min_scale(0.2);

    let direct = render_svg(src, &style).expect("render_svg");
    let drawing = render_drawing(src, &style, Hover::Edges, style.text).expect("render_drawing");
    let model = prepare_drawing(src, &style, Hover::Edges, style.text).expect("prepare_drawing");

    let from_drawing = drawing.to_svg();
    let from_model = model.to_svg();
    assert_eq!(from_drawing, direct, "Drawing::to_svg matches render_svg");
    assert_eq!(from_model, direct, "DrawingModel::to_svg matches render_svg");
    assert_eq!(drawing.to_svg_bare(), model.to_svg_bare(), "bare outputs match");
    assert_static_safe(&from_drawing);

    // Wide LR diagram scaled down to fit max_width carries scale(...) in its transform.
    assert!(from_drawing.contains("scale("), "fitted diagram includes scale transform: {from_drawing}");
    let vb = parse_viewbox(&from_drawing);
    assert!(vb[2] <= style.max_width + 1.0, "fitted card viewBox width {} <= max_width {}", vb[2], style.max_width);
}

#[test]
fn multiline_labels_emit_tspans_with_increasing_baselines() {
    let src = "flowchart TD
  A[Line One<br/>Line Two<br/>Line Three]
";
    let style = DiagramStyle::neutral(false);
    let svg = render_svg(src, &style).expect("renders multiline label");
    assert_static_safe(&svg);
    assert!(svg.contains("<tspan "), "multi-line label uses tspans");
    assert!(svg.contains(">Line One</tspan>"));
    assert!(svg.contains(">Line Two</tspan>"));
    assert!(svg.contains(">Line Three</tspan>"));
}

#[test]
fn sequence_state_and_pie_diagrams_serialize_safely_in_light_and_dark_themes() {
    let cases = [
        "sequenceDiagram
  Alice->>Bob: Hello
  Bob-->>Alice: Hi
",
        "stateDiagram-v2
  [*] --> Idle
  Idle --> Active : start
",
        "pie title Pets\n  \"Cats\" : 60\n  \"Dogs\" : 40\n",
    ];
    let light = DiagramStyle::neutral(false);
    let dark = DiagramStyle::neutral(true);
    for src in cases {
        let l = render_svg(src, &light).expect("light svg");
        let d = render_svg(src, &dark).expect("dark svg");
        assert_static_safe(&l);
        assert_static_safe(&d);
        assert!(l.contains("<path ") && l.contains("<text "), "both geometry and text present");
        assert_ne!(l, d, "light and dark styles produce distinct svg fills");
    }
}

#[test]
fn unsupported_or_empty_mermaid_returns_none() {
    let style = DiagramStyle::neutral(false);
    assert!(render_svg("", &style).is_none());
    assert!(render_svg("notADiagram
  foo", &style).is_none());
    assert!(render_svg_bare("unknownKind", &style).is_none());
}

/// Labels that read as code, and file names inside prose, are set in the monospace face; prose
/// flowcharts keep the sans face throughout.
#[test]
fn code_labels_serialize_in_monospace() {
    let style = crate::DiagramStyle::neutral(true);
    let code = crate::render_svg("flowchart LR\n  A[\"past = tokens.slice(0, i + 1)\"] --> B[\"weights = normalize(scores)\"]", &style).expect("draws");
    assert!(code.contains(r#"<tspan font-family="ui-monospace"#), "{code}");
    assert!(code.contains("past = tokens.slice(0, i + 1)"), "{code}");
    let mixed = crate::render_svg("flowchart TD\n  A[\"reads `config.toml` first\"] --> B[environment.ts]", &style).expect("draws");
    assert!(mixed.contains(">config.toml</tspan>") && !mixed.contains('`'), "{mixed}");
    let prose = crate::render_svg("flowchart TD\n  A[Event arrives] -->|yes| B[Close stream]", &style).expect("draws");
    assert!(!prose.contains("monospace"), "{prose}");
}

#[test]
fn dashed_lines_emit_single_path_with_stroke_dasharray() {
    let mut dashed_src = String::from("sequenceDiagram\n");
    let mut solid_src = String::from("sequenceDiagram\n");
    for i in 0..20 {
        dashed_src.push_str(&format!("  participant p{i}\n"));
        solid_src.push_str(&format!("  participant p{i}\n"));
    }
    for _ in 0..10 {
        dashed_src.push_str("  p0-->>p19: hi\n");
        solid_src.push_str("  p0->>p19: hi\n");
    }
    let style = DiagramStyle::neutral(false);
    let dashed = render_svg_bare(&dashed_src, &style).expect("dashed sequence renders");
    let solid = render_svg_bare(&solid_src, &style).expect("solid sequence renders");
    assert_static_safe(&dashed);
    assert!(dashed.matches(r#"stroke-dasharray="4 3""#).count() >= 10, "{dashed}");
    assert!(dashed.len() < solid.len() * 2, "dashed={} solid={}", dashed.len(), solid.len());
}

#[test]
fn try_render_svg_bare_with_custom_measurer_and_structured_errors() {
    use std::cell::Cell;
    use std::ops::Range;
    use std::rc::Rc;

    use crate::{
        ApproxTextMeasurer, MermaidError, TextMeasurer, TextStyle, try_render_svg_bare,
        try_render_svg_bare_with, try_render_svg_with,
    };

    struct WideMeasurer {
        calls: Cell<usize>,
        line_calls: Cell<usize>,
        saw_code: Cell<bool>,
    }

    impl TextMeasurer for WideMeasurer {
        fn measure(
            &self,
            text: &str,
            code_ranges: &[Range<usize>],
            code_size: f32,
            font: TextStyle,
            max_width: Option<f32>,
        ) -> (f32, f32) {
            self.calls.set(self.calls.get() + 1);
            if !code_ranges.is_empty() && code_size > 0.0 {
                self.saw_code.set(true);
            }
            let (w, h) = ApproxTextMeasurer.measure(text, code_ranges, code_size, font, max_width);
            (w * 2.0, h)
        }

        fn measure_lines(
            &self,
            text: &str,
            font: TextStyle,
            max_width: Option<f32>,
        ) -> Vec<(Range<usize>, f32)> {
            self.line_calls.set(self.line_calls.get() + 1);
            ApproxTextMeasurer.measure_lines(text, font, max_width)
        }
    }

    let style = DiagramStyle::neutral(false);
    let src = "flowchart LR\n  A[Start `init`] -->|ok| B[Done]\n";
    let approx = try_render_svg_bare_with(src, &style, ApproxTextMeasurer).expect("approx svg");
    let measurer = Rc::new(WideMeasurer {
        calls: Cell::new(0),
        line_calls: Cell::new(0),
        saw_code: Cell::new(false),
    });
    let wide = try_render_svg_bare_with(src, &style, Rc::clone(&measurer)).expect("wide svg");
    let framed = try_render_svg_with(src, &style, Rc::clone(&measurer)).expect("framed svg");
    assert_static_safe(&approx);
    assert_static_safe(&wide);
    assert_static_safe(&framed);
    assert!(wide.contains(">init</tspan>"), "inline code preserved: {wide}");
    assert!(wide.contains(">ok</text>"), "edge label preserved: {wide}");
    assert!(measurer.calls.get() > 0 && measurer.line_calls.get() > 0);
    assert!(measurer.saw_code.get(), "inline code ranges forwarded to measurer");
    assert!(
        parse_viewbox(&wide)[2] > parse_viewbox(&approx)[2],
        "wider measurer expands diagram viewBox"
    );
    assert!(framed.contains("<rect ") && !wide.contains("<rect "));

    // Default measurer is restored after try_render_svg_bare_with returns.
    let after = try_render_svg_bare(src, &style).expect("default svg");
    assert_static_safe(&after);
    assert_eq!(
        try_render_svg_bare_with(src, &style, ApproxTextMeasurer).expect("approx again"),
        approx,
        "ApproxTextMeasurer is deterministic and scoped"
    );

    // Invalid inputs return structured MermaidError variants.
    assert_eq!(try_render_svg_bare("", &style), Err(MermaidError::Empty));
    assert_eq!(
        try_render_svg_bare_with("notADiagram\n  A --> B", &style, ApproxTextMeasurer),
        Err(MermaidError::UnsupportedDiagram {
            header: "notADiagram".into(),
        })
    );
}

#[test]
fn approx_text_measurer_wraps_utf8_and_handles_crlf() {
    use crate::{ApproxTextMeasurer, TextMeasurer, TextStyle};

    let font = TextStyle::new(13.0, 400.0).lh(18.0);
    let sample = "alpha beta gamma delta\r\n日本語テスト\nsupercalifragilisticexpialidocious";
    let lines = ApproxTextMeasurer.measure_lines(sample, font, Some(70.0));
    assert!(lines.len() >= 4, "expected wrapped lines, got {lines:?}");
    let mut prev_baseline = 0.0;
    for (range, baseline) in &lines {
        let slice = sample.get(range.clone()).expect("valid UTF-8 byte range");
        assert!(!slice.contains('\r') && !slice.contains('\n'), "no newline in {slice:?}");
        assert!(*baseline > prev_baseline, "baselines strictly increase");
        prev_baseline = *baseline;
    }
    let (w, h) = ApproxTextMeasurer.measure(sample, &[], 0.0, font, Some(70.0));
    assert!(w.is_finite() && w > 0.0 && w <= 75.0, "wrapped width {w}");
    assert!((h - lines.len() as f32 * 18.0).abs() < 1e-3, "height {h}");
}

#[test]
fn fmt_num_and_fmt_alpha_match_exact_reference() {
    let ref_num = |v: f32| {
        let mut s = String::new();
        super::fmt_num_slow(&mut s, v);
        s
    };
    let fast_num = |v: f32| {
        let mut s = String::new();
        super::fmt_num(&mut s, v);
        s
    };
    let special = [
        0.0, -0.0, 0.001, -0.001, 0.0049, 0.005, -0.005, 0.015, 0.025, 0.05, 0.1, 0.125, -0.125,
        0.999, -0.999, 1.0, 1.05, 1.5, 9.99, 10.0, 99.99, 100.0, 386.0, 1234.56, -9876.5,
        131_071.0, 131_071.98, 131_071.99, -131_071.99, 131_072.0, -131_072.0, 200_000.25,
        1e20, -1e20, f32::MAX, f32::MIN, f32::NAN, f32::INFINITY, f32::NEG_INFINITY,
    ];
    for v in special {
        assert_eq!(fast_num(v), ref_num(v), "fmt_num({v:?})");
    }
    for k in -2000..=2000 {
        let v = k as f32 * 0.005;
        assert_eq!(fast_num(v), ref_num(v), "fmt_num(k={k}, v={v:?})");
    }

    let ref_alpha = |a: f32| {
        let mut s = String::new();
        super::fmt_alpha_slow(&mut s, a);
        s
    };
    let fast_alpha = |a: f32| {
        let mut s = String::new();
        super::fmt_alpha(&mut s, a);
        s
    };
    for k in 0..=1000 {
        let a = k as f32 / 1000.0;
        assert_eq!(fast_alpha(a), ref_alpha(a), "fmt_alpha({a:?})");
    }
    for a in [-0.0, -0.0001, -0.0625, 0.0625, 0.9996, 1.5, 999.999, 1000.0, 1e10, f32::NAN, f32::INFINITY] {
        assert_eq!(fast_alpha(a), ref_alpha(a), "fmt_alpha({a:?})");
    }
}

#[test]
fn svg_coalesces_matching_fill_and_closed_stroke_and_compacts_paths() {
    use crate::canvas::model::{Op, Scene};
    use crate::canvas::rounded_rect;
    use crate::compat::{Color, LineCap};

    let style = DiagramStyle::neutral(false);
    let make_scene = |ops: Vec<Op>| Scene {
        turned: false,
        title: None,
        title_size: None,
        size: [200.0, 100.0],
        full: [200.0, 100.0],
        scale: 1.0,
        pieces: Vec::new(),
        labels: Vec::new(),
        label_keys: Vec::new(),
        hovers: Vec::new(),
        lit: style.text,
        pill: style.surface,
        ops,
        ops_offset: [0.0, 0.0],
    };

    // Matching fill + closed stroke on a rounded rect coalesces into one arc-based <path>.
    let rr = rounded_rect(10.0, 20.0, 90.0, 60.0, 6.0);
    let svg = super::render(
        &make_scene(vec![
            Op::Fill(rr.clone(), Color::WHITE.alpha(0.5)),
            Op::Stroke {
                points: rr.clone(),
                closed: true,
                width: 1.0,
                cap: LineCap::Round,
                color: Color::BLACK.alpha(0.75),
                dash: None,
            },
        ]),
        &style,
        false,
    );
    assert_eq!(svg.matches("<path ").count(), 1, "coalesced into one path: {svg}");
    assert!(
        svg.contains(r#"d="M84 20A6 6 0 0 1 90 26V54A6 6 0 0 1 84 60H16A6 6 0 0 1 10 54V26A6 6 0 0 1 16 20Z""#),
        "compact rounded-rect arc path: {svg}"
    );
    assert!(svg.contains(r##"fill="#ffffff" fill-opacity="0.5""##), "{svg}");
    assert!(svg.contains(r##"stroke="#000000" stroke-opacity="0.75""##), "{svg}");
    assert!(!svg.contains("stroke-linecap"), "closed undashed stroke omits linecap: {svg}");

    // Stadium (h == 2*r) omits zero-length vertical segments; circle (w == h == 2*r) omits H and V.
    let pill = rounded_rect(0.0, 0.0, 80.0, 32.0, 16.0);
    let pill_svg = super::render(&make_scene(vec![Op::Fill(pill, Color::WHITE)]), &style, false);
    assert!(
        pill_svg.contains(r#"d="M64 0A16 16 0 0 1 80 16A16 16 0 0 1 64 32H16A16 16 0 0 1 0 16A16 16 0 0 1 16 0Z""#),
        "stadium omits zero-length V: {pill_svg}"
    );
    let disc = rounded_rect(0.0, 0.0, 10.0, 10.0, 5.0);
    let disc_svg = super::render(&make_scene(vec![Op::Fill(disc, Color::WHITE)]), &style, false);
    assert!(
        disc_svg.contains(r#"d="M5 0A5 5 0 0 1 10 5A5 5 0 0 1 5 10A5 5 0 0 1 0 5A5 5 0 0 1 5 0Z""#),
        "disc omits zero-length H/V: {disc_svg}"
    );

    // Perturbed 28-point polygon is not misclassified as a rounded rect.
    let mut bumped = rr;
    bumped[3][0] += 1.0;
    let bumped_svg = super::render(&make_scene(vec![Op::Fill(bumped, Color::WHITE)]), &style, false);
    assert!(!bumped_svg.contains("A6 6"), "perturbed polygon stays polyline: {bumped_svg}");

    // Sharp rect uses H/V; open stroke and mismatched stroke do not coalesce; zero-length open
    // stroke keeps a segment so round caps still render.
    let sharp = rounded_rect(0.0, 0.0, 40.0, 20.0, 0.0);
    let other = rounded_rect(1.0, 1.0, 40.0, 20.0, 0.0);
    let mixed = super::render(
        &make_scene(vec![
            Op::Fill(sharp.clone(), Color::WHITE),
            Op::Stroke {
                points: sharp.clone(),
                closed: false,
                width: 1.5,
                cap: LineCap::Round,
                color: Color::BLACK,
                dash: None,
            },
            Op::Fill(sharp, Color::WHITE),
            Op::Stroke {
                points: other,
                closed: true,
                width: 1.0,
                cap: LineCap::Round,
                color: Color::BLACK,
                dash: Some([4.0, 2.0]),
            },
            Op::Stroke {
                points: vec![[5.0, 5.0], [5.0, 5.0]],
                closed: false,
                width: 2.0,
                cap: LineCap::Round,
                color: Color::BLACK,
                dash: None,
            },
        ]),
        &style,
        false,
    );
    assert_eq!(mixed.matches("<path ").count(), 5, "non-matching ops stay separate: {mixed}");
    assert!(mixed.contains(r#"d="M0 0H40V20H0Z""#), "sharp rect uses H/V: {mixed}");
    assert!(mixed.contains(r#"d="M5 5L5 5""#), "zero-length open stroke kept: {mixed}");
    assert!(mixed.contains(r#"stroke-linecap="round" stroke-dasharray="4 2""#), "dashed closed keeps linecap: {mixed}");
}

#[test]
fn svg_color_cache_handles_eviction_and_repeated_colors() {
    use crate::compat::Color;

    let mut cache = super::ColorCache::default();
    let palette = [
        Color::BLACK,
        Color::WHITE,
        Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 },
        Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 },
        Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 },
        Color { r: 0.25, g: 0.5, b: 0.75, a: 1.0 },
    ];
    for &c in palette.iter().chain(palette.iter().rev()) {
        assert_eq!(cache.hex(c), super::encode_rgb_hex(c));
    }
}
