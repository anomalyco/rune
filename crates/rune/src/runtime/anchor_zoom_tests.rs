//! `El::anchored` inside a zoomed page: the overlay draws at its anchor's zoom, beside where the
//! anchor draws, flips by its zoomed size, and hits where it draws.
use super::*;
use crate::el::{Align, Side};
use crate::{Cx, El, Env, TextStyle, col, el, text};

#[derive(Clone, Copy, Default)]
struct S {
    zoom: f32,
    /// The anchor's top edge in the page.
    top: f32,
    /// How the overlay takes the zoom.
    mode: Mode,
    presses: u32,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Mode {
    #[default]
    Inherit,
    /// Scales itself, as an app that zooms its popovers by hand does.
    OwnScale,
    Unscaled,
}

fn view(s: &S, _: &mut Cx<S>) -> El {
    let page = col().key("page").size(800.0, 600.0).scale(s.zoom).origin(0.0, 0.0)
        .child(el().key("target").absolute(100.0, s.top).size(80.0, 20.0));
    let pop = col().key("pop").w(120.0).h(60.0).padding(10.0)
        .child(el().key("btn").size(100.0, 30.0).on_press(|s: &mut S| s.presses += 1)
            .child(text("Rename").key("label").font(TextStyle::new(13.0, 400.0))))
        .anchored("target", Side::Bottom, Align::Start, 5.0);
    let pop = match s.mode {
        Mode::Inherit => pop,
        Mode::OwnScale => pop.scale(s.zoom).origin(0.0, 0.0),
        Mode::Unscaled => pop.anchored_unscaled(),
    };
    col().size(800.0, 600.0).child(page).child(pop)
}

fn run(s: S) -> Runtime<S> {
    let mut rt = Runtime::new(s, view, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    rt
}

fn rect(rt: &Runtime<S>, key: &str) -> [f32; 4] { rt.presented(key).unwrap().0 }

#[test]
fn at_zoom_one_the_overlay_sits_below_its_anchor_at_its_own_size() {
    let rt = run(S { zoom: 1.0, top: 100.0, ..S::default() });
    assert_eq!(rect(&rt, "target"), [100.0, 100.0, 80.0, 20.0]);
    assert_eq!(rect(&rt, "pop"), [100.0, 125.0, 120.0, 60.0]);
    assert_eq!(rect(&rt, "btn"), [110.0, 135.0, 100.0, 30.0]);
}

#[test]
fn at_zoom_one_point_six_the_overlay_draws_at_the_zoom_beside_the_drawn_anchor() {
    let rt = run(S { zoom: 1.6, top: 100.0, ..S::default() });
    assert_eq!(rect(&rt, "target"), [160.0, 160.0, 128.0, 32.0]);
    // The gap zooms too: 5 points at 1.6 is 8.
    assert_eq!(rect(&rt, "pop"), [160.0, 200.0, 192.0, 96.0]);
    assert_eq!(rect(&rt, "btn"), [176.0, 216.0, 160.0, 48.0]);
    // Its text rasterizes at the zoom, as the page's does.
    let label = rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("label")).unwrap();
    assert!(rt.paint.inh_mod_of(&rt.paint.inh_scratch[label]).scale == 1.6 && rt.paint.inh_scratch[label].scale_motion == ScaleMotion::Still);
}

#[test]
fn at_zoom_one_point_six_it_flips_by_its_zoomed_size() {
    // At 1.0 the 60 point overlay fits below an anchor ending at 320.
    let rt = run(S { zoom: 1.0, top: 300.0, ..S::default() });
    assert_eq!(rect(&rt, "pop")[1], 325.0);
    // At 1.6 the anchor ends at 512 and the 96 point overlay would end at 616, past the window,
    // so it goes above: 480 - 8 - 96.
    let rt = run(S { zoom: 1.6, top: 300.0, ..S::default() });
    assert_eq!(rect(&rt, "target"), [160.0, 480.0, 128.0, 32.0]);
    assert_eq!(rect(&rt, "pop"), [160.0, 376.0, 192.0, 96.0]);
}

#[test]
fn at_zoom_one_point_six_a_button_in_the_overlay_hits_where_it_draws() {
    let mut rt = run(S { zoom: 1.6, top: 100.0, ..S::default() });
    // Inside the zoomed button (176..336, 216..264), outside where it would sit unzoomed.
    rt.pointer_down(320.0, 255.0);
    rt.pointer_up(320.0, 255.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.presses, 1);
    assert_eq!(rt.element_at(320.0, 255.0).as_ref().and_then(|e| e.key()), Some("btn"));
}

#[test]
fn an_overlay_that_scales_itself_is_not_zoomed_twice() {
    let rt = run(S { zoom: 1.6, top: 100.0, mode: Mode::OwnScale, ..S::default() });
    assert_eq!(rect(&rt, "pop")[2..], [192.0, 96.0]);
}

#[test]
fn an_unscaled_overlay_stays_at_window_scale_beside_the_drawn_anchor() {
    let rt = run(S { zoom: 1.6, top: 100.0, mode: Mode::Unscaled, ..S::default() });
    assert_eq!(rect(&rt, "pop"), [160.0, 197.0, 120.0, 60.0]);
}

fn long_list(zoom: &f32, _: &mut Cx<f32>) -> El {
    let rows = col().key("rows").children((0..40).map(|i| el().key(format!("row{i}")).w(100.0).h(20.0)));
    let list = col().key("scroll").shrink().min_h(0.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows);
    let page = col().size(800.0, 600.0).scale(*zoom).origin(0.0, 0.0)
        .child(el().key("target").absolute(100.0, 100.0).size(80.0, 20.0));
    col().size(800.0, 600.0).child(page)
        .child(col().key("menu").w(100.0).child(list).anchored_fit("target", Side::Bottom, Align::Start, 5.0))
}

#[test]
fn at_zoom_one_point_six_a_fitted_list_fits_the_room_it_draws_in() {
    let mut rt = Runtime::new(1.6, long_list, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..120 { rt.frame(1.0 / 120.0); }
    // The anchor draws down to 192 and the gap is 8, so 600 - 8 - 200 = 392 points are left.
    let r = rect_of(&rt, "menu");
    assert_eq!(r[1], 200.0);
    assert!(r[3] <= 392.0 && r[3] > 390.0, "drawn within the room below: {r:?}");
}

fn rect_of<T>(rt: &Runtime<T>, key: &str) -> [f32; 4] { rt.presented(key).unwrap().0 }

fn node_idx<T>(rt: &Runtime<T>, key: &str) -> usize {
    rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).unwrap()
}

fn assert_finite_inh(pinh: &Inh, pcold: &InhCold, ctx: &str) {
    assert!(pinh.dx.is_finite() && pinh.dy.is_finite(), "{ctx}: dx/dy=({}, {})", pinh.dx, pinh.dy);
    assert!(pinh.rigid[0].is_finite() && pinh.rigid[1].is_finite(), "{ctx}: rigid={:?}", pinh.rigid);
    assert!(pcold.anchor[0].is_finite() && pcold.anchor[1].is_finite(), "{ctx}: anchor={:?}", pcold.anchor);
    assert!(pcold.scale_target.is_finite(), "{ctx}: scale_target={}", pcold.scale_target);
}

#[test]
fn overflowed_nested_ancestor_scales_and_boundary_do_not_panic_or_emit_nan() {
    fn view(scale: &f32, _: &mut Cx<f32>) -> El {
        let inner = col()
            .key("inner")
            .size(400.0, 300.0)
            .scale(*scale)
            .origin(0.0, 0.0)
            .child(el().key("bound").absolute(20.0, 20.0).size(300.0, 200.0))
            .child(el().key("target").absolute(100.0, 100.0).size(80.0, 20.0));
        let outer = col().key("outer").size(800.0, 600.0).scale(*scale).origin(0.0, 0.0).child(inner);
        let pop_fwd = el()
            .key("pop-fwd")
            .size(120.0, 60.0)
            .anchored("target", Side::Bottom, Align::Start, 5.0)
            .anchored_in("bound");
        let pop = el()
            .key("pop")
            .size(120.0, 60.0)
            .anchored_fit("target", Side::Bottom, Align::Start, 5.0)
            .anchored_in("bound");
        col().size(800.0, 600.0).child(pop_fwd).child(outer).child(pop)
    }

    let win = [0.0, 0.0, 800.0, 600.0];
    for scale in [1e25_f32, 1e38_f32] {
        let mut rt = Runtime::new(scale, view, (800.0, 600.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let (pop_i, fwd_i, target_i, bound_i) = (
            node_idx(&rt, "pop"),
            node_idx(&rt, "pop-fwd"),
            node_idx(&rt, "target"),
            node_idx(&rt, "bound"),
        );
        let core = rt.core();
        assert_eq!(inherited_zoom(&core.tree.nodes, pop_i, &|m: &Node| m.static_scale), MAX_ZOOM);
        let raw_t = core.node_target(target_i);
        let zr = zoomed_rect(&core.tree.nodes, core.geom(), &core.scroll.scrolls, &core.commit.virtuals, target_i, raw_t, (800.0, 600.0), win);
        let zb = anchor_bounds_zoomed(&core.tree.nodes, core.geom(), &core.scroll.scrolls, &core.commit.virtuals, Some(bound_i), (800.0, 600.0), win);
        assert!(rect_all_finite(zr), "scale={scale}: zoomed_rect={zr:?}");
        assert!(rect_all_finite(zb), "scale={scale}: anchor_bounds_zoomed={zb:?}");
        assert!(zb[0] >= 0.0 && zb[1] >= 0.0 && zb[2] <= 800.0 && zb[3] <= 600.0, "scale={scale}: zb={zb:?}");
        if scale == 1e38_f32 {
            assert_eq!(zr, raw_t, "immediate overflow falls back to unzoomed rect");
        }
        assert!(rect_all_finite(core.node_target(pop_i)), "scale={scale}: pop target");
        assert!(rect_all_finite(core.node_target(fwd_i)), "scale={scale}: fwd target");
        assert!(rect_all_finite(rect_of(&rt, "pop")), "scale={scale}: pop presented");
        assert!(rect_all_finite(rect_of(&rt, "pop-fwd")), "scale={scale}: fwd presented");

        let a = core.tree.nodes[pop_i].above.as_ref().unwrap();
        let p = core.scene.presented(core.tree.nodes[pop_i].id).unwrap();
        let (mut pinh, mut pcold) = (Inh::default(), InhCold::default());
        let (_, k, _) = core.anchored_inh(pop_i, target_i, a, &p, &mut pinh, &mut pcold);
        assert_eq!(k, MAX_ZOOM);
        assert_finite_inh(&pinh, &pcold, "overflow anchored_inh");

        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(inherited_zoom(&core.tree.nodes, pop_i, &|_: &Node| bad), 1.0);
        }
    }

    // `.scale(0.0)` remains 0.0 inside `inherited_zoom` and clamps to `MIN_ZOOM` at call sites.
    let mut rt_zero = Runtime::new(0.0_f32, view, (800.0, 600.0), Env::new(true, 1.0));
    rt_zero.frame(0.0);
    let (pop_i, target_i) = (node_idx(&rt_zero, "pop"), node_idx(&rt_zero, "target"));
    let core = rt_zero.core();
    assert_eq!(inherited_zoom(&core.tree.nodes, pop_i, &|m: &Node| m.static_scale), 0.0);
    let a = core.tree.nodes[pop_i].above.as_ref().unwrap();
    let p = core.scene.presented(core.tree.nodes[pop_i].id).unwrap();
    let (mut pinh, mut pcold) = (Inh::default(), InhCold::default());
    let (_, k, _) = core.anchored_inh(pop_i, target_i, a, &p, &mut pinh, &mut pcold);
    assert_eq!(k, MIN_ZOOM);
    assert_finite_inh(&pinh, &pcold, "zero-scale anchored_inh");
    assert!(rect_all_finite(rect_of(&rt_zero, "pop")));
}

#[test]
fn non_finite_anchor_gaps_sanitize_to_zero_across_layout_fit_and_paint() {
    fn view(cfg: &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        let (zoom, gap) = *cfg;
        let page = col()
            .key("page")
            .size(800.0, 600.0)
            .scale(zoom)
            .origin(0.0, 0.0)
            .child(el().key("target").absolute(100.0, 100.0).size(80.0, 20.0));
        let pop_fwd = el().key("pop-fwd").size(120.0, 60.0).anchored("target", Side::Bottom, Align::Start, gap);
        let pop = el().key("pop").size(120.0, 60.0).anchored("target", Side::Bottom, Align::Start, gap);
        let fitted = col().key("fitted").w(100.0).h(800.0).anchored_fit("target", Side::Bottom, Align::Start, gap);
        col().size(800.0, 600.0).child(pop_fwd).child(page).child(pop).child(fitted)
    }

    assert_eq!(sanitize_gap(5.0), 5.0);
    assert_eq!(sanitize_gap(-3.0), -3.0);
    let win = [0.0, 0.0, 800.0, 600.0];
    for zoom in [1.0_f32, 1.6_f32] {
        let mut rt0 = Runtime::new((zoom, 0.0), view, (800.0, 600.0), Env::new(true, 1.0));
        rt0.frame(0.0);
        let (pop0, target0) = (node_idx(&rt0, "pop"), node_idx(&rt0, "target"));
        let a0 = rt0.core().tree.nodes[pop0].above.as_ref().unwrap().clone();
        let p0 = rt0.core().scene.presented(rt0.core().tree.nodes[pop0].id).unwrap();
        let (mut inh0, mut cold0) = (Inh::default(), InhCold::default());
        rt0.core().anchored_inh_at(pop0, &a0, [100.0, 100.0, 180.0, 120.0], zoom, win, ScaleMotion::Still, &p0, &mut inh0, &mut cold0);
        let want_place = resolved_placement(
            &rt0.core().tree.nodes, rt0.core().geom(), &rt0.core().scroll.scrolls, &rt0.core().commit.virtuals,
            pop0, Some(target0), None, &a0, (120.0, 60.0), (800.0, 600.0), win,
        );
        let want_fit = fit::fit_bound(&a0, [100.0, 100.0, 180.0, 120.0], 800.0, win);

        for bad_gap in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(sanitize_gap(bad_gap), 0.0);
            let mut rt_bad = Runtime::new((zoom, bad_gap), view, (800.0, 600.0), Env::new(true, 1.0));
            rt_bad.frame(0.0);
            for key in ["pop", "pop-fwd", "fitted"] {
                let (i0, ib) = (node_idx(&rt0, key), node_idx(&rt_bad, key));
                assert_eq!(rt_bad.node_target(ib), rt0.node_target(i0), "zoom={zoom} gap={bad_gap} key={key}");
                let r = rect_of(&rt_bad, key);
                assert!(rect_all_finite(r), "zoom={zoom} gap={bad_gap} key={key} rect={r:?}");
                assert_eq!(r, rect_of(&rt0, key), "zoom={zoom} gap={bad_gap} key={key}");
            }
            let (pop_b, target_b) = (node_idx(&rt_bad, "pop"), node_idx(&rt_bad, "target"));
            let ab = rt_bad.core().tree.nodes[pop_b].above.as_ref().unwrap();
            assert_eq!(zoomed_gap(ab, zoom).gap, 0.0);
            assert_eq!(fit::fit_bound(ab, [100.0, 100.0, 180.0, 120.0], 800.0, win), want_fit);
            assert_eq!(
                resolved_placement(
                    &rt_bad.core().tree.nodes, rt_bad.core().geom(), &rt_bad.core().scroll.scrolls, &rt_bad.core().commit.virtuals,
                    pop_b, Some(target_b), None, ab, (120.0, 60.0), (800.0, 600.0), win,
                ),
                want_place,
            );
            let pb = rt_bad.core().scene.presented(rt_bad.core().tree.nodes[pop_b].id).unwrap();
            let (mut inh_b, mut cold_b) = (Inh::default(), InhCold::default());
            rt_bad.core().anchored_inh_at(pop_b, ab, [100.0, 100.0, 180.0, 120.0], zoom, win, ScaleMotion::Still, &pb, &mut inh_b, &mut cold_b);
            assert_eq!((inh_b.dx, inh_b.dy, inh_b.rigid), (inh0.dx, inh0.dy, inh0.rigid));
        }
        assert_eq!(zoomed_gap(&Anchor { key: String::new(), gap: f32::MAX, ..a0 }, 2.0).gap, 0.0);
    }
    let a = Anchor {
        key: String::new(), rect: None, side: Side::Bottom, align: Align::Start, gap: 4.0,
        margin: Anchor::DEFAULT_MARGIN, fit: true, unscaled: false, round: false, backdrop: false,
        flip: true, flip_align: true, shift: true,
    };
    assert_eq!(fit::fit_bound(&a, [f32::NAN, 0.0, 10.0, 10.0], 50.0, win), None);
    assert_eq!(fit::fit_bound(&a, [0.0, 0.0, 10.0, 10.0], f32::NAN, win), None);
    assert_eq!(fit::cross_fit_bound(&a, 50.0, [0.0, 0.0, f32::INFINITY, 100.0]), None);
    assert_eq!(fit::cross_fit_bound(&a, f32::NAN, win), None);
}

#[test]
fn negative_and_non_finite_viewports_with_backdrop_boundary_never_panic() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let scrim_fwd = el().key("scrim-fwd").size(200.0, 200.0).anchored_backdrop("target").anchored_in("bound");
        let scrim = el().key("scrim").size(200.0, 200.0).anchored_backdrop("target").anchored_in("bound");
        col()
            .size(400.0, 300.0)
            .child(scrim_fwd)
            .child(el().key("bound").absolute(20.0, 20.0).size(120.0, 80.0))
            .child(el().key("target").absolute(40.0, 40.0).size(20.0, 20.0))
            .child(scrim)
    }

    assert_eq!(intersect_bounds([10.0, 10.0, 50.0, 50.0], [0.0, 0.0, -10.0, -20.0]), [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(intersect_bounds([f32::NAN, 0.0, 10.0, 10.0], [10.0, 20.0, 100.0, 80.0]), [10.0, 20.0, 100.0, 80.0]);
    assert!(intersect_bounds([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, f32::NAN, 100.0])[2].is_nan());
    assert_eq!(intersect_bounds([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, f32::INFINITY, 100.0]), [0.0, 0.0, f32::INFINITY, 100.0]);

    let mut rt_ok = Runtime::new((), view, (400.0, 300.0), Env::new(true, 1.0));
    rt_ok.frame(0.0);
    let (ok_scrim, ok_target, ok_bound) = (node_idx(&rt_ok, "scrim"), node_idx(&rt_ok, "target"), node_idx(&rt_ok, "bound"));
    let ok_a = rt_ok.core().tree.nodes[ok_scrim].above.as_ref().unwrap();

    for (vp, expected_win) in [
        ((-100.0, 200.0), [0.0, 0.0, 0.0, 200.0]),
        ((200.0, -50.0), [0.0, 0.0, 200.0, 0.0]),
        ((-10.0, -20.0), [0.0, 0.0, 0.0, 0.0]),
        ((f32::NAN, 100.0), [0.0, 0.0, 0.0, 100.0]),
        ((100.0, f32::NAN), [0.0, 0.0, 100.0, 0.0]),
        ((f32::INFINITY, 100.0), [0.0, 0.0, 0.0, 100.0]),
        ((100.0, f32::NEG_INFINITY), [0.0, 0.0, 100.0, 0.0]),
    ] {
        assert_eq!(clean_viewport_bounds(vp), expected_win);
        assert_eq!(
            resolved_placement(
                &rt_ok.core().tree.nodes, rt_ok.core().geom(), &rt_ok.core().scroll.scrolls, &rt_ok.core().commit.virtuals,
                ok_scrim, Some(ok_target), Some(ok_bound), ok_a, (200.0, 200.0), vp, [0.0; 4],
            ),
            Some((Side::Bottom, Align::Start)),
        );
        let mut rt = Runtime::new((), view, vp, Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(rt.core().anchor_window_bounds(true), expected_win);
        for key in ["scrim", "scrim-fwd"] {
            let idx = node_idx(&rt, key);
            assert!(rect_all_finite(rt.node_target(idx)), "vp={vp:?} key={key} target");
            let drawn_b = rt.core().anchored_bounds_drawn(idx, true);
            let scaled_b = rt.core().anchored_bounds_drawn_scaled(idx, true, [0.0; 4], 2.0);
            assert!(rect_all_finite(drawn_b), "vp={vp:?} key={key} drawn_b={drawn_b:?}");
            assert!(rect_all_finite(scaled_b), "vp={vp:?} key={key} scaled_b={scaled_b:?}");
            assert!(rt.presented(key).is_none_or(|(r, _)| rect_all_finite(r)), "vp={vp:?} key={key}");
        }
    }
}

#[test]
fn scaled_paint_helpers_handle_non_positive_and_overflowing_scale_ratios() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(800.0, 600.0)
            .child(el().key("bound").absolute(20.0, 20.0).size(400.0, 300.0))
            .child(el().key("target").absolute(100.0, 100.0).size(80.0, 20.0))
            .child(el().key("pop").size(120.0, 60.0).anchored("target", Side::Bottom, Align::Start, 5.0).anchored_in("bound"))
            .child(el().key("rect-pop").size(80.0, 40.0).anchored_rect([100.0, 100.0, 80.0, 20.0], Side::Bottom, Align::Start, 4.0).anchored_in("bound"))
    }

    assert_eq!(sanitize_zoom(0.0), MIN_ZOOM);
    assert_eq!(sanitize_zoom(-1.0), MIN_ZOOM);
    assert_eq!(sanitize_zoom(1e12), MAX_ZOOM);
    assert_eq!(sanitize_zoom(f32::NAN), 1.0);
    assert_eq!(sanitize_zoom(f32::INFINITY), 1.0);
    assert_eq!(sanitize_zoom(f32::NEG_INFINITY), 1.0);

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (pop_i, rect_i, target_i, bound_i) = (
        node_idx(&rt, "pop"),
        node_idx(&rt, "rect-pop"),
        node_idx(&rt, "target"),
        node_idx(&rt, "bound"),
    );
    let pop_p = rt.core().scene.presented(rt.core().tree.nodes[pop_i].id).unwrap();
    let rect_p = rt.core().scene.presented(rt.core().tree.nodes[rect_i].id).unwrap();
    let inset_win = rt.core().anchor_window_bounds(false);

    {
        let core = rt.core();
        let pop_a = core.tree.nodes[pop_i].above.as_ref().unwrap();
        let rect_a = core.tree.nodes[rect_i].above.as_ref().unwrap();
        let (mut base_inh, mut base_cold) = (Inh::default(), InhCold::default());
        let base_k = core.anchored_inh_scaled(pop_i, target_i, pop_a, &pop_p, 1.0, &mut base_inh, &mut base_cold);
        let base_b = core.anchored_bounds_drawn_scaled(pop_i, false, inset_win, 1.0);
        let base_bb = core.anchored_bounds_drawn_scaled(pop_i, true, inset_win, 1.0);

        for bad_sr in [0.0, -0.0, -2.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let (mut pinh, mut pcold) = (Inh::default(), InhCold::default());
            assert_eq!(core.anchored_inh_rect_scaled(rect_i, rect_a, [100.0, 100.0, 180.0, 120.0], &rect_p, bad_sr, &mut pinh, &mut pcold), None);
            let k = core.anchored_inh_scaled(pop_i, target_i, pop_a, &pop_p, bad_sr, &mut pinh, &mut pcold);
            assert_eq!(k, base_k);
            assert_eq!((pinh.dx, pinh.dy, pinh.rigid), (base_inh.dx, base_inh.dy, base_inh.rigid));
            assert_eq!(core.anchored_bounds_drawn_scaled(pop_i, false, inset_win, bad_sr), base_b);
            assert_eq!(core.anchored_bounds_drawn_scaled(pop_i, true, inset_win, bad_sr), base_bb);
        }

        let (mut pinh, mut pcold) = (Inh::default(), InhCold::default());
        assert_eq!(core.anchored_inh_rect_scaled(rect_i, rect_a, [100.0, 100.0, 180.0, 120.0], &rect_p, f32::MAX, &mut pinh, &mut pcold), None);
        assert_eq!(core.anchored_inh_rect_scaled(rect_i, rect_a, [0.0; 4], &rect_p, f32::MAX, &mut pinh, &mut pcold), None);
        assert_eq!(core.anchored_inh_rect_scaled(rect_i, rect_a, [100.0, 100.0, 180.0, 120.0], &rect_p, 1e10, &mut pinh, &mut pcold), Some(MAX_ZOOM));
        assert_finite_inh(&pinh, &pcold, "rect_scaled 1e10");

        let mut huge_p = pop_p;
        huge_p.rect.w = f32::MAX;
        huge_p.rect.h = f32::NAN;
        core.anchored_inh_at(pop_i, pop_a, [f32::NAN; 4], f32::INFINITY, [f32::INFINITY; 4], ScaleMotion::Still, &huge_p, &mut pinh, &mut pcold);
        assert_finite_inh(&pinh, &pcold, "anchored_inh_at non-finite inputs");
    }

    // Exercise the undrawn fallback path (`drawn == [0.0; 4]`) under an overflowing `scale_ratio`.
    rt.core_mut().paint.drawn[target_i] = [0.0; 4];
    rt.core_mut().paint.drawn[bound_i] = [0.0; 4];
    let core = rt.core();
    let pop_a = core.tree.nodes[pop_i].above.as_ref().unwrap();
    let (mut pinh, mut pcold) = (Inh::default(), InhCold::default());
    let k = core.anchored_inh_scaled(pop_i, target_i, pop_a, &pop_p, f32::MAX, &mut pinh, &mut pcold);
    assert_eq!(k, MAX_ZOOM);
    assert_finite_inh(&pinh, &pcold, "anchored_inh_scaled f32::MAX fallback");
}

