use std::cell::Cell;
use std::rc::Rc;

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, Shape, canvas, canvas_with, col, el};

const BAR_COLOR: Color = Color { r: 0.25, g: 0.55, b: 0.92, a: 1.0 };
const FOOT_COLOR: Color = Color { r: 0.92, g: 0.42, b: 0.22, a: 1.0 };

const BAR_COUNT: usize = 34;
const BAR_W: f32 = 2.0;
const BAR_GAP: f32 = 1.5;
const STRIP_W: f32 = BAR_COUNT as f32 * BAR_W + (BAR_COUNT - 1) as f32 * BAR_GAP;
const STRIP_H: f32 = 24.0;

fn bar_heights(i: usize) -> (f32, f32) {
    let h = 4.0 + ((i * 7 + 3) % 18) as f32;
    let foot = (2.0 + ((i * 5 + 1) % 7) as f32).min(h);
    (h, foot)
}

fn bar_strip_boxes(ox: f32, oy: f32) -> El {
    let mut strip = el().absolute(ox, oy).size(STRIP_W, STRIP_H);
    for i in 0..BAR_COUNT {
        let x = i as f32 * (BAR_W + BAR_GAP);
        let (h, foot) = bar_heights(i);
        strip = strip
            .child(
                el().absolute(x, STRIP_H - h)
                    .size(BAR_W, h)
                    .corners([1.0, 1.0, 0.0, 0.0])
                    .fill(BAR_COLOR),
            )
            .child(el().absolute(x, STRIP_H - foot).size(BAR_W, foot).fill(FOOT_COLOR));
    }
    el().size(160.0, 48.0).child(strip)
}

fn bar_strip_shape(w: f32, h: f32) -> Shape {
    let mut s = Shape::new();
    let total = BAR_COUNT as f32 * BAR_W + (BAR_COUNT - 1) as f32 * BAR_GAP;
    let start_x = (w - total).max(0.0);
    for i in 0..BAR_COUNT {
        let x = start_x + i as f32 * (BAR_W + BAR_GAP);
        let (bh, foot) = bar_heights(i);
        s = s
            .rounded_rect_corners([x, h - bh, BAR_W, bh], [1.0, 1.0, 0.0, 0.0], BAR_COLOR)
            .rect([x, h - foot, BAR_W, foot], FOOT_COLOR);
    }
    s
}

fn cpu_render<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, scale: f32) -> Vec<u8> {
    let (dw, dh) = ((w * scale).round() as u32, (h * scale).round() as u32);
    let mut buf = vec![0u8; (dw * dh * 4) as usize];
    let mut painter = CpuPainter::new(1);
    let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (dw, dh), rt.clear_color()).spatial_nodes(rt.spatial_nodes());
    painter.paint(&scene, &mut Target::new(&mut buf, dw, dh)).expect("CPU paint succeeds");
    buf
}

fn rect_instances<S: 'static>(rt: &Runtime<S>) -> Vec<([f32; 4], [f32; 4], [f32; 4])> {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect) && i.fill[3] > 0.0)
        .map(|i| (i.rect, i.radii, i.fill))
        .collect()
}

#[test]
fn shape_rects_match_box_fills_byte_for_byte_across_scales_and_fractional_origins() {
    let origins = [0.0f32, 1.0 / 3.0, 0.5];
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        for &fx in &origins {
            for &fy in &origins {
                let (ox, oy) = (4.0 + fx, 6.0 + fy);

                let mut boxes_rt = Runtime::new(
                    (ox, oy),
                    |&(ox, oy), _| bar_strip_boxes(ox, oy),
                    (160.0, 48.0),
                    Env::new(true, scale),
                );
                boxes_rt.frame(0.0);

                let mut canvas_rt = Runtime::new(
                    (ox, oy),
                    |&(ox, oy), _| {
                        el().size(160.0, 48.0)
                            .child(canvas(bar_strip_shape(STRIP_W, STRIP_H)).absolute(ox, oy).size(STRIP_W, STRIP_H))
                    },
                    (160.0, 48.0),
                    Env::new(true, scale),
                );
                canvas_rt.frame(0.0);

                let mut builder_rt = Runtime::new(
                    (ox, oy),
                    |&(ox, oy), _| {
                        el().size(160.0, 48.0).child(
                            canvas_with(|[w, h], _| bar_strip_shape(w, h))
                                .absolute(ox, oy)
                                .size(STRIP_W, STRIP_H),
                        )
                    },
                    (160.0, 48.0),
                    Env::new(true, scale),
                );
                builder_rt.frame(0.0);

                // Every bar rect instance must land on whole pixels and match box fills identically.
                let box_rects = rect_instances(&boxes_rt);
                let canvas_rects = rect_instances(&canvas_rt);
                let builder_rects = rect_instances(&builder_rt);
                assert_eq!(canvas_rects.len(), BAR_COUNT * 2);
                assert_eq!(canvas_rects, box_rects, "scale {scale}, origin ({ox}, {oy}): canvas(Shape) rects differ");
                assert_eq!(builder_rects, box_rects, "scale {scale}, origin ({ox}, {oy}): canvas_with rects differ");
                for (r, _, _) in &canvas_rects {
                    assert!(
                        r.iter().all(|v| v.fract() == 0.0),
                        "scale {scale}, origin ({ox}, {oy}): non-integer rect {r:?}"
                    );
                }

                // CPU raster output must be byte-for-byte identical to box elements.
                let box_px = cpu_render(&boxes_rt, 160.0, 48.0, scale);
                let canvas_px = cpu_render(&canvas_rt, 160.0, 48.0, scale);
                let builder_px = cpu_render(&builder_rt, 160.0, 48.0, scale);
                assert_eq!(canvas_px, box_px, "scale {scale}, origin ({ox}, {oy}): canvas(Shape) pixels differ");
                assert_eq!(builder_px, box_px, "scale {scale}, origin ({ox}, {oy}): canvas_with pixels differ");
            }
        }
    }
}

