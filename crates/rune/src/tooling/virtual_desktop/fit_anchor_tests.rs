//! Regression tests for `ResizeAnchor::Bottom` (and `Center` / `TopLeft`) with
//! `App::fit_content_height`: root offset alignment and recursive anchored-side pinning across
//! commits, springs, curves, retargeting, nested containers, exits, and matched flights.

use super::*;
use crate::{App, AppSpec, Color, El, ResizeAnchor, SystemMaterial, WindowOptions, WindowSpec, col, el};

#[derive(Clone, Copy)]
enum MotionMode {
    SharedSpring,
    CustomCurve,
}

struct LauncherState {
    rows: usize,
    clicks: usize,
    nested: bool,
    tab: usize,
    with_material: bool,
}

fn default_launcher() -> LauncherState {
    LauncherState { rows: 1, clicks: 0, nested: false, tab: 0, with_material: false }
}

fn launcher_view(s: &LauncherState, _: &mut crate::Cx<LauncherState>) -> El {
    // Bottom-up results list: row0 sits right above the query field; new rows grow upward above it.
    let list = col().key("list").w_full().children((0..s.rows).rev().map(|i| {
        el().key(format!("row{i}")).w_full().h(40.0).fill(Color::WHITE)
    }));
    let indicator = el().key("tab-ind").size(30.0, 10.0).fill(Color::WHITE).matched("tab-pill");
    let tab_a = el().key("tab-a").size(40.0, 20.0).children((s.tab == 0).then(|| indicator.clone()));
    let tab_b = el().key("tab-b").size(40.0, 20.0).children((s.tab == 1).then_some(indicator));
    let query = col()
        .key("query")
        .w_full()
        .h(50.0)
        .fill(Color::BLACK)
        .on_press(|st: &mut LauncherState| st.clicks += 1)
        .child(crate::row().w_full().h(20.0).child(tab_a).child(tab_b));

    if s.nested {
        let body = col().key("body").w_full().child(list).child(query);
        let mut frost = col().key("frost").w_full().child(body);
        if s.with_material {
            frost = frost.system_material(SystemMaterial::Popover);
        }
        let panel = col().key("panel").w_full().child(frost);
        col().key("root").w_full().child(panel)
    } else {
        let mut root = col().key("root").w_full().child(list).child(query);
        if s.with_material {
            root = root.system_material(SystemMaterial::Popover);
        }
        root
    }
}

fn make_window(nested: bool, anchor: ResizeAnchor, scale: f32, with_material: bool) -> Window {
    let app = App::new(AppSpec::new("launcher", (400.0, 300.0), default_launcher, launcher_view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((200, 700)); __o })
        .fit_content_height()
        .resize_anchor(anchor);
    let mut w = Window::new(WindowSpec::from_app("launcher", app), None, &Args::default(), true, true, scale);
    w.rt_mut::<LauncherState>().update(|s, tx| {
        s.nested = nested;
        s.with_material = with_material;
        tx.instant();
    });
    let desktop = VirtualDesktop::from_script(None, f64::from(scale)).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    w
}

fn apply_rows(w: &mut Window, rows: usize, mode: MotionMode) {
    w.rt_mut::<LauncherState>().update(|s, tx| {
        s.rows = rows;
        match mode {
            MotionMode::SharedSpring => tx.animated(),
            MotionMode::CustomCurve => {
                tx.animated();
                tx.motion_curve(rune_motion::Curve::ease_in_out(0.2));
            }
        }
    });
}

fn elem_rect(w: &mut Window, key: &str) -> Option<[f32; 4]> {
    w.rt_mut::<LauncherState>().elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect)
}