#[test]
fn compensating_ancestor_scales_accumulate_in_f64_before_clamping() {
    fn view((outer, inner): &(f32, f32), _: &mut Cx<(f32, f32)>) -> El {
        let inner_el = col()
            .key("inner")
            .size(200.0, 200.0)
            .scale(*inner)
            .origin(0.0, 0.0)
            .child(el().key("target").absolute(10.0, 10.0).size(40.0, 20.0));
        let outer_el = col().key("outer").size(400.0, 300.0).scale(*outer).origin(0.0, 0.0).child(inner_el);
        let pop = el().key("pop").size(60.0, 20.0).anchored("target", Side::Bottom, Align::Start, 4.0);
        col().size(400.0, 300.0).child(outer_el).child(pop)
    }

    for (outer, inner, expected) in [
        (1e-8_f32, 1e8_f32, 1.0_f32),
        (1e8_f32, 1e-8_f32, 1.0_f32),
        (1e-4_f32, 1e-4_f32, MIN_ZOOM),
        (1e25_f32, 1e25_f32, MAX_ZOOM),
    ] {
        let mut rt = Runtime::new((outer, inner), view, (400.0, 300.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let pop_i = node_idx(&rt, "pop");
        let k = inherited_zoom(&rt.core().tree.nodes, pop_i, &|m: &Node| m.static_scale);
        assert_eq!(k, expected, "outer={outer} inner={inner}");
    }

    let mut rt = Runtime::new((1.0_f32, 1.0_f32), view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let pop_i = node_idx(&rt, "pop");
    let nodes = &rt.core().tree.nodes;
    assert_eq!(inherited_zoom(nodes, pop_i, &|_: &Node| -2.0), 1.0);
    assert_eq!(
        inherited_zoom(nodes, pop_i, &|m: &Node| match m.key.as_deref() {
            Some("inner") => 1e38_f32,
            Some("outer") => 0.0_f32,
            _ => 1.0,
        }),
        0.0,
    );
}

#[test]
fn clear_and_store_resolved_anchor_reject_non_finite_dimensions_and_overflow() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pop_inline = el()
            .key("pop-inline")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, 2e38, 20.0], Side::Right, Align::Start, 2e38);
        let pop_deferred = el()
            .key("pop-deferred")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, 2e38, 20.0], Side::Right, Align::Start, 2e38)
            .anchored_in("late-bound");
        let late_bound = el().key("late-bound").absolute(20.0, 20.0).size(200.0, 100.0);
        col().size(800.0, 600.0).child(pop_inline).child(pop_deferred).child(late_bound)
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for key in ["pop-inline", "pop-deferred"] {
        let idx = node_idx(&rt, key);
        let n = &rt.tree.nodes[idx];
        let nl = rt.node_local(idx);
        assert_eq!((nl.x, nl.y, nl.w, nl.h), (0.0, 0.0, 10.0, 10.0), "{key}");
        assert_eq!(rt.node_target(idx), [0.0; 4], "{key}");
        assert!(n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor).is_none(), "{key}");
    }

    let idx = node_idx(&rt, "pop-inline");
    let c = rt.core_mut();
    let taffy = &c.commit.layout;
    let (nodes, ov, origins) = (&mut c.tree.nodes, &mut c.tree.local_overrides, &mut c.tree.root_origins);
    let n = &mut nodes[idx];
    let orig = &mut origins[idx];
    let read_l = |n: &Node, ov: &crate::runtime::HashMap<NodeId, MRect>| crate::runtime::types::NodeGeom::with_overrides(taffy, ov).local_with_parent(n, None);
    let read_t = |n: &Node, ov: &crate::runtime::HashMap<NodeId, MRect>, o: [f32; 2]| crate::runtime::types::NodeGeom::with_overrides(taffy, ov).target_of(n, o);
    crate::runtime::types::set_local_override(ov, n, MRect::new(12.0, 34.0, f32::NAN, f32::INFINITY));
    *orig = [1.0, 2.0];
    n.cold_mut().rare_mut().resolved_anchor = Some((Side::Bottom, Align::Start));
    layout::clear_resolved_anchor(n, taffy, ov, orig);
    let r = read_l(n, ov);
    assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 0.0, 0.0));
    assert_eq!(read_t(n, ov, *orig), [0.0; 4]);
    assert!(n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor).is_none());

    crate::runtime::types::set_local_override(ov, n, MRect::new(5.0, 6.0, 120.0, 60.0));
    layout::clear_resolved_anchor(n, taffy, ov, orig);
    let r = read_l(n, ov);
    assert_eq!((r.x, r.y, r.w, r.h), (0.0, 0.0, 120.0, 60.0));
    assert_eq!(read_t(n, ov, *orig), [0.0; 4]);

    for (pos, parent, size) in [
        ((2e38_f32, 10.0), (0.0, 0.0), (2e38, 60.0)),
        ((10.0, 2e38), (0.0, 0.0), (60.0, 2e38)),
        ((2e38, 10.0), (-2e38, 0.0), (10.0, 10.0)),
        ((10.0, 2e38), (0.0, -2e38), (10.0, 10.0)),
    ] {
        n.cold_mut().rare_mut().resolved_anchor = Some((Side::Right, Align::Start));
        assert!(!layout::store_resolved_anchor(n, taffy, ov, orig, pos, parent, size, (Side::Right, Align::Start)));
        let r = read_l(n, ov);
        assert_eq!((r.x, r.y), (0.0, 0.0));
        assert_eq!(read_t(n, ov, *orig), [0.0; 4]);
        assert!(n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor).is_none());
    }

    assert!(layout::store_resolved_anchor(n, taffy, ov, orig, (30.0, 40.0), (10.0, 15.0), (120.0, 60.0), (Side::Bottom, Align::End)));
    let r = read_l(n, ov);
    assert_eq!((r.x, r.y), (20.0, 25.0));
    assert_eq!(read_t(n, ov, *orig), [30.0, 40.0, 150.0, 100.0]);
    assert_eq!(
        n.cold.get().and_then(|c| c.rare.get()).and_then(|r| r.resolved_anchor),
        Some((Side::Bottom, Align::End)),
    );
}