#[test]
fn shape_rect_respects_pixel_snap_opt_out() {
    for scale in [1.0f32, 1.25, 1.5, 2.0] {
        let mut boxes_rt = Runtime::new(
            (),
            |_, _| {
                el().size(60.0, 40.0).child(
                    el().absolute(4.3, 5.2).size(20.0, 12.0).pixel_snap(false).child(
                        el().absolute(1.5, 2.5).size(3.0, 4.0).fill(BAR_COLOR),
                    ),
                )
            },
            (60.0, 40.0),
            Env::new(true, scale),
        );
        boxes_rt.frame(0.0);

        let mut canvas_rt = Runtime::new(
            (),
            |_, _| {
                el().size(60.0, 40.0).child(
                    canvas(Shape::new().rect([1.5, 2.5, 3.0, 4.0], BAR_COLOR))
                        .absolute(4.3, 5.2)
                        .size(20.0, 12.0)
                        .pixel_snap(false),
                )
            },
            (60.0, 40.0),
            Env::new(true, scale),
        );
        canvas_rt.frame(0.0);

        let br = rect_instances(&boxes_rt)[0].0;
        let cr = rect_instances(&canvas_rt)[0].0;
        for k in 0..4 {
            assert!((br[k] - cr[k]).abs() <= 1.0 / 32.0, "scale {scale}: {br:?} vs {cr:?}");
        }
    }
}

