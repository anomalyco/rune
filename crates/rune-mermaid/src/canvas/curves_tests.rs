use std::hash::{Hash, Hasher};

use rune::shape::{DiagramPathSpec, DiagramPathTransform, Op as ShapeOp, PathBudget, PathCommand, PathFallbackReason};
use rune::text::outline::compile_diagram_path;
use rune::{Env, Runtime, el};

use super::*;
use crate::canvas::measure;
use crate::canvas::shape::{NodeShape as S, node_size};
use crate::{DiagramStyle, Hover, render_drawing, scene};

const CURVED_SHAPES: &[S] = &[
    S::Rect,
    S::Round,
    S::Stadium,
    S::Subroutine,
    S::Cylinder,
    S::LinedCylinder,
    S::HCylinder,
    S::Circle,
    S::DoubleCircle,
    S::SmallCircle,
    S::FilledCircle,
    S::FramedCircle,
    S::CrossedCircle,
    S::Diamond,
    S::Hexagon,
    S::Asymmetric,
    S::LeanRight,
    S::LeanLeft,
    S::TrapBottom,
    S::TrapTop,
    S::Card,
    S::Note,
    S::NotchedPentagon,
    S::SlopedRect,
    S::Delay,
    S::CurvedTrapezoid,
    S::BowRect,
    S::DividedRect,
    S::LinedRect,
    S::WindowPane,
    S::TaggedRect,
    S::StackedRect,
    S::Triangle,
    S::FlippedTriangle,
    S::Fork,
    S::Bolt,
];

fn hash_style(style: &DiagramStyle) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    style.hash(&mut h);
    h.finish()
}

#[test]
fn every_preserved_mermaid_node_shape_compiles_analytically_within_budget_and_box() {
    let style = DiagramStyle::neutral(false);
    let label = measure("Service", style.font);
    let ctr = [120.0, 90.0];
    let budget = PathBudget::DEFAULT;

    for &shape in CURVED_SHAPES {
        let size = node_size(shape, label.size);
        let (origin, spec) = node_fill(shape, ctr, size)
            .unwrap_or_else(|| panic!("{shape:?} should produce a preserved path spec"));
        let compiled = compile_diagram_path(&spec, DiagramPathTransform::Uniform2D { scale: 1.0 }, &budget)
            .unwrap_or_else(|why| panic!("{shape:?} failed analytic compile: {why:?}"));
        assert!(compiled.stats.band_count >= 1, "{shape:?}");
        assert!(
            compiled.stats.max_curves_in_band <= budget.max_curves_per_band,
            "{shape:?}: {} > {}",
            compiled.stats.max_curves_in_band,
            budget.max_curves_per_band,
        );
        let b = spec.bounds().expect("finite bounds");
        let (x0, y0, x1, y1) = (origin[0] + b[0], origin[1] + b[1], origin[0] + b[2], origin[1] + b[3]);
        assert!(
            x0 >= ctr[0] - size[0] * 0.5 - 0.1
                && x1 <= ctr[0] + size[0] * 0.5 + 0.1
                && y0 >= ctr[1] - size[1] * 0.5 - 0.1
                && y1 <= ctr[1] + size[1] * 0.5 + 0.1,
            "{shape:?} curve bounds [{x0}, {y0}, {x1}, {y1}] left box centered at {ctr:?} size {size:?}",
        );
    }

    // Hourglass is self-touching: left out of node_fill and rejected as SelfIntersecting if passed directly.
    assert!(node_fill(S::Hourglass, ctr, [32.0, 32.0]).is_none());
    let hourglass = DiagramPathSpec::polygon(&[
        [0.0, 0.0], [32.0, 0.0], [16.0, 16.0], [32.0, 32.0], [0.0, 32.0], [16.0, 16.0],
    ]);
    assert_eq!(
        compile_diagram_path(&hourglass, DiagramPathTransform::Uniform2D { scale: 1.0 }, &budget).unwrap_err(),
        PathFallbackReason::SelfIntersecting,
    );
}