#[test]
fn bottom_anchored_fit_content_pins_field_and_rows_across_flat_and_nested_springs_and_curves() {
    for nested in [false, true] {
        for mode in [MotionMode::SharedSpring, MotionMode::CustomCurve] {
            for scale in [1.0f32, 2.0] {
                let mut w = make_window(nested, ResizeAnchor::Bottom, scale, nested);
                let init_frame = w.frame();
                assert_eq!(init_frame[2..4], [400.0, 90.0]);
                let pinned_bottom = init_frame[1] + init_frame[3];
                let field_screen_top = pinned_bottom - 50.0;
                let eps = 1.0 / scale + 1e-2;

                // Grow 1 -> 5 rows (90 pt -> 250 pt).
                apply_rows(&mut w, 5, mode);
                let mut saw_intermediate = false;
                for step in 0..90 {
                    w.advance(1.0 / 60.0);
                    let f = w.frame();
                    if f[3] > 91.0 && f[3] < 249.0 {
                        saw_intermediate = true;
                    }
                    assert!(
                        ((f[1] + f[3]) - pinned_bottom).abs() <= eps,
                        "grow nested={nested} scale={scale} step={step}: bottom drifted: {f:?}"
                    );

                    // 1. Field's on-screen drawn rect stays pinned to [field_screen_top, pinned_bottom].
                    let q = elem_rect(&mut w, "query").expect("query present");
                    let q_screen_top = f[1] + q[1];
                    let q_screen_bottom = q_screen_top + q[3];
                    assert!(
                        (q_screen_top - field_screen_top).abs() <= eps && (q_screen_bottom - pinned_bottom).abs() <= eps,
                        "grow nested={nested} scale={scale} step={step}: query slid: screen=({q_screen_top}..{q_screen_bottom}) want=({field_screen_top}..{pinned_bottom}) frame={f:?} rect={q:?}"
                    );

                    // 2. Hit-testing at the field's pinned window coordinate hits "query".
                    let hit = w.rt_mut::<LauncherState>().element_at(200.0, f[3] - 15.0);
                    assert_eq!(
                        hit.as_ref().and_then(|p| p.key()),
                        Some("query"),
                        "grow nested={nested} scale={scale} step={step}: hit-test missed query at y={}: {hit:?}",
                        f[3] - 15.0
                    );

                    // 3. No row draws over the field, and every row that exists at the end sits at
                    //    its final on-screen y from the first step.
                    for i in 0..5usize {
                        let key = format!("row{i}");
                        let r = elem_rect(&mut w, &key).unwrap_or_else(|| panic!("{key} missing at step {step}"));
                        let expected_screen_top = field_screen_top - (i as f32 + 1.0) * 40.0;
                        let row_screen_top = f[1] + r[1];
                        let row_screen_bottom = row_screen_top + r[3];
                        assert!(
                            row_screen_bottom <= q_screen_top + eps,
                            "grow nested={nested} scale={scale} step={step}: {key} drew over query: row={row_screen_top}..{row_screen_bottom} query={q_screen_top}..{q_screen_bottom}"
                        );
                        assert!(
                            (row_screen_top - expected_screen_top).abs() <= eps,
                            "grow nested={nested} scale={scale} step={step}: {key} not at final screen y: got {row_screen_top} want {expected_screen_top}"
                        );
                    }

                    // 4. Under a shared spring, the root's top follows the window's top, and
                    //    native SystemMaterial frames follow the same offset.
                    if matches!(mode, MotionMode::SharedSpring) {
                        let root_r = elem_rect(&mut w, "root").expect("root present");
                        assert!(
                            root_r[1].abs() <= eps,
                            "grow nested={nested} scale={scale} step={step}: root top diverged from window top: root={root_r:?} frame={f:?}"
                        );
                        if nested {
                            let mats = w.rt_mut::<LauncherState>().system_materials();
                            assert_eq!(mats.len(), 1);
                            let mat_bottom_pt = (mats[0].rect[1] + mats[0].rect[3]) / scale;
                            assert!(
                                (f[1] + mat_bottom_pt - pinned_bottom).abs() <= eps,
                                "grow nested={nested} scale={scale} step={step}: material bottom drifted: mat={:?} frame={f:?}",
                                mats[0].rect
                            );
                        }
                    }
                }
                assert!(saw_intermediate, "grow nested={nested} scale={scale}: expected animated intermediate heights");
                assert_eq!(w.frame()[3], 250.0);

                // Shrink 5 -> 2 rows: remaining rows (row0, row1), exiting rows (row2..4), and
                // query all keep their pinned on-screen positions.
                apply_rows(&mut w, 2, mode);
                let mut saw_shrink_mid = false;
                for step in 0..90 {
                    w.advance(1.0 / 60.0);
                    let f = w.frame();
                    if f[3] > 131.0 && f[3] < 249.0 {
                        saw_shrink_mid = true;
                    }
                    assert!(
                        ((f[1] + f[3]) - pinned_bottom).abs() <= eps,
                        "shrink nested={nested} scale={scale} step={step}: bottom drifted: {f:?}"
                    );
                    let q = elem_rect(&mut w, "query").expect("query present");
                    let q_screen_top = f[1] + q[1];
                    assert!(
                        (q_screen_top - field_screen_top).abs() <= eps,
                        "shrink nested={nested} scale={scale} step={step}: query slid: got {q_screen_top} want {field_screen_top}"
                    );
                    let hit = w.rt_mut::<LauncherState>().element_at(200.0, f[3] - 15.0);
                    assert_eq!(
                        hit.as_ref().and_then(|p| p.key()),
                        Some("query"),
                        "shrink nested={nested} scale={scale} step={step}: hit-test missed query"
                    );
                    for elem in w.rt_mut::<LauncherState>().elements() {
                        let Some(k) = elem.key.as_deref() else { continue };
                        let Some(idx_str) = k.strip_prefix("row") else { continue };
                        let idx: usize = idx_str.parse().unwrap();
                        let expected_screen_top = field_screen_top - (idx as f32 + 1.0) * 40.0;
                        let row_screen_top = f[1] + elem.rect[1];
                        let row_screen_bottom = row_screen_top + elem.rect[3];
                        assert!(
                            row_screen_bottom <= q_screen_top + eps,
                            "shrink nested={nested} scale={scale} step={step}: {k} (exiting={}) drew over query",
                            elem.exiting
                        );
                        assert!(
                            (row_screen_top - expected_screen_top).abs() <= eps,
                            "shrink nested={nested} scale={scale} step={step}: {k} (exiting={}) drifted: got {row_screen_top} want {expected_screen_top}",
                            elem.exiting
                        );
                    }
                    if matches!(mode, MotionMode::SharedSpring) {
                        let root_r = elem_rect(&mut w, "root").expect("root present");
                        assert!(
                            root_r[1].abs() <= eps,
                            "shrink nested={nested} scale={scale} step={step}: root top diverged from window top: root={root_r:?} frame={f:?}"
                        );
                    }
                }
                assert!(saw_shrink_mid, "shrink nested={nested} scale={scale}: expected animated intermediate heights");
                assert_eq!(w.frame()[3], 130.0);
            }
        }
    }
}

