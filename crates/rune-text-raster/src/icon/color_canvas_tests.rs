#![forbid(unsafe_code)]

use rune_svg::aaa::Rule;
use rune_svg::{CanvasIconPlan, CanvasPaint, compile_icon_plan};
use rune_svg::{Cap, Join};

use crate::Icon;
use crate::icon::dynamic::IconData;

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-3
}

fn compile_color_icon(
    icon: IconData<'_>,
    px: u32,
    current: [u8; 4],
    stroke_scale: f32,
) -> Option<CanvasIconPlan> {
    let vb = icon.view_box()?;
    let plan = compile_icon_plan(icon.body, vb, px, current, stroke_scale).ok()?;
    plan.to_canvas_ops()
}

#[test]
fn compiles_paths_rects_current_color_and_non_square_viewbox() {
    let icon = Icon::svg(
        "badge",
        r##"<svg viewBox="-4 0 32 16"><rect width="16" height="16" fill="currentColor"/><path d="M16 0h16v16h-16z" fill="#ff0000" fill-rule="evenodd"/></svg>"##,
    );
    let plan = compile_color_icon(IconData::from_icon(&icon), 32, [0x33, 0x66, 0xcc, 255], 1.0)
        .expect("compiles color icon");
    assert_eq!(plan.px, 32);
    assert_eq!(plan.ops.len(), 2);
    assert!(plan.ops[0].clips.is_empty());

    // 32x16 fitted into 32x32 square with min_x=-4 -> scale=1, ox=4, oy=8.
    assert!(approx(plan.ops[0].ctm[0], 1.0));
    assert!(approx(plan.ops[0].ctm[3], 1.0));
    assert!(approx(plan.ops[0].ctm[4], 4.0));
    assert!(approx(plan.ops[0].ctm[5], 8.0));

    let fill0 = plan.ops[0].fill.as_ref().expect("rect fill");
    assert_eq!(fill0.paint, CanvasPaint::Color("#3366cc".into()));
    assert_eq!(fill0.rule, Rule::NonZero);
    assert!(approx(fill0.alpha, 1.0));
    assert!(plan.ops[0].stroke.is_none());

    let fill1 = plan.ops[1].fill.as_ref().expect("path fill");
    assert_eq!(fill1.paint, CanvasPaint::Color("#ff0000".into()));
    assert_eq!(fill1.rule, Rule::EvenOdd);
    assert!(plan.ops[1].path.starts_with("M16 0"), "{}", plan.ops[1].path);
}

#[test]
fn compiles_group_inheritance_inline_style_transforms_and_non_scaling_stroke() {
    let icon = Icon::svg(
        "stroked",
        r##"<svg viewBox="0 0 24 24">
            <g stroke="#ef5350" stroke-width="2" stroke-linecap="round" stroke-linejoin="bevel" stroke-miterlimit="6" opacity="0.5" transform="translate(2 4)">
                <path d="M2 6H22" style="fill:none;stroke-dasharray:4 2;stroke-dashoffset:1"/>
                <path d="M2 18H22" fill="none" vector-effect="non-scaling-stroke" stroke-opacity="0.5"/>
            </g>
        </svg>"##,
    );
    let plan = compile_color_icon(IconData::from_icon(&icon), 48, [0, 0, 0, 255], 1.5)
        .expect("compiles stroked group");
    assert_eq!(plan.ops.len(), 2);

    // ViewBox 24 -> 48 (scale 2) composed with translate(2, 4) -> tx=4, ty=8.
    assert!(approx(plan.ops[0].ctm[0], 2.0));
    assert!(approx(plan.ops[0].ctm[4], 4.0));
    assert!(approx(plan.ops[0].ctm[5], 8.0));
    assert!(
        plan.ops[0].fill.is_none(),
        "inline style fill:none suppresses fill"
    );

    let s0 = plan.ops[0].stroke.as_ref().expect("scaled stroke");
    assert_eq!(s0.paint, CanvasPaint::Color("#ef5350".into()));
    assert!(approx(s0.width, 3.0), "2 * 1.5 = 3.0, got {}", s0.width);
    assert_eq!(s0.cap, Cap::Round);
    assert_eq!(s0.join, Join::Bevel);
    assert!(approx(s0.miter_limit, 6.0));
    assert_eq!(s0.dash, vec![4.0, 2.0]);
    assert!(approx(s0.dash_offset, 1.0));
    assert!(approx(s0.alpha, 0.5));
    assert!(s0.non_scaling_path.is_none());

    let s1 = plan.ops[1].stroke.as_ref().expect("non-scaling stroke");
    assert!(
        approx(s1.width, 2.0),
        "non-scaling-stroke keeps unscaled width"
    );
    assert!(
        approx(s1.alpha, 0.25),
        "group 0.5 * stroke-opacity 0.5 = 0.25"
    );
    let ns_path = s1
        .non_scaling_path
        .as_deref()
        .expect("non-scaling-stroke pre-transforms path into device space");
    // (2, 18) -> scale 2 + (4, 8) = (8, 44); (22, 18) -> (48, 44).
    assert!(ns_path.contains("M8 44"), "ns_path={ns_path}");
    assert!(ns_path.contains("L48 44"), "ns_path={ns_path}");

    // Non-scaling gradient stroke must ALSO transform gradient coords into device space (matching ns_path).
    let grad_ns = Icon::svg(
        "grad-ns",
        r##"<svg viewBox="0 0 24 24">
            <defs>
                <linearGradient id="g" x1="2" y1="18" x2="22" y2="18" gradientUnits="userSpaceOnUse">
                    <stop offset="0" stop-color="#ff0000"/>
                    <stop offset="1" stop-color="#0000ff"/>
                </linearGradient>
            </defs>
            <g transform="translate(2 4)">
                <path d="M2 18H22" fill="none" stroke="url(#g)" stroke-width="2" vector-effect="non-scaling-stroke"/>
            </g>
        </svg>"##,
    );
    let gplan = compile_color_icon(IconData::from_icon(&grad_ns), 48, [0, 0, 0, 255], 1.0)
        .expect("compiles non-scaling gradient stroke");
    let gs = gplan.ops[0].stroke.as_ref().expect("gradient stroke");
    assert!(gs.non_scaling_path.is_some());
    match &gs.paint {
        CanvasPaint::LinearGradient(g) => {
            assert!(approx(g.x0, 8.0), "x0 transformed to device space: {}", g.x0);
            assert!(approx(g.y0, 44.0), "y0 transformed to device space: {}", g.y0);
            assert!(approx(g.x1, 48.0), "x1 transformed to device space: {}", g.x1);
            assert!(approx(g.y1, 44.0), "y1 transformed to device space: {}", g.y1);
        }
        other => panic!("expected LinearGradient, got {other:?}"),
    }
}

