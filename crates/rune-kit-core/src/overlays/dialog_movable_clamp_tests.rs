use rune::{Cx, El, Env, Runtime, col, el};

use super::*;

fn elem<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn assert_near(actual: f32, expected: f32, msg: &str) {
    assert!(
        (actual - expected).abs() < 0.5,
        "{msg}: expected {expected}, got {actual}"
    );
}

fn assert_rect_within(rect: [f32; 4], vw: f32, vh: f32, margin: f32, label: &str) {
    assert!(
        rect[0] >= margin - 0.5,
        "{label} left {} < margin {margin} (rect={rect:?}, viewport=({vw}, {vh}))",
        rect[0]
    );
    assert!(
        rect[1] >= margin - 0.5,
        "{label} top {} < margin {margin} (rect={rect:?}, viewport=({vw}, {vh}))",
        rect[1]
    );
    assert!(
        rect[0] + rect[2] <= vw - margin + 0.5,
        "{label} right {} > {} (rect={rect:?}, viewport=({vw}, {vh}))",
        rect[0] + rect[2],
        vw - margin
    );
    assert!(
        rect[1] + rect[3] <= vh - margin + 0.5,
        "{label} bottom {} > {} (rect={rect:?}, viewport=({vw}, {vh}))",
        rect[1] + rect[3],
        vh - margin
    );
}

#[test]
fn move_bounds_clamps_all_edges_sanitizes_non_finite_and_handles_tight_viewports() {
    let bounds = move_bounds([0.0, 0.0, 600.0, 400.0], [180.0, 120.0, 240.0, 160.0], 16.0)
        .expect("finite rects produce bounds");
    assert_eq!(
        bounds,
        MoveBounds { min_x: -164.0, max_x: 164.0, min_y: -104.0, max_y: 104.0 }
    );
    assert_eq!(bounds.clamp([5000.0, -5000.0]), [164.0, -104.0]);
    assert_eq!(bounds.clamp([-5000.0, 5000.0]), [-164.0, 104.0]);
    assert_eq!(bounds.clamp([24.0, -18.0]), [24.0, -18.0]);
    assert_eq!(bounds.clamp([f32::NAN, f32::INFINITY]), [0.0, 0.0]);
    assert_eq!(bounds.clamp([f32::NEG_INFINITY, f32::NAN]), [0.0, 0.0]);

    // Non-zero layer origin and custom margin.
    let offset_layer = move_bounds([40.0, 20.0, 600.0, 400.0], [220.0, 140.0, 240.0, 160.0], 8.0)
        .expect("offset layer bounds");
    assert_eq!(
        offset_layer,
        MoveBounds { min_x: -172.0, max_x: 172.0, min_y: -112.0, max_y: 112.0 }
    );

    // Zero layer margin allows flush placement against viewport edges.
    let zero_margin = move_bounds([0.0, 0.0, 600.0, 400.0], [180.0, 120.0, 240.0, 160.0], 0.0)
        .expect("zero margin bounds");
    assert_eq!(
        zero_margin,
        MoveBounds { min_x: -180.0, max_x: 180.0, min_y: -120.0, max_y: 120.0 }
    );

    // Panel already filling the usable viewport pins to 0.
    let full = move_bounds([0.0, 0.0, 600.0, 400.0], [16.0, 16.0, 568.0, 368.0], 16.0)
        .expect("full-viewport panel bounds");
    assert_eq!(full.clamp([200.0, -200.0]), [0.0, 0.0]);

    // Huge margin exceeding half the viewport pins cleanly to 0.
    let huge_margin = move_bounds([0.0, 0.0, 400.0, 320.0], [200.0, 160.0, 0.0, 0.0], 300.0)
        .expect("huge margin bounds");
    assert_eq!(huge_margin.clamp([100.0, -100.0]), [0.0, 0.0]);

    // Panel taller than viewport pins its top to the viewport top so the header stays visible.
    let tall = move_bounds([0.0, 0.0, 400.0, 100.0], [100.0, -40.0, 200.0, 180.0], 16.0)
        .expect("tall overflow bounds");
    assert_eq!(tall.clamp([0.0, -500.0]), [0.0, 40.0]);
    assert_eq!(tall.clamp([0.0, 500.0]), [0.0, 40.0]);

    // Non-finite layout rects fall back cleanly.
    assert_eq!(move_bounds([f32::NAN, 0.0, 600.0, 400.0], [0.0, 0.0, 200.0, 100.0], 16.0), None);
    assert_eq!(move_bounds([0.0, 0.0, 600.0, 400.0], [0.0, f32::INFINITY, 200.0, 100.0], 16.0), None);

    // Size-based helper matches measured centered bounds.
    let by_size = move_bounds_for_size([0.0, 0.0, 600.0, 400.0], [240.0, 160.0], 16.0)
        .expect("size bounds");
    assert_eq!(by_size, bounds);
}