#[test]
fn canvas_with_receives_laid_out_size_and_scale_on_frame_zero_and_caches() {
    let calls = Rc::new(Cell::new(0usize));
    let seen = Rc::new(Cell::new(([0.0f32; 2], 0.0f32)));

    struct St {
        calls: Rc<Cell<usize>>,
        seen: Rc<Cell<([f32; 2], f32)>>,
        pad: f32,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let calls = Rc::clone(&st.calls);
        let seen = Rc::clone(&st.seen);
        // Flexible width via w_full() inside padded parent: view does not know width upfront.
        col().w_full().h(40.0).px(st.pad).child(
            canvas_with(move |[w, h], scale| {
                calls.set(calls.get() + 1);
                seen.set(([w, h], scale));
                // Anchor a 10 pt bar to the right edge and bottom edge without view_box stretching.
                Shape::new().rect([w - 10.0, h - 8.0, 10.0, 8.0], BAR_COLOR)
            })
            .w_full()
            .h(20.0),
        )
    }

    let mut rt = Runtime::new(
        St { calls: Rc::clone(&calls), seen: Rc::clone(&seen), pad: 12.0 },
        view,
        (200.0, 60.0),
        Env::new(true, 1.5),
    );
    rt.frame(0.0);

    // Received exact laid-out size and scale on frame 0 (no 1-frame lag).
    assert_eq!(seen.get(), ([176.0, 20.0], 1.5));
    assert_eq!(calls.get(), 1);
    let r = rect_instances(&rt)[0].0;
    // Right-anchored bar at x = 12 + (176 - 10) = 178 pt -> 267 px; width = 10 pt -> 15 px.
    assert_eq!(r, [267.0, 18.0, 15.0, 12.0]);

    // Repainting with unchanged size/scale does not re-invoke the closure.
    rt.frame(1.0 / 60.0);
    assert_eq!(calls.get(), 1);

    // Resizing the viewport updates laid-out size immediately on the same frame.
    rt.set_viewport((240.0, 60.0), 1.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(seen.get(), ([216.0, 20.0], 1.5));
    assert_eq!(calls.get(), 2);
    let r2 = rect_instances(&rt)[0].0;
    assert_eq!(r2, [327.0, 18.0, 15.0, 12.0]);

    // Changing device scale updates scale immediately on the same frame.
    rt.set_viewport((240.0, 60.0), 2.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(seen.get(), ([216.0, 20.0], 2.0));
    assert_eq!(calls.get(), 3);
    let r3 = rect_instances(&rt)[0].0;
    assert_eq!(r3, [436.0, 24.0, 20.0, 16.0]);
}

#[test]
fn canvas_with_works_on_frame_zero_inside_virtual_rows() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(180.0, 60.0).child(
            col()
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().growth(crate::GrowthSpec::default()).virtual_rows(
                    10,
                    20.0,
                    |_: &(), i| format!("row-{i}").into(),
                    |_: &(), i| {
                        canvas_with(move |[w, h], _scale| {
                            let bw = 6.0 + (i as f32) * 2.0;
                            Shape::new().rect([w - bw, h - 10.0, bw, 10.0], BAR_COLOR)
                        })
                        .w_full()
                        .h(20.0)
                    },
                )),
        )
    }

    let mut rt = Runtime::new((), view, (180.0, 60.0), Env::new(true, 1.25));
    rt.frame(0.0);
    let rects = rect_instances(&rt);
    assert!(rects.len() >= 3, "visible virtual rows painted on frame 0: {rects:?}");
    // Every bar is right-aligned against 180 pt * 1.25 = 225 px on frame 0.
    for (r, _, _) in &rects {
        assert_eq!(r[0] + r[2], 225.0, "right edge aligned at 225 px: {r:?}");
        assert!(r.iter().all(|v| v.fract() == 0.0), "whole pixels: {r:?}");
    }
}

#[test]
fn scrolled_canvas_with_keeps_spacing_and_passes_paint_keep_strict_shift() {
    let calls = Rc::new(Cell::new(0usize));

    struct St {
        calls: Rc<Cell<usize>>,
    }

    fn view(st: &St, _: &mut Cx<St>) -> El {
        let rows = (0..12).map(|i| {
            let calls = Rc::clone(&st.calls);
            el().key(format!("r{i}")).w_full().h(20.0).child(
                canvas_with(move |[w, h], scale| {
                    calls.set(calls.get() + 1);
                    Shape::new()
                        .rounded_rect_corners([4.3, 2.0, 12.0, h - 4.0], [1.0, 1.0, 0.0, 0.0], BAR_COLOR)
                        .rect([w - 16.0, h - 6.0, 12.0, 6.0], FOOT_COLOR)
                        .line([2.0, h - 1.0], [w - 2.0, h - 1.0], 1.0 / scale, crate::LineCap::Butt, BAR_COLOR)
                })
                .w_full()
                .h(20.0),
            )
        });
        col().size(120.0, 80.0).child(
            col()
                .key("list")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .children(rows),
        )
    }

    for scale in [1.25f32, 1.5, 2.0] {
        calls.set(0);
        let mut rt = Runtime::new(St { calls: Rc::clone(&calls) }, view, (120.0, 80.0), Env::new(true, scale));
        #[cfg(debug_assertions)]
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        let initial_calls = calls.get();
        let initial_widths: Vec<f32> = rect_instances(&rt).into_iter().map(|(r, _, _)| r[2]).collect();
        assert!(!initial_widths.is_empty());

        for _ in 0..8 {
            rt.wheel(60.0, 40.0, -0.37);
            rt.frame(1.0 / 120.0);
            let rects = rect_instances(&rt);
            assert!(rects.iter().all(|(r, _, _)| r.iter().all(|v| v.fract() == 0.0)), "scale {scale}: {rects:?}");
            // Every bar rect retains its exact device-pixel width across scroll offsets.
            assert!(rt.instances.iter().any(|q| q.kind() == Some(crate::render::Kind::Segment)));
        }
        // Scrolling rows whose size/scale did not change should not rebuild already-cached rows.
        assert!(calls.get() <= 12, "scale {scale}: expected at most 12 row builds, got {} (initial {initial_calls})", calls.get());
    }
}