#[test]
fn compiles_linear_and_radial_gradients_named_stop_opacity_and_nan_guard() {
    let icon = Icon {
        name: "grads",
        view: 24.0,
        body: r##"<defs>
            <linearGradient id="lin" x1="1" y1="2" x2="11" y2="12" gradientTransform="translate(2 3)scale(0.5)" gradientUnits="userSpaceOnUse">
                <stop offset="0" stop-color="white" stop-opacity="0"/>
                <stop offset="50%" stop-color="rgb(10, 20, 30)" stop-opacity="0.5"/>
                <stop offset="100%" stop-color="#ef5350" stop-opacity="NaN"/>
            </linearGradient>
            <linearGradient id="obb" x1=".25" y1="1" x2="0" y2="0">
                <stop offset="0%" stop-color="#ab47bc"/>
                <stop offset="100%" stop-color="#ffa726"/>
            </linearGradient>
            <radialGradient id="rad" cx="50%" cy="50%" r="50%" fx="25%" fy="25%">
                <stop offset="0" stop-color="#ffffff"/>
                <stop offset="1" stop-color="#000000"/>
            </radialGradient>
        </defs>
        <path fill="url(#lin)" d="M2 2h20v20h-20z"/>
        <rect x="4" y="4" width="16" height="8" rx="2" fill="url(#obb)"/>
        <circle cx="12" cy="12" r="6" fill="url(#rad)"/>"##,
    };
    let plan = compile_color_icon(IconData::from_icon(&icon), 24, [0, 0, 0, 255], 1.0)
        .expect("compiles gradients");
    assert_eq!(plan.ops.len(), 3);

    match &plan.ops[0].fill.as_ref().unwrap().paint {
        CanvasPaint::LinearGradient(g) => {
            assert!(approx(g.x0, 2.5));
            assert!(approx(g.y0, 4.0));
            assert!(approx(g.x1, 7.5));
            assert!(approx(g.y1, 9.0));
            assert_eq!(g.stops.len(), 3);
            assert!(approx(f64::from(g.stops[0].offset), 0.0));
            assert_eq!(g.stops[0].color, "rgba(255,255,255,0.0000)");
            assert!(approx(f64::from(g.stops[1].offset), 0.5));
            assert_eq!(g.stops[1].color, "rgba(10,20,30,0.5000)");
            assert!(approx(f64::from(g.stops[2].offset), 1.0));
            assert_eq!(
                g.stops[2].color, "#ef5350",
                "NaN stop-opacity falls back to opaque"
            );
        }
        other => panic!("expected userSpaceOnUse LinearGradient, got {other:?}"),
    }

    match &plan.ops[1].fill.as_ref().unwrap().paint {
        CanvasPaint::LinearGradient(g) => {
            // Rect bbox [4, 4, 20, 12] -> x0 = 4 + 0.25*16 = 8, y0 = 12, x1 = 4, y1 = 4.
            assert!(approx(g.x0, 8.0));
            assert!(approx(g.y0, 12.0));
            assert!(approx(g.x1, 4.0));
            assert!(approx(g.y1, 4.0));
            assert_eq!(g.stops.len(), 2);
        }
        other => panic!("expected objectBoundingBox LinearGradient, got {other:?}"),
    }

    match &plan.ops[2].fill.as_ref().unwrap().paint {
        CanvasPaint::RadialGradient(g) => {
            // Circle bbox [6, 6, 18, 18] -> fx=9, fy=9, r0=0, cx=12, cy=12, r1=6.
            assert!(approx(g.x0, 9.0));
            assert!(approx(g.y0, 9.0));
            assert!(approx(g.r0, 0.0));
            assert!(approx(g.x1, 12.0));
            assert!(approx(g.y1, 12.0));
            assert!(approx(g.r1, 6.0));
            assert_eq!(g.stops.len(), 2);
            assert_eq!(g.stops[0].color, "#ffffff");
            assert_eq!(g.stops[1].color, "#000000");
        }
        other => panic!("expected RadialGradient, got {other:?}"),
    }
}