#[test]
fn analytic_fills_are_opt_in_and_preserve_curves_and_native_labels() {
    let src = "flowchart LR\n  DB[(Store)] --> P([Pill]) --> C((Ring)) --> D{Gate} --> S[[Sub]]\n  T@{ shape: curv-trap, label: \"Display\" }\n  S --> T\n";

    // Default style leaves analytic fills disabled (zero Op::FillDiagram).
    let default_style = DiagramStyle::neutral(false);
    let default_scene = scene(src, &default_style, None).expect("default scene");
    assert!(
        default_scene.pieces.iter().all(|p| {
            !p.analytic && p.shape.ops.iter().all(|op| !matches!(op, ShapeOp::FillDiagram { .. }))
        }),
        "default style must not emit Op::FillDiagram",
    );

    // Opt-in style preserves cubic and quadratic Bézier commands while keeping native labels separate.
    let analytic_style = DiagramStyle::neutral(false).analytic_fills(true);
    assert_ne!(hash_style(&default_style), hash_style(&analytic_style));
    assert_ne!(
        hash_style(&analytic_style),
        hash_style(&analytic_style.path_budget(PathBudget::DEFAULT.with_max_curves_per_band(8))),
    );

    let s = scene(src, &analytic_style, None).expect("analytic scene");
    let piece = |key: &str| s.pieces.iter().find(|p| p.key == key).unwrap_or_else(|| panic!("missing {key}"));

    // Cylinder keeps BOTH body and top lid as cubic curve FillDiagram ops.
    let db = piece("n:DB");
    assert!(db.analytic);
    assert!(db.shape.view_box.is_none(), "analytic pieces omit view_box to preserve exact uniform scale");
    let db_diagrams: Vec<&DiagramPathSpec> = db.shape.ops.iter().filter_map(|op| match op {
        ShapeOp::FillDiagram { spec, .. } => Some(spec),
        _ => None,
    }).collect();
    assert_eq!(db_diagrams.len(), 2, "cylinder preserves body + top lid");
    assert!(db_diagrams.iter().all(|sp| sp.commands().iter().any(|c| matches!(c, PathCommand::CubicTo(..)))));

    // Stadium pill & Circle preserve CubicTo commands.
    for key in ["n:P", "n:C", "n:S"] {
        let p = piece(key);
        let has_cubic = p.shape.ops.iter().any(|op| match op {
            ShapeOp::FillDiagram { spec, .. } => spec.commands().iter().any(|c| matches!(c, PathCommand::CubicTo(..))),
            _ => false,
        });
        assert!(has_cubic, "{key} should preserve CubicTo curve commands");
    }

    // Curved trapezoid preserves exact QuadTo + CubicTo commands.
    let ct = piece("n:T");
    let has_quad = ct.shape.ops.iter().any(|op| match op {
        ShapeOp::FillDiagram { spec, .. } => spec.commands().iter().any(|c| matches!(c, PathCommand::QuadTo(..))),
        _ => false,
    });
    assert!(has_quad, "curv-trap should preserve exact QuadTo commands");

    // Diamond preserves closed polygon FillDiagram op.
    let d = piece("n:D");
    assert!(d.shape.ops.iter().any(|op| matches!(op, ShapeOp::FillDiagram { .. })));

    // Native text labels stay distinct from canvas pieces.
    let label_texts: Vec<&str> = s.labels.iter().map(|l| l.text.as_str()).collect();
    for expected in ["Store", "Pill", "Ring", "Gate", "Sub", "Display"] {
        assert!(label_texts.contains(&expected), "native label {expected:?} missing: {label_texts:?}");
    }
    let label_keys: Vec<&str> = s.label_keys.iter().map(|(k, _)| k.as_str()).collect();
    for expected in ["n:DB.t0", "n:P.t0", "n:C.t0", "n:D.t0", "n:S.t0", "n:T.t0"] {
        assert!(label_keys.contains(&expected), "label key {expected:?} missing: {label_keys:?}");
    }
}

#[test]
fn repeated_mermaid_cylinders_share_geometry_key_across_different_fill_colors() {
    let src = "\
flowchart LR
  A[(DB)] --> B[(DB)]
  style A fill:#ff4444
  style B fill:#4444ff
";
    let style = DiagramStyle::neutral(false).analytic_fills(true);
    let s = scene(src, &style, None).expect("scene");
    let keys_for = |id: &str| -> Vec<rune::shape::DiagramPathKey> {
        s.pieces
            .iter()
            .find(|p| p.key == id)
            .expect("node piece")
            .shape
            .ops
            .iter()
            .filter_map(|op| match op {
                ShapeOp::FillDiagram { spec, .. } => Some(spec.key()),
                _ => None,
            })
            .collect()
    };
    let ka = keys_for("n:A");
    let kb = keys_for("n:B");
    assert_eq!(ka.len(), 2);
    assert_eq!(ka, kb, "same-sized cylinders with different colors must share identical DiagramPathKeys");
}

