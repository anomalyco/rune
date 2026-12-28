use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::shape::{DiagramPaintKind, DiagramPathSpec, FillRule, PathBudget, PathCommand};
use crate::text::outline::Support;
use crate::{Color, Env, Runtime, Shape, canvas, el};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color());
    assert_eq!(scene.needs_gpu(), None, "box-filtered outline fill must be CPU-paintable");
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rgba_at(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let off = ((y * w + x) * 4) as usize;
    [buf[off + 2], buf[off + 1], buf[off], buf[off + 3]]
}

fn outline_instances<S: 'static>(rt: &Runtime<S>) -> Vec<&crate::render::Instance> {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Glyph) && i.radii[3] > 0.0)
        .collect()
}

fn triangle_count<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count()
}

fn mask_count<S: 'static>(rt: &Runtime<S>) -> usize {
    use crate::render::shader_consts::IMAGE_FLAG_TINT;
    rt.instances
        .iter()
        .filter(|i| {
            i.kind() == Some(crate::render::Kind::Image)
                && (i.params[2] as u32 & IMAGE_FLAG_TINT) != 0
        })
        .count()
}

#[test]
fn analytic_diagram_fill_emits_single_outline_instance_and_paints_across_pan_and_zoom() {
    let circle = DiagramPathSpec::ellipse([20.0, 20.0], 18.0, 18.0);
    let mut rt = Runtime::new(
        (circle, 0.0f32, 0.0f32, 1.0f32),
        |(spec, dx, dy, zoom), _| {
            let shape = Shape::new().fill_diagram_path(spec.clone(), RED);
            el().w_full().h_full().fill(Color::BLACK).child(
                canvas(shape)
                    .key("dot")
                    .absolute(10.0, 10.0)
                    .offset(*dx, *dy)
                    .size(40.0, 40.0)
                    .origin(0.0, 0.0)
                    .scale(*zoom)
                    .instant_changes(),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let outlines = outline_instances(&rt);
    assert_eq!(outlines.len(), 1, "circle should emit one analytic outline instance");
    assert_eq!(triangle_count(&rt), 0, "analytic path should emit zero triangles");
    let rec1 = outlines[0].border[0];
    assert!(rec1 >= 1.0);
    assert_eq!(outlines[0].border[3], 0.0, "uses unmodified Windfoil box coverage mode 0");

    let px = cpu_render(&rt, 240.0, 240.0, 1.0);
    assert_eq!(rgba_at(&px, 240, 30, 30), [255, 0, 0, 255], "center of circle is solid red");
    assert_eq!(rgba_at(&px, 240, 4, 4), [0, 0, 0, 255], "outside stays black");

    // Translate and uniformly zoom 3x immediately (`tx.instant()` bypasses scale/offset springs).
    rt.update(|s, tx| {
        s.1 = 40.0;
        s.2 = 30.0;
        s.3 = 3.0;
        tx.instant();
    });
    rt.frame(0.0);
    let outlines = outline_instances(&rt);
    assert_eq!(outlines.len(), 1);
    assert_eq!(outlines[0].border[0], rec1, "pan + uniform zoom reuses compiled record");
    assert!((outlines[0].radii[2] - 3.0).abs() < 1.0e-4);

    let px_zoomed = cpu_render(&rt, 240.0, 240.0, 1.0);
    // Origin is (10 + 40, 10 + 30) = (50, 40); scaled center is (50 + 60, 40 + 60) = (110, 100).
    assert_eq!(rgba_at(&px_zoomed, 240, 110, 100), [255, 0, 0, 255]);
    assert_eq!(rgba_at(&px_zoomed, 240, 30, 30), [0, 0, 0, 255]);
}

#[test]
fn repeated_shapes_with_different_colors_share_one_outline_record() {
    let pill = DiagramPathSpec::rounded_rect([0.0, 0.0, 60.0, 24.0], 12.0);
    let mut rt = Runtime::new(
        pill,
        |spec, _| {
            let shape = Shape::new()
                .fill_diagram_path_at(spec.clone(), [10.0, 10.0], RED, PathBudget::DEFAULT)
                .fill_diagram_path_at(spec.clone(), [90.0, 40.0], BLUE, PathBudget::DEFAULT);
            el().w_full().h_full().fill(Color::BLACK).child(canvas(shape).size(200.0, 100.0))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let outlines = outline_instances(&rt);
    assert_eq!(outlines.len(), 2);
    assert_eq!(outlines[0].border[0], outlines[1].border[0], "geometry key ignores paint color");
    assert_eq!(rt.text.atlas.outlines.diagram_cache().len(), 1);
    assert_eq!(rt.text.atlas.outlines.diagram_cache().hits(), 1);

    let px = cpu_render(&rt, 200.0, 100.0, 1.0);
    assert_eq!(rgba_at(&px, 200, 40, 22), [255, 0, 0, 255]);
    assert_eq!(rgba_at(&px, 200, 120, 52), [0, 0, 255, 255]);
}

#[test]
fn unsupported_constructs_and_adversarial_bands_fall_back_to_triangles() {
    let circle = DiagramPathSpec::ellipse([20.0, 20.0], 16.0, 16.0);
    let mut bars = Vec::new();
    for i in 0..80 {
        let x0 = i as f32 * 2.0;
        bars.push(PathCommand::MoveTo([x0, 0.0]));
        bars.push(PathCommand::LineTo([x0 + 1.0, 0.0]));
        bars.push(PathCommand::LineTo([x0 + 1.0, 30.0]));
        bars.push(PathCommand::LineTo([x0, 30.0]));
        bars.push(PathCommand::Close);
    }
    let cases: Vec<(&str, Shape, Option<f32>, [f32; 2])> = vec![
        (
            "evenodd",
            Shape::new().fill_diagram_path(circle.clone().with_fill_rule(FillRule::EvenOdd), RED),
            None,
            [60.0, 60.0],
        ),
        (
            "open",
            Shape::new().fill_diagram_path(
                DiagramPathSpec::new(vec![
                    PathCommand::MoveTo([0.0, 0.0]),
                    PathCommand::LineTo([30.0, 0.0]),
                    PathCommand::LineTo([30.0, 30.0]),
                ]),
                RED,
            ),
            None,
            [60.0, 60.0],
        ),
        (
            "stroked",
            Shape::new().fill_diagram_path(circle.clone().with_stroked(true), RED),
            None,
            [60.0, 60.0],
        ),
        (
            "gradient",
            Shape::new().fill_diagram_path(circle.clone().with_paint_kind(DiagramPaintKind::Gradient), RED),
            None,
            [60.0, 60.0],
        ),
        (
            "clip_mask",
            Shape::new().fill_diagram_path(circle.clone().with_clip_or_mask(true), RED),
            None,
            [60.0, 60.0],
        ),
        (
            "bowtie",
            Shape::new().fill_diagram_path(
                DiagramPathSpec::polygon(&[[0.0, 0.0], [30.0, 30.0], [30.0, 0.0], [0.0, 30.0]]),
                RED,
            ),
            None,
            [60.0, 60.0],
        ),
        (
            "concentrated_band",
            Shape::new().fill_diagram_path_with_budget(
                DiagramPathSpec::new(bars),
                RED,
                PathBudget::DEFAULT.with_max_total_curves(512).with_max_curves_per_band(16),
            ),
            None,
            [200.0, 60.0],
        ),
        (
            "projected_area",
            Shape::new().fill_diagram_path_with_budget(
                circle.clone(),
                RED,
                PathBudget::DEFAULT.with_max_projected_area_px(256.0),
            ),
            None,
            [60.0, 60.0],
        ),
        ("rotated", Shape::new().fill_diagram_path(circle.clone(), RED), Some(0.4), [60.0, 60.0]),
        (
            "non_uniform_view_box",
            Shape::new().fill_diagram_path(circle, RED).view_box(40.0, 40.0),
            None,
            [120.0, 40.0],
        ),
    ];

    for (name, shape, rot, size) in cases {
        let mut rt = Runtime::new(
            (shape, rot, size),
            |(sh, angle, [w, h]), _| {
                let mut node = canvas(sh.clone()).size(*w, *h);
                if let Some(a) = *angle {
                    node = node.rotate(a);
                }
                el().w_full().h_full().fill(Color::BLACK).child(node)
            },
            (240.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(outline_instances(&rt).is_empty(), "{name}: expected fallback, got analytic outline");
        if name == "concentrated_band" {
            // 80 contours exceed `MASK_FALLBACK_MIN_CONTOURS`, so the fallback uses a cached AAA mask.
            assert_eq!(mask_count(&rt), 1, "{name}: expected cached AAA coverage-mask fallback");
            let px = cpu_render(&rt, 240.0, 120.0, 1.0);
            assert_eq!(rgba_at(&px, 240, 0, 15), [255, 0, 0, 255], "{name}: mask fallback must paint bar 0");
        } else {
            assert!(triangle_count(&rt) > 0, "{name}: fallback must still draw triangulated fill");
        }
        assert!(!rt.text.atlas.outlines.has_records(), "{name}: rejected fill must not populate OutlineStore");
    }
}

#[test]
fn outlines_unavailable_and_store_headroom_exhaustion_fall_back_cleanly() {
    let circle = DiagramPathSpec::ellipse([20.0, 20.0], 16.0, 16.0);
    let mut rt = Runtime::new(
        circle.clone(),
        |spec, _| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(canvas(Shape::new().fill_diagram_path(spec.clone(), RED)).size(60.0, 60.0))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.text.atlas.outlines.set_support(Support::Unavailable);
    rt.frame(0.0);
    assert!(outline_instances(&rt).is_empty());
    assert!(triangle_count(&rt) > 0);

    // Drawn support with max rows below the default headroom reserve (65,536 texels).
    let mut rt_tight = Runtime::new(
        circle,
        |spec, _| {
            el().w_full()
                .h_full()
                .fill(Color::BLACK)
                .child(canvas(Shape::new().fill_diagram_path(spec.clone(), RED)).size(60.0, 60.0))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_tight.text.atlas.outlines.set_support(Support::Drawn);
    rt_tight.text.atlas.outlines.limit_rows(2);
    rt_tight.frame(0.0);
    assert!(outline_instances(&rt_tight).is_empty());
    assert!(triangle_count(&rt_tight) > 0);
    assert!(!rt_tight.text.atlas.outlines.has_records());
}
#[test]
fn non_finite_offset_skips_analytic_and_fallback_instances() {
    let circle = DiagramPathSpec::ellipse([10.0, 10.0], 8.0, 8.0);
    for bad in [[f32::NAN, 0.0], [f32::INFINITY, 0.0], [0.0, f32::NEG_INFINITY]] {
        let mut rt = Runtime::new(
            (circle.clone(), bad),
            |(spec, off), _| {
                let shape = Shape::new().fill_diagram_path_at(spec.clone(), *off, RED, PathBudget::DEFAULT);
                el().w_full().h_full().fill(Color::BLACK).child(canvas(shape).size(60.0, 60.0))
            },
            (80.0, 80.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        assert!(outline_instances(&rt).is_empty(), "bad offset {bad:?} must emit no outline");
        assert_eq!(triangle_count(&rt), 0, "bad offset {bad:?} must emit no triangles");
        assert!(!rt.text.atlas.outlines.has_records(), "bad offset {bad:?} must not populate store");
    }
}