#[test]
fn compiles_clip_path_and_silhouette_mask_on_groups_and_shapes() {
    let icon = Icon::svg(
        "clipped",
        r##"<svg viewBox="0 0 16 16">
            <defs>
                <clipPath id="half"><rect x="0" y="0" width="8" height="16"/></clipPath>
                <clipPath id="empty"/>
                <mask id="m"><rect x="2" y="2" width="12" height="12" fill="white"/><rect x="0" y="0" width="2" height="2" fill="black"/></mask>
            </defs>
            <g clip-path="url(#half)">
                <rect width="16" height="16" fill="#ff0000" mask="url(#m)"/>
            </g>
            <rect width="16" height="16" fill="#00ff00" clip-path="url(#empty)"/>
        </svg>"##,
    );
    let plan = compile_color_icon(IconData::from_icon(&icon), 32, [0, 0, 0, 255], 1.0)
        .expect("compiles clipped icon");
    assert_eq!(plan.ops.len(), 1, "empty clipPath must suppress its target");
    assert_eq!(
        plan.ops[0].clips.len(),
        2,
        "inherits group clipPath + applies element mask"
    );
    // 16 -> 32 (scale 2): half clip is [0..16, 0..32], mask is [4..28, 4..28].
    assert_eq!(plan.ops[0].clips[0].rule, Rule::NonZero);
    assert!(
        plan.ops[0].clips[0].path.contains("M0 0"),
        "{}",
        plan.ops[0].clips[0].path
    );
    assert!(
        plan.ops[0].clips[0].path.contains("L16 32"),
        "{}",
        plan.ops[0].clips[0].path
    );
    assert!(
        plan.ops[0].clips[1].path.contains("M4 4"),
        "{}",
        plan.ops[0].clips[1].path
    );
    assert!(
        plan.ops[0].clips[1].path.contains("L28 28"),
        "{}",
        plan.ops[0].clips[1].path
    );
}

#[test]
fn compiles_use_svg_precedence_group_targets_and_guards_cycles() {
    let icon = Icon {
        name: "use-precedence",
        view: 32.0,
        body: r##"<defs>
            <path id="fixed" fill="#d1c4e9" d="M2 2h4v4h-4z"/>
            <path id="inherit" d="M2 2h4v4h-4z"/>
            <g id="grp" opacity="0.5">
                <rect x="0" y="0" width="4" height="4" fill="#112233"/>
                <path display="none" fill="#ff0000" d="M0 0h4v4h-4z"/>
            </g>
            <g id="cycle"><use href="#cycle"/></g>
        </defs>
        <use xlink:href="#fixed" fill="#7e57c2" x="4" y="6"/>
        <use href="#inherit" fill="#7e57c2"/>
        <use href="#grp" x="10" y="2"/>
        <use href="#cycle"/>"##,
    };
    let plan = compile_color_icon(IconData::from_icon(&icon), 32, [0, 0, 0, 255], 1.0)
        .expect("compiles defs/use");
    assert_eq!(
        plan.ops.len(),
        3,
        "fixed + inherit + visible child of grp; cycle safely ignored"
    );

    // Target explicit fill wins over <use> fill (SVG spec).
    assert!(approx(plan.ops[0].ctm[4], 4.0));
    assert!(approx(plan.ops[0].ctm[5], 6.0));
    assert_eq!(
        plan.ops[0].fill.as_ref().unwrap().paint,
        CanvasPaint::Color("#d1c4e9".into())
    );

    // Target without explicit fill inherits <use> fill.
    assert_eq!(
        plan.ops[1].fill.as_ref().unwrap().paint,
        CanvasPaint::Color("#7e57c2".into())
    );

    // Referenced <g> preserves group opacity, skips display=none child, and gets <use> translation.
    assert!(approx(plan.ops[2].ctm[4], 10.0));
    assert!(approx(plan.ops[2].ctm[5], 2.0));
    assert!(approx(plan.ops[2].fill.as_ref().unwrap().alpha, 0.5));
    assert_eq!(
        plan.ops[2].fill.as_ref().unwrap().paint,
        CanvasPaint::Color("#112233".into())
    );
}