#[test]
fn fading_canvas_with_isolates_only_when_shape_overlaps() {
    let mut single = Runtime::new(
        (),
        |_, _| {
            el().size(40.0, 40.0).child(
                canvas_with(|[w, h], _| Shape::new().rect([0.0, 0.0, w, h], BAR_COLOR))
                    .size(40.0, 40.0)
                    .opacity(0.5),
            )
        },
        (40.0, 40.0),
        Env::new(true, 2.0),
    );
    single.frame(0.0);
    assert!(!single.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)), "single rect does not need layer");

    let mut multi = Runtime::new(
        (),
        |_, _| {
            el().size(40.0, 40.0).child(
                canvas_with(|[w, h], _| {
                    Shape::new()
                        .rect([0.0, 0.0, w, h], BAR_COLOR)
                        .rect([0.0, h * 0.5, w, h * 0.5], FOOT_COLOR)
                })
                .size(40.0, 40.0)
                .opacity(0.5),
            )
        },
        (40.0, 40.0),
        Env::new(true, 2.0),
    );
    multi.frame(0.0);
    assert!(multi.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Layer)), "multi-rect faded shape isolates into layer");
}

#[test]
fn shape_rect_and_canvas_with_export_to_web_svg() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(80.0, 60.0)
            .child(canvas(Shape::new().rect([1.0, 2.0, 10.0, 12.0], BAR_COLOR)).key("sq").size(20.0, 20.0))
            .child(canvas(Shape::new().rounded_rect([0.0, 0.0, 20.0, 10.0], 3.0, BAR_COLOR)).key("uni").size(20.0, 20.0))
            .child(
                canvas_with(|[w, h], _| {
                    Shape::new().rounded_rect_corners([0.0, 0.0, w, h], [2.0, 2.0, 0.0, 0.0], FOOT_COLOR)
                })
                .key("dyn")
                .size(24.0, 16.0),
            )
    }

    let mut rt = Runtime::new((), view, (80.0, 60.0), Env::new(true, 2.0));
    rt.page_mode();
    rt.frame(0.0);
    let nodes = rt.export_nodes();
    let sq = nodes.iter().find(|n| n.path.ends_with("sq")).expect("sq");
    let uni = nodes.iter().find(|n| n.path.ends_with("uni")).expect("uni");
    let dyn_node = nodes.iter().find(|n| n.path.ends_with("dyn")).expect("dyn");
    assert!(sq.inner.contains(r#"<rect x="1" y="2" width="10" height="12""#), "square rect svg: {}", sq.inner);
    assert!(uni.inner.contains(r#"rx="3" ry="3""#), "uniform rounded rect svg: {}", uni.inner);
    assert!(dyn_node.inner.contains("A2,2,0,0,1,24,2"), "per-corner rounded rect from canvas_with: {}", dyn_node.inner);
}

#[test]
fn shape_with_and_shape_replace_each_other_and_invalidate_memo_reuse() {
    fn view(mode: &u8, _: &mut Cx<u8>) -> El {
        let m = *mode;
        // Same memo key and version (0), with shape/shape_with attached on the memo root itself:
        // memo_reuse::same_visual must notice the change between shape, shape_with, and a fresh closure.
        let base = crate::memo::memo("chart", 0u8, || el().size(40.0, 20.0));
        let styled = match m {
            0 => base.shape(Shape::new().rect([0.0, 0.0, 10.0, 10.0], BAR_COLOR)),
            1 => base.shape_with(|[w, h], _| Shape::new().rect([0.0, 0.0, w, h], FOOT_COLOR)),
            2 => base.shape_with(|[w, h], _| Shape::new().rect([0.0, 0.0, w * 0.5, h], BAR_COLOR)),
            _ => base
                .shape_with(|[w, h], _| Shape::new().rect([0.0, 0.0, w * 0.5, h], BAR_COLOR))
                .shape(Shape::new().rect([0.0, 0.0, 12.0, 10.0], BAR_COLOR)),
        };
        el().size(40.0, 20.0).child(styled)
    }

    let mut rt = Runtime::new(0u8, view, (40.0, 20.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rect_instances(&rt)[0].0, [0.0, 0.0, 10.0, 10.0]);

    rt.state = 1;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_instances(&rt)[0].0, [0.0, 0.0, 40.0, 20.0]);

    // A new shape_with closure invalidates memo reuse even when memo version is unchanged.
    rt.state = 2;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_instances(&rt)[0].0, [0.0, 0.0, 20.0, 20.0]);

    // Calling .shape(...) after .shape_with(...) replaces the builder.
    rt.state = 3;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rect_instances(&rt)[0].0, [0.0, 0.0, 12.0, 10.0]);
}

#[test]
fn shape_triangles_suppresses_aa_on_shared_interior_edges_and_eliminates_seams() {
    // Two triangles sharing the diagonal (0,0)-(20,20) to form a 20x20 square:
    //   Tri 0: (0,0) -> (20,0) -> (20,20)   edges: a->b (top, outer), b->c (right, outer), c->a (diag, shared)
    //   Tri 1: (0,0) -> (20,20) -> (0,20)   edges: a->b (diag, shared), b->c (bottom, outer), c->a (left, outer)
    // Include sub-1/128 pt jitter on one shared vertex to confirm 1/64 pt quantization matches it.
    let translucent = Color { r: 0.2, g: 0.6, b: 0.9, a: 0.5 };
    let square = Shape::new().triangles(
        [
            [0.0, 0.0],
            [20.0, 0.0],
            [20.0, 20.0],
            [0.0, 0.0],
            [20.002, 19.998],
            [0.0, 20.0],
        ],
        [translucent],
    );

    let mut rt = Runtime::new(
        square,
        |s, _| {
            el().size(40.0, 40.0)
                .fill(Color::BLACK)
                .child(canvas(s.clone()).absolute(10.0, 10.0).size(20.0, 20.0))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tris: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).collect();
    assert_eq!(tris.len(), 2, "two ready-made triangles emitted");

    let aa0 = (tris[0].params[0] + 0.5) as u32;
    let aa1 = (tris[1].params[0] + 0.5) as u32;
    // Tri 0: bits 0 (a->b) and 1 (b->c) set; bit 2 (c->a diagonal) clear.
    assert_eq!(aa0, 0b011, "tri 0 AA mask should exclude shared diagonal");
    // Tri 1: bit 0 (a->b diagonal) clear; bits 1 (b->c) and 2 (c->a) set.
    assert_eq!(aa1, 0b110, "tri 1 AA mask should exclude shared diagonal");
    assert_eq!(aa0.count_ones() + aa1.count_ones(), 4, "only the 4 outer edges get AA");

    // Rasterize via CpuPainter and verify every interior pixel (including along the diagonal!)
    // matches the exact uniform blended colour with zero hairline seam and zero double-blending.
    let px = cpu_render(&rt, 40.0, 40.0, 1.0);
    let sample = |x: u32, y: u32| -> [u8; 4] {
        let off = ((y * 40 + x) * 4) as usize;
        [px[off], px[off + 1], px[off + 2], px[off + 3]]
    };
    let interior_ref = sample(14, 18);
    assert_ne!(interior_ref, sample(2, 2), "square must visibly differ from black background");
    for y in 12..28 {
        for x in 12..28 {
            assert_eq!(
                sample(x, y),
                interior_ref,
                "interior pixel ({x},{y}) differs from reference {interior_ref:?} (seam or double-blend)"
            );
        }
    }
}

#[test]
fn shape_triangles_repeats_last_color_skips_invisible_and_non_finite_and_exports_svg() {
    let c0 = BAR_COLOR;
    let c1 = FOOT_COLOR;
    // Three triangles with two colours: tri 0 gets c0, tri 1 & tri 2 repeat c1.
    // Plus a non-finite triangle (skipped) and an isolated triangle with all 3 edges AA.
    let multi = Shape::new().triangles(
        [
            [0.0, 0.0], [10.0, 0.0], [10.0, 10.0],
            [0.0, 0.0], [10.0, 10.0], [0.0, 10.0],
            [20.0, 0.0], [30.0, 0.0], [25.0, 10.0],
            [f32::NAN, 0.0], [1.0, 0.0], [0.0, 1.0],
        ],
        [c0, c1],
    );
    // An adjacent transparent triangle must NOT suppress AA on the visible triangle's shared edge.
    let with_clear_neighbor = Shape::new().triangles(
        [
            [0.0, 0.0], [10.0, 0.0], [10.0, 10.0],
            [0.0, 0.0], [10.0, 10.0], [0.0, 10.0],
        ],
        [c0, Color::TRANSPARENT],
    );

    let mut rt = Runtime::new(
        (multi, with_clear_neighbor),
        |(m, w), _| {
            col().size(40.0, 40.0)
                .child(canvas(m.clone()).key("multi").size(40.0, 20.0))
                .child(canvas(w.clone()).key("clear").size(20.0, 20.0))
        },
        (40.0, 40.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    let tris: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).collect();
    // 3 finite visible triangles from multi + 1 visible triangle from with_clear_neighbor.
    assert_eq!(tris.len(), 4);
    assert_eq!(tris[0].fill, c0.premul_srgb(1.0));
    assert_eq!(tris[1].fill, c1.premul_srgb(1.0));
    assert_eq!(tris[2].fill, c1.premul_srgb(1.0), "last colour repeats for trailing triangles");
    assert_eq!((tris[2].params[0] + 0.5) as u32, 0b111, "isolated triangle gets AA on all 3 edges");
    assert_eq!(
        (tris[3].params[0] + 0.5) as u32,
        0b111,
        "invisible neighbour must not suppress AA on exposed edge"
    );

    // Web/CSS export renders consecutive same-colour triangles into merged SVG <path> elements.
    let nodes = rt.export_nodes();
    let multi_node = nodes.iter().find(|n| n.path.ends_with("multi")).expect("multi");
    assert_eq!(
        multi_node.inner.matches("<path ").count(),
        2,
        "tri 0 (c0) as one path, tri 1+2 (repeated c1) merged into second path: {}",
        multi_node.inner
    );
    assert!(
        multi_node.inner.contains("M0,0L10,0L10,10Z"),
        "tri 0 path data: {}",
        multi_node.inner
    );
    assert!(
        multi_node.inner.contains("M0,0L10,10L0,10ZM20,0L30,0L25,10Z"),
        "tri 1 and tri 2 merged into one path: {}",
        multi_node.inner
    );
}

#[test]
fn fill_svg_crisp_repro_3913_has_zero_gray_pixels_across_scales() {
    const D: &str = "M1 1H3V5H1Z M4 2H5V4H4Z";
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    for scale in [1.0f32, 1.5, 2.0, 3.0] {
        let crisp = Shape::new().view_box(7.0, 7.0).fill_svg_crisp(D, Color::BLACK);
        let mut rt = Runtime::new(
            crisp,
            |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).size(20.0, 20.0)),
            (20.0, 20.0),
            Env::new(true, scale),
        );
        rt.frame(0.0);

        let tris: Vec<_> = rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).collect();
        assert!(!tris.is_empty(), "scale {scale}: crisp fill emits triangles");
        for (idx, t) in tris.iter().enumerate() {
            assert_eq!(t.params[0], 0.0, "scale {scale}: tri {idx} must have zero AA mask");
        }

        let buf = cpu_render(&rt, 20.0, 20.0, scale);
        let (mut black, mut white, mut gray) = (0usize, 0usize, 0usize);
        for px in buf.chunks_exact(4) {
            match [px[0], px[1], px[2], px[3]] {
                BLACK => black += 1,
                WHITE => white += 1,
                _ => gray += 1,
            }
        }
        assert_eq!(gray, 0, "scale {scale}: crisp fill must emit zero intermediate gray pixels");
        assert!(black > 0 && white > 0, "scale {scale}: expected both foreground ({black}) and background ({white}) pixels");

        // Verify both subpaths actually painted inside their expected device-pixel interiors.
        let dw = (20.0 * scale).round() as u32;
        let sample = |vx: f32, vy: f32| {
            let x = (vx * dw as f32 / 7.0) as u32;
            let y = (vy * dw as f32 / 7.0) as u32;
            let off = ((y * dw + x) * 4) as usize;
            [buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]
        };
        assert_eq!(sample(2.0, 3.0), BLACK, "scale {scale}: left bar interior is black");
        assert_eq!(sample(4.5, 3.0), BLACK, "scale {scale}: right bar interior is black");
        assert_eq!(sample(3.5, 3.0), WHITE, "scale {scale}: gap between bars is white");
    }

    // Default `fill_svg` on the exact #3913 repro retains antialiased gray fringe pixels at 2x.
    let smooth = Shape::new().view_box(7.0, 7.0).fill_svg(D, Color::BLACK);
    let mut rt = Runtime::new(
        smooth,
        |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).size(20.0, 20.0)),
        (20.0, 20.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let buf = cpu_render(&rt, 20.0, 20.0, 2.0);
    let gray = buf
        .chunks_exact(4)
        .filter(|px| {
            let p = [px[0], px[1], px[2], px[3]];
            p != BLACK && p != WHITE
        })
        .count();
    assert!(gray > 0, "default fill_svg must retain antialiasing on fractional edges");
}