#[test]
fn same_tx_set_resize_anchor_and_height_change_pins_bottom_immediately() {
    let mut w = make_window(true, ResizeAnchor::TopLeft, 1.0, false);
    let init_frame = w.frame();
    let pinned_bottom = init_frame[1] + init_frame[3];
    let field_screen_top = pinned_bottom - 50.0;

    // Switch anchor from TopLeft -> Bottom in the SAME Tx as growing 1 -> 5 rows.
    w.rt_mut::<LauncherState>().update(|s, tx| {
        tx.set_resize_anchor(ResizeAnchor::Bottom);
        s.rows = 5;
        tx.animated();
    });
    for step in 0..60 {
        w.advance(1.0 / 60.0);
        let f = w.frame();
        assert!(((f[1] + f[3]) - pinned_bottom).abs() <= 1.01, "step {step}: bottom drifted: {f:?}");
        let q = elem_rect(&mut w, "query").expect("query present");
        let q_screen_top = f[1] + q[1];
        assert!(
            (q_screen_top - field_screen_top).abs() <= 1.01,
            "step {step}: query slid after same-Tx anchor switch: got {q_screen_top} want {field_screen_top} frame={f:?} rect={q:?}"
        );
    }
}

#[test]
fn matched_flight_inside_bottom_anchored_field_survives_fit_height_growth() {
    let mut w = make_window(true, ResizeAnchor::Bottom, 1.0, false);
    let pinned_bottom = w.frame()[1] + w.frame()[3];

    // Start a horizontal matched flight inside the bottom-anchored query field (x: 0 -> 40).
    w.rt_mut::<LauncherState>().update(|s, tx| {
        s.tab = 1;
        tx.animated();
    });
    w.advance(1.0 / 60.0);
    w.advance(1.0 / 60.0);
    let pill_before = elem_rect(&mut w, "tab-ind").expect("flying pill present");
    assert!(
        pill_before[0] > 0.5 && pill_before[0] < 39.5,
        "pill must be mid-flight horizontally before growth: {pill_before:?}"
    );
    let pill_screen_y = w.frame()[1] + pill_before[1];

    // Grow rows 1 -> 5 while the pill is mid-flight: flight must continue uninterrupted (not snap
    // to x=40) and stay at its pinned on-screen y.
    w.rt_mut::<LauncherState>().update(|s, tx| {
        s.rows = 5;
        tx.animated();
    });
    w.advance(1.0 / 60.0);
    let pill_after = elem_rect(&mut w, "tab-ind").expect("flying pill still present");
    let f = w.frame();
    assert!(
        pill_after[0] >= pill_before[0] - 0.5 && pill_after[0] < 39.5,
        "ride shift cut short or reset the airborne matched flight: before={pill_before:?} after={pill_after:?}"
    );
    assert!(
        ((f[1] + pill_after[1]) - pill_screen_y).abs() <= 1.01,
        "flying pill jumped vertically on bottom-anchored growth: before={pill_screen_y} after={} frame={f:?} rect={pill_after:?}",
        f[1] + pill_after[1]
    );
    assert!(((f[1] + f[3]) - pinned_bottom).abs() <= 1.01);
}