#[test]
fn movable_fixed_dialog_clamps_extreme_drags_to_all_four_edges_and_tracks_return() {
    #[derive(Default)]
    struct FixedApp {
        open: bool,
        at: [f32; 2],
    }

    fn view(s: &FixedApp, _: &mut Cx<FixedApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("fix", "Inspector")
            .open(s.open)
            .modal(false)
            .width(240.0)
            .height(160.0)
            .movable(s.at, |s: &mut FixedApp, at| s.at = at)
            .on_close(|s: &mut FixedApp| s.open = false)
            .child(el().w_full().h(60.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        FixedApp { open: true, at: [0.0, 0.0] },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let [hx, hy, _, hh] = elem(&rt, "header").rect;
    let (gx, gy) = (hx + 24.0, hy + hh * 0.5);

    rt.pointer_down(gx, gy);
    rt.frame(0.016);

    // Drag far past every edge and corner: offset clamps to [-164..164, -104..104].
    let cases = [
        ("right edge", 2000.0_f32, 0.0_f32, [164.0, 0.0]),
        ("left edge", -2000.0, 0.0, [-164.0, 0.0]),
        ("top edge", 0.0, -2000.0, [0.0, -104.0]),
        ("bottom edge", 0.0, 2000.0, [0.0, 104.0]),
        ("bottom-right corner", 2000.0, 2000.0, [164.0, 104.0]),
        ("top-left corner", -2000.0, -2000.0, [-164.0, -104.0]),
    ];
    let mut t = 0.032;
    for (label, dx, dy, expected) in cases {
        rt.pointer_move(gx + dx, gy + dy);
        rt.frame(t);
        t += 0.016;
        assert_eq!(rt.state.at, expected, "{label} clamped offset");
        let (panel, _) = rt.presented("fix-dialog").expect("fixed dialog panel");
        assert_rect_within(panel, 600.0, 400.0, 16.0, label);
        assert_rect_within(elem(&rt, "header").rect, 600.0, 400.0, 16.0, label);
        assert_rect_within(elem(&rt, "close").rect, 600.0, 400.0, 16.0, label);
    }

    // Dragging back inside bounds stays anchored to press origin with zero slippage.
    rt.pointer_move(gx + 40.0, gy - 30.0);
    rt.frame(t);
    t += 0.016;
    assert_eq!(rt.state.at, [40.0, -30.0], "return drag tracks press origin cleanly");

    // Park at extreme bottom-right corner, release, and verify close button still works.
    rt.pointer_move(gx + 2000.0, gy + 2000.0);
    rt.frame(t);
    t += 0.016;
    rt.pointer_up(gx + 2000.0, gy + 2000.0);
    rt.frame(t);
    t += 0.016;
    assert_eq!(rt.state.at, [164.0, 104.0]);

    let (cx, cy) = rt.find("close").expect("reachable close button at corner");
    assert!(cx > 0.0 && cx < 600.0 && cy > 0.0 && cy < 400.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(t);
    assert!(!rt.state.open, "close button remains clickable after extreme corner drag");
}

#[test]
fn movable_fit_dialog_clamps_using_measured_height_and_custom_layer_margin() {
    struct FitApp {
        open: bool,
        at: [f32; 2],
        body_h: f32,
        margin: f32,
    }

    fn view(s: &FitApp, _: &mut Cx<FitApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("fit", "Confirm")
            .open(s.open)
            .modal(false)
            .width(220.0)
            .fit()
            .layer_margin(s.margin)
            .movable(s.at, |s: &mut FitApp, at| s.at = at)
            .on_close(|s: &mut FitApp| s.open = false)
            .child(col().w_full().h(s.body_h))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        FitApp { open: true, at: [0.0, 0.0], body_h: 60.0, margin: 12.0 },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let (base_panel, _) = rt.presented("fit-dialog").expect("initial fit panel");
    let ph = base_panel[3];
    assert!(ph > 60.0 && ph < 200.0, "fit panel measured to content height: {ph}");
    let expected_max_x = (600.0 - 220.0) * 0.5 - 12.0;
    let expected_max_y = (400.0 - ph) * 0.5 - 12.0;

    let [hx, hy, _, hh] = elem(&rt, "header").rect;
    let (gx, gy) = (hx + 24.0, hy + hh * 0.5);
    rt.pointer_down(gx, gy);
    rt.frame(0.016);

    // Extreme top-left drag clamps to custom 12 pt margin using measured fit height.
    rt.pointer_move(gx - 2000.0, gy - 2000.0);
    rt.frame(0.032);
    assert_near(rt.state.at[0], -expected_max_x, "fit left clamp");
    assert_near(rt.state.at[1], -expected_max_y, "fit top clamp");
    let (tl_panel, _) = rt.presented("fit-dialog").expect("top-left fit panel");
    assert_near(tl_panel[0], 12.0, "fit panel flush to left margin");
    assert_near(tl_panel[1], 12.0, "fit panel flush to top margin");

    // Extreme bottom-right drag clamps bottom flush to 400 - 12 using measured fit height.
    rt.pointer_move(gx + 2000.0, gy + 2000.0);
    rt.frame(0.048);
    assert_near(rt.state.at[0], expected_max_x, "fit right clamp");
    assert_near(rt.state.at[1], expected_max_y, "fit bottom clamp");
    let (br_panel, _) = rt.presented("fit-dialog").expect("bottom-right fit panel");
    assert_near(br_panel[0] + br_panel[2], 588.0, "fit panel flush to right margin");
    assert_near(br_panel[1] + br_panel[3], 388.0, "fit panel flush to bottom margin");
    assert_rect_within(elem(&rt, "header").rect, 600.0, 400.0, 12.0, "fit bottom-right header");
    assert_rect_within(elem(&rt, "close").rect, 600.0, 400.0, 12.0, "fit bottom-right close");
    rt.pointer_up(gx + 2000.0, gy + 2000.0);
    rt.frame(0.064);

    // Growing fit() content while parked at the bottom edge re-clamps inside the viewport.
    rt.update(|s, _| s.body_h = 160.0);
    rt.frame(0.080);
    rt.settle_all();
    rt.frame(0.0);
    let (grown_panel, _) = rt.presented("fit-dialog").expect("grown fit panel");
    assert!(grown_panel[3] > ph + 80.0, "fit panel grew with body content");
    assert_rect_within(grown_panel, 600.0, 400.0, 12.0, "grown fit panel");
    assert_rect_within(elem(&rt, "header").rect, 600.0, 400.0, 12.0, "grown fit header");
    assert_rect_within(elem(&rt, "close").rect, 600.0, 400.0, 12.0, "grown fit close");

    // Zero layer_margin allows dragging flush to viewport edges [0..600] x [0..400].
    rt.update(|s, _| {
        s.margin = 0.0;
        s.at = [0.0, 0.0];
    });
    rt.frame(0.096);
    rt.settle_all();
    rt.frame(0.0);
    let [hx0, hy0, _, hh0] = elem(&rt, "header").rect;
    let (gx0, gy0) = (hx0 + 24.0, hy0 + hh0 * 0.5);
    rt.pointer_down(gx0, gy0);
    rt.frame(0.112);
    rt.pointer_move(gx0 + 2000.0, gy0 - 2000.0);
    rt.frame(0.128);
    rt.pointer_up(gx0 + 2000.0, gy0 - 2000.0);
    rt.frame(0.144);
    let (flush_panel, _) = rt.presented("fit-dialog").expect("zero-margin fit panel");
    assert_near(flush_panel[0] + flush_panel[2], 600.0, "zero-margin flush right");
    assert_near(flush_panel[1], 0.0, "zero-margin flush top");
}

#[test]
fn movable_dialog_stays_reachable_across_viewport_resize_and_initial_oob_offset() {
    struct ResizeApp {
        open: bool,
        at: [f32; 2],
    }

    fn view(s: &ResizeApp, _: &mut Cx<ResizeApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("oob", "Inspector")
            .open(s.open)
            .modal(false)
            .width(240.0)
            .fit()
            .movable(s.at, |s: &mut ResizeApp, at| s.at = at)
            .on_close(|s: &mut ResizeApp| s.open = false)
            .child(col().w_full().h(70.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    // 1. Initial out-of-bounds offset settles inside viewport bounds on mount.
    let mut oob_rt = Runtime::new(
        ResizeApp { open: true, at: [4000.0, -4000.0] },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    oob_rt.frame(0.0);
    oob_rt.settle_all();
    oob_rt.frame(0.0);
    let (oob_panel, _) = oob_rt.presented("oob-dialog").expect("clamped initial oob panel");
    assert_rect_within(oob_panel, 600.0, 400.0, 16.0, "initial oob panel");
    assert_rect_within(elem(&oob_rt, "header").rect, 600.0, 400.0, 16.0, "initial oob header");
    assert_rect_within(elem(&oob_rt, "close").rect, 600.0, 400.0, 16.0, "initial oob close");

    // 2. Drag to bottom-right edge in a large viewport, then shrink the viewport.
    let mut rt = Runtime::new(
        ResizeApp { open: true, at: [0.0, 0.0] },
        view,
        (1000.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let [hx, hy, _, hh] = elem(&rt, "header").rect;
    let (gx, gy) = (hx + 24.0, hy + hh * 0.5);
    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    rt.pointer_move(gx + 2000.0, gy + 2000.0);
    rt.frame(0.032);
    rt.pointer_up(gx + 2000.0, gy + 2000.0);
    rt.frame(0.048);
    assert!(rt.state.at[0] > 300.0 && rt.state.at[1] > 200.0, "parked near large viewport edge: {:?}", rt.state.at);

    // Shrink viewport to 440x320: panel, header, and close stay inside the new bounds immediately.
    rt.set_viewport((440.0, 320.0), 1.0);
    rt.frame(0.064);
    let (shrunk_panel, _) = rt.presented("oob-dialog").expect("shrunk viewport panel");
    assert_rect_within(shrunk_panel, 440.0, 320.0, 16.0, "shrunk viewport panel");
    assert_rect_within(elem(&rt, "header").rect, 440.0, 320.0, 16.0, "shrunk viewport header");
    assert_rect_within(elem(&rt, "close").rect, 440.0, 320.0, 16.0, "shrunk viewport close");

    // Starting a drag after resize moves immediately from the clamped position (zero deadzone).
    let [shx, shy, _, shh] = elem(&rt, "header").rect;
    let (sgx, sgy) = (shx + 24.0, shy + shh * 0.5);
    rt.pointer_down(sgx, sgy);
    rt.frame(0.080);
    rt.pointer_move(sgx - 25.0, sgy - 15.0);
    rt.frame(0.096);
    rt.pointer_up(sgx - 25.0, sgy - 15.0);
    rt.frame(0.112);
    let (moved_panel, _) = rt.presented("oob-dialog").expect("post-resize dragged panel");
    assert_near(moved_panel[0], shrunk_panel[0] - 25.0, "post-resize drag moves immediately in x");
    assert_near(moved_panel[1], shrunk_panel[1] - 15.0, "post-resize drag moves immediately in y");

    // Shrink viewport smaller than the dialog's preferred width: header & close stay reachable.
    rt.set_viewport((200.0, 160.0), 1.0);
    rt.frame(0.128);
    let (tiny_panel, _) = rt.presented("oob-dialog").expect("tiny viewport panel");
    assert_rect_within(tiny_panel, 200.0, 160.0, 16.0, "tiny viewport panel");
    let (cx, cy) = rt.find("close").expect("close button in tiny viewport");
    assert!(cx > 0.0 && cx < 200.0 && cy > 0.0 && cy < 160.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.144);
    assert!(!rt.state.open, "close button remains clickable after extreme viewport shrink");
}

#[test]
fn movable_dialog_wider_than_viewport_pans_horizontally_to_reach_close_button() {
    // Pure bounds: centered 400 pt panel in a 200 pt viewport flips to
    // [layer_right - panel_right, layer_left - panel_left] = [-100.0, 100.0].
    let wide = move_bounds([0.0, 0.0, 200.0, 400.0], [-100.0, 100.0, 400.0, 200.0], 16.0)
        .expect("wide overflow bounds");
    assert_eq!(
        wide,
        MoveBounds { min_x: -100.0, max_x: 100.0, min_y: -84.0, max_y: 84.0 }
    );
    assert_eq!(wide.clamp([0.0, 0.0]), [0.0, 0.0]);
    assert_eq!(wide.clamp([-5000.0, 0.0]), [-100.0, 0.0]);
    assert_eq!(wide.clamp([5000.0, 0.0]), [100.0, 0.0]);
    assert_eq!(wide.clamp([-45.0, 0.0]), [-45.0, 0.0]);

    // Non-zero layer origin, asymmetric wide panel, and huge margin preserve viewport spanning.
    let offset_wide = move_bounds([50.0, 20.0, 200.0, 400.0], [-50.0, 120.0, 400.0, 200.0], 16.0)
        .expect("offset wide overflow bounds");
    assert_eq!((offset_wide.min_x, offset_wide.max_x), (-100.0, 100.0));

    let asym_wide = move_bounds([0.0, 0.0, 200.0, 400.0], [0.0, 100.0, 400.0, 200.0], 16.0)
        .expect("asymmetric wide overflow bounds");
    assert_eq!((asym_wide.min_x, asym_wide.max_x), (-200.0, 0.0));

    let huge_margin_wide =
        move_bounds([0.0, 0.0, 200.0, 400.0], [-100.0, 100.0, 400.0, 200.0], 300.0)
            .expect("wide panel ignores huge margin");
    assert_eq!((huge_margin_wide.min_x, huge_margin_wide.max_x), (-100.0, 100.0));

    // Panel narrower than the viewport but wider than the padded area stays centered at 0.
    let snug = move_bounds([0.0, 0.0, 200.0, 400.0], [5.0, 100.0, 190.0, 200.0], 16.0)
        .expect("snug panel bounds");
    assert_eq!((snug.min_x, snug.max_x), (0.0, 0.0));

    // End-to-end horizontal drag on a centered 400 pt panel in a 200 pt viewport.
    struct WideApp {
        open: bool,
        at: [f32; 2],
    }

    fn view(s: &WideApp, _: &mut Cx<WideApp>) -> El {
        let drags = active_drags();
        let layer_rect = rune::memo::layout("wide-layer");
        let panel_rect = rune::memo::layout("wide-dialog");
        let bounds = layer_rect
            .zip(panel_rect)
            .and_then(|(lr, pr)| move_bounds(lr, pr, DEFAULT_LAYER_MARGIN));
        let movable = Dialog::new("wide", "Wide")
            .open(s.open)
            .movable(s.at, |s: &mut WideApp, at| s.at = at)
            .movable
            .expect("movable configured");
        let offset = bounds.map_or(movable.offset, |b| b.clamp(movable.offset));

        let handle = el()
            .key("header-drag")
            .role("none")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .a11y_hidden()
            .focusable(false);
        let handle = (movable.attach)(handle, drags, "wide".to_owned(), offset, bounds);

        let header = row()
            .key("header")
            .w_full()
            .h(48.0)
            .padding(12.0)
            .items_center()
            .child(handle)
            .child(el().grow(1.0).shrink())
            .child(
                el().key("close")
                    .size(20.0, 20.0)
                    .on_press(|s: &mut WideApp| s.open = false),
            );
        let panel = col()
            .key("wide-dialog")
            .w(400.0)
            .h(200.0)
            .offset(offset[0], offset[1])
            .offset_motion(Anim::INSTANT)
            .child(header)
            .child(el().w_full().grow(1.0));
        let mut layer = Vec::new();
        if s.open {
            layer.push(
                col()
                    .key("wide-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .center()
                    .child(panel),
            );
        }
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        WideApp { open: true, at: [0.0, 0.0] },
        view,
        (200.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // Centered 400 pt panel starts at [-100, 300] so the right-side close button is offscreen.
    let (initial_panel, _) = rt.presented("wide-dialog").expect("initial wide panel");
    assert_near(initial_panel[0], -100.0, "initial centered wide panel left");
    assert_near(initial_panel[2], 400.0, "initial wide panel width");
    let close_before = elem(&rt, "close").rect;
    assert!(
        close_before[0] >= 200.0,
        "close button starts offscreen to the right: {close_before:?}"
    );

    let [_, hy, _, hh] = elem(&rt, "header").rect;
    let (gx, gy) = (100.0, hy + hh * 0.5);
    rt.pointer_down(gx, gy);
    rt.frame(0.016);

    // Drag far left: right edge stops flush at viewport right (200) and brings close into view.
    rt.pointer_move(gx - 2000.0, gy);
    rt.frame(0.032);
    assert_eq!(rt.state.at, [-100.0, 0.0], "left pan clamps to layer_right - panel_right");
    let (left_pan, _) = rt.presented("wide-dialog").expect("left-panned wide panel");
    assert_near(left_pan[0], -200.0, "left edge stays at or left of viewport left");
    assert_near(left_pan[0] + left_pan[2], 200.0, "right edge stops flush with viewport right");
    let close_after = elem(&rt, "close").rect;
    assert!(
        close_after[0] >= 0.0 && close_after[0] + close_after[2] <= 200.0,
        "close button is fully inside viewport after panning left: {close_after:?}"
    );

    // Drag far right: left edge stops flush at viewport left (0) without dragging panel offscreen.
    rt.pointer_move(gx + 2000.0, gy);
    rt.frame(0.048);
    assert_eq!(rt.state.at, [100.0, 0.0], "right pan clamps to layer_left - panel_left");
    let (right_pan, _) = rt.presented("wide-dialog").expect("right-panned wide panel");
    assert_near(right_pan[0], 0.0, "left edge stops flush with viewport left");
    assert_near(right_pan[0] + right_pan[2], 400.0, "right edge stays at or right of viewport right");

    // Pan back left, release, and click the now-visible close button to dismiss the dialog.
    rt.pointer_move(gx - 2000.0, gy);
    rt.frame(0.064);
    rt.pointer_up(gx - 2000.0, gy);
    rt.frame(0.080);
    let (cx, cy) = rt.find("close").expect("close button reachable after horizontal pan");
    assert!(cx > 0.0 && cx < 200.0 && cy > 0.0 && cy < 400.0);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.096);
    assert!(!rt.state.open, "close button is clickable once panned into viewport");
}