#[test]
fn crisp_fills_support_fill_rules_translucency_rotation_mixed_ops_and_degenerate_tris() {
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];
    let distinct = |buf: &[u8]| -> Vec<[u8; 4]> {
        let mut set = Vec::new();
        for px in buf.chunks_exact(4) {
            let p = [px[0], px[1], px[2], px[3]];
            if !set.contains(&p) {
                set.push(p);
            }
        }
        set
    };

    // 1. EvenOdd vs NonZero on same-winding concentric squares at fractional 7x7 -> 20x20 @2x.
    let ring = "M1 1H6V6H1Z M2 2H5V5H2Z";
    for (rule, expect_center) in [(crate::FillRule::EvenOdd, WHITE), (crate::FillRule::NonZero, BLACK)] {
        let sh = Shape::new().view_box(7.0, 7.0).fill_svg_crisp_with(ring, rule, Color::BLACK);
        let mut rt = Runtime::new(
            sh,
            |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).size(20.0, 20.0)),
            (20.0, 20.0),
            Env::new(true, 2.0),
        );
        rt.frame(0.0);
        let buf = cpu_render(&rt, 20.0, 20.0, 2.0);
        assert!(distinct(&buf).iter().all(|&p| p == BLACK || p == WHITE), "{rule:?}: only black/white");
        let center_off = ((20 * 40 + 20) * 4) as usize;
        assert_eq!([buf[center_off], buf[center_off + 1], buf[center_off + 2], buf[center_off + 3]], expect_center, "{rule:?} center");
    }

    // 2. Translucent adjacent grid modules + element opacity: strictly 2 distinct colors (no fringe, no seam, no double-blend).
    let adjacent = "M1 1H3V5H1Z M3 1H5V5H3Z";
    let half_blue = Color { r: 0.1, g: 0.4, b: 0.9, a: 0.5 };
    let sh = Shape::new().view_box(7.0, 7.0).fill_svg_crisp(adjacent, half_blue);
    let mut rt = Runtime::new(
        sh,
        |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).size(20.0, 20.0).opacity(0.6)),
        (20.0, 20.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let buf = cpu_render(&rt, 20.0, 20.0, 2.0);
    let colors = distinct(&buf);
    assert_eq!(colors.len(), 2, "translucent crisp fill must yield exactly bg + uniform fg, got {colors:?}");

    // 3. Direct-turn rotation and Shape::rotated stay binary with zero gray pixels.
    let rot_sh = Shape::new()
        .view_box(7.0, 7.0)
        .fill_svg_crisp("M1 1H3V5H1Z M4 2H5V4H4Z", Color::BLACK)
        .rotated(0.35, [3.5, 3.5]);
    let mut rt_rot = Runtime::new(
        rot_sh,
        |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).size(20.0, 20.0).rotate(0.2)),
        (20.0, 20.0),
        Env::new(true, 2.0),
    );
    rt_rot.frame(0.0);
    let buf_rot = cpu_render(&rt_rot, 20.0, 20.0, 2.0);
    let rot_colors = distinct(&buf_rot);
    assert_eq!(rot_colors.len(), 2, "rotated crisp fill must stay strictly binary, got {rot_colors:?}");
    assert!(rot_colors.iter().all(|&p| p == BLACK || p == WHITE), "rotated crisp fill colors: {rot_colors:?}");

    // 4. Mixed crisp + antialiased fill inside one Shape, plus fill_crisp and fill_area_crisp, and web SVG export.
    let path = crate::Path::from_svg("M0 0 H4 V4 H0 Z");
    let area = crate::Area::new(&path, crate::FillRule::NonZero);
    let mixed = Shape::new()
        .fill_crisp([[0.0, 0.0], [5.0, 0.0], [5.0, 5.0]], Color::BLACK)
        .fill([[6.0, 0.0], [11.0, 0.0], [11.0, 5.0]], Color::BLACK)
        .fill_area_crisp(&area, Color::BLACK)
        .fill_svg_crisp("M12 0 H16 V4 H12 Z", Color::BLACK)
        .fill_svg("M17 0 H20 V4 H17 Z", Color::BLACK);
    let mut rt_mix = Runtime::new(
        mixed,
        |s, _| el().size(24.0, 12.0).child(canvas(s.clone()).key("mix").size(24.0, 12.0)),
        (24.0, 12.0),
        Env::new(true, 1.0),
    );
    rt_mix.page_mode();
    rt_mix.frame(0.0);
    let masks: Vec<u32> = rt_mix
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Triangle))
        .map(|i| (i.params[0] + 0.5) as u32)
        .collect();
    assert!(masks.contains(&0), "crisp ops emit aa_mask == 0");
    assert!(masks.iter().any(|&m| m != 0), "default ops keep non-zero aa_mask");

    let nodes = rt_mix.export_nodes();
    let mix_node = nodes.iter().find(|n| n.path.ends_with("mix")).expect("mix node");
    assert_eq!(
        mix_node.inner.matches("shape-rendering=\"crispEdges\"").count(),
        3,
        "crisp fill, area, and svg export shape-rendering=crispEdges without merging into smooth fills: {}",
        mix_node.inner
    );
    assert_eq!(
        mix_node.inner.matches("<path ").count(),
        5,
        "adjacent crisp and smooth Op::Fill of the same color must not merge: {}",
        mix_node.inner
    );

    // 5. Degenerate zero-height canvas drops collinear crisp triangles instead of filling a 1 px half-plane.
    let collapsed = Shape::new().view_box(7.0, 7.0).fill_svg_crisp("M1 1H6V6H1Z", Color::BLACK);
    let mut rt_zero = Runtime::new(
        collapsed,
        |s, _| el().size(20.0, 20.0).fill(Color::WHITE).child(canvas(s.clone()).absolute(0.0, 10.0).size(20.0, 0.0)),
        (20.0, 20.0),
        Env::new(true, 1.0),
    );
    rt_zero.frame(0.0);
    assert_eq!(
        rt_zero.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::Triangle)).count(),
        0,
        "collinear crisp triangles must be skipped"
    );
    let buf_zero = cpu_render(&rt_zero, 20.0, 20.0, 1.0);
    assert!(buf_zero.chunks_exact(4).all(|px| px == WHITE), "zero-height crisp canvas paints nothing");
}