#[test]
fn top_left_fit_content_height_remains_top_aligned() {
    let mut w = make_window(false, ResizeAnchor::TopLeft, 1.0, false);
    let pinned_top = w.frame()[1];
    apply_rows(&mut w, 5, MotionMode::SharedSpring);
    for step in 0..30 {
        w.advance(1.0 / 60.0);
        let f = w.frame();
        assert!((f[1] - pinned_top).abs() < 1e-3, "step {step}: TopLeft moved top edge: {f:?}");
        let root_r = elem_rect(&mut w, "root").expect("root present");
        assert!(root_r[1].abs() < 1e-3, "step {step}: TopLeft root offset must stay 0: {root_r:?}");
    }
}

#[test]
fn center_anchored_fit_content_height_keeps_vertical_center_pinned() {
    fn view(rows: &usize, _: &mut crate::Cx<usize>) -> El {
        let pad = (*rows as f32 - 1.0) * 40.0;
        col()
            .key("root")
            .w_full()
            .child(el().key("top-pad").w_full().h(pad))
            .child(el().key("mid").w_full().h(60.0).fill(Color::WHITE))
            .child(el().key("bot-pad").w_full().h(pad))
    }
    let app = App::new(AppSpec::new("centered", (400.0, 300.0), || 1usize, view))
        .window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((200, 400)); __o })
        .fit_content_height()
        .resize_anchor(ResizeAnchor::Center);
    let mut w = Window::new(WindowSpec::from_app("centered", app), None, &Args::default(), true, true, 1.0);
    let desktop = VirtualDesktop::from_script(None, 1.0).unwrap();
    w.start(&desktop);
    w.advance(0.0);
    let f0 = w.frame();
    let pinned_center = f0[1] + f0[3] * 0.5;

    w.rt_mut::<usize>().update(|rows, tx| {
        *rows = 3;
        tx.animated();
    });
    for step in 0..60 {
        w.advance(1.0 / 60.0);
        let f = w.frame();
        let mid = w.rt_mut::<usize>().elements().into_iter().find(|e| e.key.as_deref() == Some("mid")).unwrap().rect;
        let mid_center = f[1] + mid[1] + mid[3] * 0.5;
        assert!(
            (mid_center - pinned_center).abs() <= 1.01,
            "step {step}: centered child drifted: mid_center={mid_center} pinned={pinned_center} frame={f:?} mid={mid:?}"
        );
    }
}