#[test]
fn chained_anchored_target_sanitizes_gap_and_backdrop_viewport() {
    fn view(gap: &f32, _: &mut Cx<f32>) -> El {
        let root_a = el().key("root-a").absolute(100.0, 100.0).size(80.0, 20.0);
        let mid = col()
            .key("mid")
            .size(60.0, 30.0)
            .child(el().key("inner-a").size(20.0, 10.0))
            .anchored("root-a", Side::Bottom, Align::Start, *gap);
        let scrim = col()
            .key("scrim")
            .size(60.0, 30.0)
            .child(el().key("scrim-a").size(20.0, 10.0))
            .anchored_backdrop("root-a");
        col().size(800.0, 600.0).child(root_a).child(mid).child(scrim)
    }

    let win = [0.0, 0.0, 800.0, 600.0];
    let mut rt0 = Runtime::new(0.0_f32, view, (800.0, 600.0), Env::new(true, 1.0));
    rt0.frame(0.0);
    let inner0 = node_idx(&rt0, "inner-a");
    let c0 = rt0.core();
    let want = sticky::anchored_target(&c0.tree.nodes, c0.geom(), &c0.scroll.scrolls, &c0.commit.virtuals, inner0, (800.0, 600.0), win);

    for bad_gap in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let mut rt_bad = Runtime::new(bad_gap, view, (800.0, 600.0), Env::new(true, 1.0));
        rt_bad.frame(0.0);
        let inner_b = node_idx(&rt_bad, "inner-a");
        let cb = rt_bad.core();
        let got = sticky::anchored_target(&cb.tree.nodes, cb.geom(), &cb.scroll.scrolls, &cb.commit.virtuals, inner_b, (800.0, 600.0), win);
        assert_eq!(got, want, "bad_gap={bad_gap}");
    }

    let scrim_i = node_idx(&rt0, "scrim-a");
    for bad_vp in [(-100.0, f32::NAN), (f32::INFINITY, -50.0), (f32::NEG_INFINITY, f32::NAN)] {
        let got = sticky::anchored_target(&c0.tree.nodes, c0.geom(), &c0.scroll.scrolls, &c0.commit.virtuals, scrim_i, bad_vp, [0.0; 4]);
        assert!(rect_all_finite(got), "bad_vp={bad_vp:?} got={got:?}");
    }
}