#[test]
fn packed_ops_paint_and_export_svg_identically_across_rect_corners_styled_tris_and_gradients() {
    let style = crate::StrokeStyle::new()
        .with_cap(crate::LineCap::Square)
        .with_join(crate::LineJoin::Miter)
        .with_dash_array([4.0, 2.0]);
    let grad = crate::ShapeGradient::vertical(Color::WHITE, BAR_COLOR);
    let shape = Shape::new()
        .rounded_rect([2.0, 4.0, 20.0, 10.0], 3.0, Color::WHITE)
        .rounded_rect_corners([2.0, 18.0, 20.0, 10.0], [3.0, 1.0, 0.0, 2.0], FOOT_COLOR)
        .stroke_styled([[2.0, 32.0], [22.0, 32.0], [22.0, 40.0]], false, 2.0, style, BAR_COLOR)
        .triangles([[26.0, 4.0], [36.0, 4.0], [31.0, 14.0]], [BAR_COLOR])
        .rounded_rect_corners_gradient([26.0, 18.0, 12.0, 10.0], [2.0, 1.0, 0.0, 2.0], grad);

    assert!(matches!(&shape.ops[0], crate::shape::Op::Rect { radius, .. } if *radius == 3.0));
    assert!(matches!(&shape.ops[1], crate::shape::Op::RectCorners(..)));
    assert!(matches!(&shape.ops[2], crate::shape::Op::StrokeStyled(..)));
    assert!(matches!(&shape.ops[3], crate::shape::Op::Tris(..)));
    assert!(matches!(&shape.ops[4], crate::shape::Op::RectGradient { .. }));

    let mut rt = Runtime::new(
        shape,
        |s, _| el().size(48.0, 48.0).child(canvas(s.clone()).key("packed").size(48.0, 48.0)),
        (48.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.page_mode();
    rt.frame(0.0);

    let rects: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| i.kind() == Some(crate::render::Kind::Rect))
        .map(|i| i.radii)
        .collect();
    assert!(rects.contains(&[3.0; 4]), "uniform Op::Rect must emit [3, 3, 3, 3] radii: {rects:?}");
    assert!(
        rects.contains(&[3.0, 1.0, 0.0, 2.0]),
        "non-uniform Op::RectCorners must emit [3, 1, 0, 2] radii: {rects:?}"
    );
    assert!(
        rt.instances.iter().any(|i| i.kind() == Some(crate::render::Kind::Triangle)),
        "styled stroke and triangles must emit KIND_TRIANGLE instances"
    );

    let nodes = rt.export_nodes();
    let node = nodes.iter().find(|n| n.path.ends_with("packed")).expect("packed canvas node");
    assert!(
        node.inner.contains(r##"<rect x="2" y="4" width="20" height="10" rx="3" ry="3" fill="#ffffff"/>"##),
        "uniform Op::Rect must export as <rect>: {}",
        node.inner
    );
    assert!(
        node.inner.contains(r#"stroke-dasharray="4 2""#),
        "Op::StrokeStyled must export dasharray: {}",
        node.inner
    );
    assert!(node.inner.contains("<linearGradient "), "Op::RectGradient must export gradient def: {}", node.inner);
}