#[test]
fn zoomed_mermaid_diagram_renders_analytic_fills_and_falls_back_past_area_budget() {
    const SRC: &str = "flowchart LR\n  A[(DB)] --> B([Run])\n";
    let style = DiagramStyle::neutral(false)
        .analytic_fills(true)
        .path_budget(PathBudget::DEFAULT.with_max_projected_area_px(40_000.0));

    let mut rt = Runtime::new(
        (style, 0.0f32, 0.0f32, 1.0f32),
        |(st, dx, dy, zoom), _| {
            let drawing = render_drawing(SRC, st, Hover::Off, st.text).expect("renders");
            el().w_full().h_full().child(
                drawing
                    .el
                    .absolute(0.0, 0.0)
                    .offset(*dx, *dy)
                    .origin(0.0, 0.0)
                    .scale(*zoom)
                    .instant_changes(),
            )
        },
        (1200.0, 800.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    // 70 pt Windfoil text glyph outlines use radii[2] = ppem/upem ≈ 0.035; diagram fills use zoom_scale >= 1.0.
    let outlines_1x = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == rune::render::KIND_GLYPH && i.radii[3] > 0.0 && i.radii[2] >= 0.5)
        .count();
    assert!(outlines_1x >= 3, "cylinder body + lid + stadium should emit analytic outlines, got {outlines_1x}");
    let cached_1x = rt.text.atlas.outlines.diagram_cache().len();
    assert!(cached_1x >= 3);

    // Native label elements remain present in the element tree.
    let elems = rt.elements();
    assert!(elems.iter().any(|e| e.key.as_deref() == Some("n:A.t0")));
    assert!(elems.iter().any(|e| e.key.as_deref() == Some("n:B.t0")));

    // Pan + moderate uniform zoom reuses compiled diagram cache without adding entries.
    rt.update(|s, tx| {
        s.1 = 24.0;
        s.2 = 12.0;
        s.3 = 2.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.text.atlas.outlines.diagram_cache().len(), cached_1x);
    assert!(
        rt.instances
            .iter()
            .any(|i| i.params[1] == rune::render::KIND_GLYPH && i.radii[3] > 0.0 && (i.radii[2] - 2.0).abs() < 1.0e-3),
        "2x zoom commit with tx.instant() must reach scale 2.0 immediately",
    );

    // Extreme zoom exceeds max_projected_area_px (40_000 px^2) and falls back cleanly to triangles.
    let tris_before = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_TRIANGLE).count();
    rt.update(|s, tx| {
        s.1 = 0.0;
        s.2 = 0.0;
        s.3 = 5.0;
        tx.instant();
    });
    rt.frame(0.0);
    let outlines_5x = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == rune::render::KIND_GLYPH && i.radii[3] > 0.0 && i.radii[2] >= 0.5)
        .count();
    let tris_after = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_TRIANGLE).count();
    assert!(outlines_5x < outlines_1x, "oversized zoomed node fills must drop from analytic outlines");
    assert!(tris_after > tris_before, "oversized zoomed node fills must fall back to triangulated instances");
}

#[test]
fn shrunk_analytic_node_compensates_stroke_width_to_match_edges() {
    let style = DiagramStyle::neutral(false).analytic_fills(true);
    let s = scene("flowchart LR\n  A[(DB)] --> B([Run])\n", &style, None).expect("scene");
    let piece = s.pieces.into_iter().find(|p| p.key == "n:A").expect("cylinder piece");
    assert!(piece.analytic);

    let mut rt = Runtime::new(
        piece,
        |p, _| el().w_full().h_full().child(p.el(false, 0.75)),
        (400.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let segs: Vec<f32> = rt
        .instances
        .iter()
        .filter(|i| i.params[1] == rune::render::KIND_SEGMENT)
        .map(|i| i.params[0])
        .collect();
    assert!(!segs.is_empty(), "expected stroked border segments");
    for hw in segs {
        assert!((hw - 0.5).abs() < 1.0e-3, "1 pt border at 0.75x fit must stay 0.5 px half-width, got {hw}");
    }
}