#[test]
fn far_side_anchor_overflow_suppresses_while_exact_max_and_start_clamp_stay_placed() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let pop_bottom = el()
            .key("pop-bottom")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, 20.0, 2e38], Side::Bottom, Align::Start, 2e38);
        let pop_bottom_round = el()
            .key("pop-bottom-round")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, 20.0, 2e38], Side::Bottom, Align::Start, 2e38)
            .anchored_round();
        let pop_top_neg_gap = el()
            .key("pop-top-neg-gap")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 2e38, 20.0, 10.0], Side::Top, Align::Start, -2e38);
        let pop_left_neg_gap = el()
            .key("pop-left-neg-gap")
            .size(10.0, 10.0)
            .anchored_rect([2e38, 0.0, 10.0, 20.0], Side::Left, Align::Start, -2e38);
        let pop_flip_neg_gap = el()
            .key("pop-flip-neg-gap")
            .size(10.0, 10.0)
            .anchored_rect([2e38, 0.0, 1e38, 20.0], Side::Right, Align::Start, -2e38);
        let pop_slight_over = el()
            .key("pop-slight-over")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, f32::MAX, 20.0], Side::Right, Align::Start, 1e32);
        let pop_left_clamp = el()
            .key("pop-left-clamp")
            .size(10.0, 10.0)
            .anchored_rect([-2e38, 0.0, 10.0, 20.0], Side::Left, Align::Start, 2.5e38);
        let pop_exact_max = el()
            .key("pop-exact-max")
            .size(10.0, 10.0)
            .anchored_rect([0.0, 0.0, f32::MAX, 20.0], Side::Right, Align::Start, 0.0);
        let zoom_host = col()
            .size(100.0, 100.0)
            .scale(0.5)
            .origin(0.0, 0.0)
            .child(el().key("zoom-target").absolute(0.0, 0.0).size(40.0, 20.0));
        let pop_zoomed_over = el()
            .key("pop-zoomed-over")
            .size(10.0, 10.0)
            .anchored("zoom-target", Side::Right, Align::Start, 4.0);
        col().size(800.0, 600.0).children([
            pop_bottom,
            pop_bottom_round,
            pop_top_neg_gap,
            pop_left_neg_gap,
            pop_flip_neg_gap,
            pop_slight_over,
            pop_left_clamp,
            pop_exact_max,
            zoom_host,
            pop_zoomed_over,
        ])
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let win = [0.0, 0.0, 800.0, 600.0];
    let c = rt.core();

    for key in [
        "pop-bottom",
        "pop-bottom-round",
        "pop-top-neg-gap",
        "pop-left-neg-gap",
        "pop-flip-neg-gap",
        "pop-slight-over",
    ] {
        let idx = node_idx(&rt, key);
        let n = &c.tree.nodes[idx];
        let nl = c.node_local(idx);
        assert_eq!((nl.x, nl.y, nl.w, nl.h), (0.0, 0.0, 10.0, 10.0), "{key}");
        assert_eq!(c.node_target(idx), [0.0; 4], "{key}");
        assert_eq!(n.cold.get().and_then(|cold| cold.rare.get()).and_then(|r| r.resolved_anchor), None, "{key}");
        let a = n.above.as_ref().unwrap();
        assert_eq!(
            resolved_placement(
                &c.tree.nodes,
                c.geom(),
                &c.scroll.scrolls,
                &c.commit.virtuals,
                idx,
                None,
                None,
                a,
                (10.0, 10.0),
                (800.0, 600.0),
                win,
            ),
            None,
            "{key}"
        );
    }

    let left_i = node_idx(&rt, "pop-left-clamp");
    let left_n = &c.tree.nodes[left_i];
    assert_eq!(c.node_target(left_i), [8.0, 8.0, 18.0, 18.0]);
    assert_eq!(
        left_n.cold.get().and_then(|cold| cold.rare.get()).and_then(|r| r.resolved_anchor),
        Some((Side::Left, Align::Start)),
    );

    let max_i = node_idx(&rt, "pop-exact-max");
    let max_n = &c.tree.nodes[max_i];
    assert_eq!(c.node_target(max_i), [f32::MAX, 8.0, f32::MAX, 18.0]);
    assert_eq!(
        max_n.cold.get().and_then(|cold| cold.rare.get()).and_then(|r| r.resolved_anchor),
        Some((Side::Right, Align::Start)),
    );

    let (zt_i, zp_i) = (node_idx(&rt, "zoom-target"), node_idx(&rt, "pop-zoomed-over"));
    let mut nodes = c.tree.nodes.clone();
    let mut ov = c.tree.local_overrides.clone();
    let mut origins = c.tree.root_origins.clone();
    origins[zt_i] = [0.0, 0.0];
    crate::runtime::types::set_local_override(&mut ov, &mut nodes[zt_i], MRect::new(0.0, 0.0, 2e38, 20.0));
    let g = crate::runtime::types::NodeGeom::with_overrides(&c.commit.layout, &ov).with_origins(&origins);
    let za = Anchor { gap: 2e38, ..nodes[zp_i].above.as_ref().unwrap().clone() };
    assert_eq!(resolved_placement(&nodes, g, &c.scroll.scrolls, &c.commit.virtuals, zp_i, Some(zt_i), None, &za, (10.0, 10.0), (800.0, 600.0), win), None);
}