#[test]
fn rejects_zero_size_broken_viewbox_nan_geometry_and_empty_drawings() {
    let broken = Icon {
        name: "broken",
        view: 16.0,
        body: r##"<svg viewBox="0 0 0 16"><rect width="16" height="16" fill="#ff0000"/></svg>"##,
    };
    assert!(compile_color_icon(IconData::from_icon(&broken), 16, [0, 0, 0, 255], 1.0).is_none());

    let valid = Icon::svg(
        "ok",
        r##"<svg viewBox="0 0 16 16"><rect width="16" height="16" fill="#00ff00"/></svg>"##,
    );
    assert!(compile_color_icon(IconData::from_icon(&valid), 0, [0, 0, 0, 255], 1.0).is_none());
    assert!(compile_color_icon(IconData::from_icon(&valid), 5000, [0, 0, 0, 255], 1.0).is_none());

    let invisible = Icon::svg(
        "empty",
        r##"<svg viewBox="0 0 16 16"><rect width="16" height="16" fill="none"/></svg>"##,
    );
    assert!(compile_color_icon(IconData::from_icon(&invisible), 16, [0, 0, 0, 255], 1.0).is_none());

    let nan_geom = Icon::svg(
        "nan-geom",
        r##"<svg viewBox="0 0 16 16">
            <rect x="0" y="0" width="8" height="8" rx="NaN" fill="#ff0000"/>
            <circle cx="NaN" cy="8" r="4" fill="#ff0000"/>
            <ellipse cx="8" cy="8" rx="inf" ry="4" fill="#ff0000"/>
            <line x1="NaN" y1="0" x2="8" y2="8" stroke="#ff0000"/>
        </svg>"##,
    );
    assert!(
        compile_color_icon(IconData::from_icon(&nan_geom), 16, [0, 0, 0, 255], 1.0).is_none(),
        "NaN/Inf geometry must be rejected before emitting SVG paths"
    );
}

#[test]
fn compiles_stroke_caps_joins_transparent_stops_and_basic_shapes() {
    let icon = Icon {
        name: "caps-joins",
        view: 24.0,
        body: r##"<defs>
            <linearGradient id="base">
                <stop offset="0" stop-color="#112233"/>
                <stop offset="1" stop-color="transparent"/>
            </linearGradient>
            <linearGradient id="derived" href="#base" x1="0" y1="0" x2="24" y2="0" gradientUnits="userSpaceOnUse"/>
        </defs>
        <line x1="2" y1="4" x2="22" y2="4" stroke="#112233" stroke-linecap="butt" stroke-linejoin="miter"/>
        <polyline points="2,12 12,20 22,12" fill="none" stroke="url(#derived)" stroke-linecap="square" stroke-linejoin="round"/>
        <ellipse cx="12" cy="12" rx="4" ry="2" fill="#445566"/>"##,
    };
    let plan = compile_color_icon(IconData::from_icon(&icon), 24, [0, 0, 0, 255], 1.0)
        .expect("compiles caps/joins/shapes");
    assert_eq!(plan.ops.len(), 3);

    assert!(plan.ops[0].fill.is_none(), "<line> skips fill");
    let s0 = plan.ops[0].stroke.as_ref().unwrap();
    assert_eq!(s0.cap, Cap::Butt);
    assert_eq!(s0.join, Join::Miter);

    let s1 = plan.ops[1].stroke.as_ref().unwrap();
    assert_eq!(s1.cap, Cap::Square);
    assert_eq!(s1.join, Join::Round);
    match &s1.paint {
        CanvasPaint::LinearGradient(g) => {
            assert_eq!(g.stops.len(), 2);
            assert_eq!(g.stops[1].color, "rgba(0,0,0,0)");
        }
        other => panic!("expected inherited LinearGradient, got {other:?}"),
    }

    assert_eq!(
        plan.ops[2].fill.as_ref().unwrap().paint,
        CanvasPaint::Color("#445566".into()),
    );
}