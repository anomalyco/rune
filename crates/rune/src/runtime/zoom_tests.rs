//! Regression tests for `Cx::zoom` snapping layout springs immediately (matching window resize)
//! without suppressing unrelated layout animations when zoom does not change.

use crate::{Color, Cx, El, ElementInfo, Env, Key, KeyEvent, Mods, Runtime, col, el};

struct ZoomState {
    zoom: f32,
    panel_w: f32,
}

fn view(s: &ZoomState, cx: &mut Cx<ZoomState>) -> El {
    cx.zoom(s.zoom);
    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(Color::WHITE)
        .child(el().key("panel").w(s.panel_w).h(120.0).fill(Color::BLACK))
}

fn element_by_key(rt: &Runtime<ZoomState>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

fn send_key(rt: &mut Runtime<ZoomState>, text: &str) {
    rt.key(KeyEvent { key: Key::Text(text.to_owned()), mods: Mods::default() });
}

#[test]
fn cx_zoom_change_from_key_handler_snaps_layout_immediately_without_suppressing_other_motion() {
    let mut rt = Runtime::new(
        ZoomState { zoom: 1.0, panel_w: 200.0 },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().enable_motion_needs_cause();
    rt.on_key = Some(|s, ev, _| match &ev.key {
        Key::Text(t) => match t.as_str() {
            "-" => {
                s.zoom = 0.8;
                true
            }
            "+" => {
                s.zoom = 1.25;
                true
            }
            "w" => {
                s.panel_w = 400.0;
                true
            }
            _ => false,
        },
        _ => false,
    });

    rt.frame(0.0);
    let root0 = element_by_key(&rt, "root");
    assert_eq!(root0.rect, [0.0, 0.0, 1280.0, 800.0]);
    assert_eq!(root0.target, [0.0, 0.0, 1280.0, 800.0]);
    assert!(!root0.moving);

    // Zoom out 1.0 -> 0.8 without calling `tx.instant()`: root snaps to 1600x1000 on the
    // commit frame with zero spring lag.
    send_key(&mut rt, "-");
    let animating_out = rt.frame(1.0 / 60.0);
    let root_out = element_by_key(&rt, "root");
    assert!(!animating_out, "zoom out must not leave layout springs animating");
    assert_eq!(rt.viewport(), (1600.0, 1000.0));
    assert_eq!(root_out.rect, [0.0, 0.0, 1600.0, 1000.0]);
    assert_eq!(root_out.target, [0.0, 0.0, 1600.0, 1000.0]);
    assert!(!root_out.moving, "root must not spring after zoom out");

    // Unrelated layout change while zoom stays at 0.8 must still animate on its layout spring.
    send_key(&mut rt, "w");
    let animating_panel = rt.frame(1.0 / 60.0);
    let panel_mid = element_by_key(&rt, "panel");
    assert!(animating_panel, "unrelated layout change at steady zoom must animate");
    assert_eq!(panel_mid.target[2], 400.0);
    assert!(
        panel_mid.rect[2] > 200.0 && panel_mid.rect[2] < 400.0,
        "panel should animate mid-spring on commit frame, got {:?}",
        panel_mid.rect
    );
    assert!(panel_mid.moving, "panel must report moving while its layout spring runs");

    let mut steps = 0;
    while rt.frame(1.0 / 60.0) && steps < 240 {
        steps += 1;
    }
    assert!(steps < 240, "panel animation should settle");
    assert_eq!(element_by_key(&rt, "panel").rect[2], 400.0);

    // Zoom in 0.8 -> 1.25 without calling `tx.instant()`: root snaps to 1024x640 on the
    // commit frame with zero spring lag.
    send_key(&mut rt, "+");
    let animating_in = rt.frame(1.0 / 60.0);
    let root_in = element_by_key(&rt, "root");
    assert!(!animating_in, "zoom in must not leave layout springs animating");
    assert_eq!(rt.viewport(), (1024.0, 640.0));
    assert_eq!(root_in.rect, [0.0, 0.0, 1024.0, 640.0]);
    assert_eq!(root_in.target, [0.0, 0.0, 1024.0, 640.0]);
    assert!(!root_in.moving, "root must not spring after zoom in");
}

#[test]
fn cx_zoom_change_via_update_snaps_layout_immediately() {
    let mut rt = Runtime::new(
        ZoomState { zoom: 1.0, panel_w: 200.0 },
        view,
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(element_by_key(&rt, "root").rect, [0.0, 0.0, 1280.0, 800.0]);

    rt.update(|s, _| s.zoom = 0.8);
    assert!(!rt.frame(1.0 / 60.0));
    let root_out = element_by_key(&rt, "root");
    assert_eq!(root_out.rect, [0.0, 0.0, 1600.0, 1000.0]);
    assert_eq!(root_out.target, [0.0, 0.0, 1600.0, 1000.0]);
    assert!(!root_out.moving);

    rt.update(|s, _| s.zoom = 1.25);
    assert!(!rt.frame(1.0 / 60.0));
    let root_in = element_by_key(&rt, "root");
    assert_eq!(root_in.rect, [0.0, 0.0, 1024.0, 640.0]);
    assert_eq!(root_in.target, [0.0, 0.0, 1024.0, 640.0]);
    assert!(!root_in.moving);
}

#[cfg(feature = "text-full")]
#[test]
fn cx_zoom_keeps_text_platform_scale_at_window_scale() {
    let mut rt = Runtime::new(
        ZoomState { zoom: 1.0, panel_w: 200.0 },
        view,
        (1280.0, 800.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().text.platform_scale_for(rt.env().scale), 2.0);

    rt.update(|s, _| s.zoom = 1.125);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.env().scale, 2.25);
    assert_eq!(rt.core().text.platform_scale_for(rt.env().scale), 2.0);

    rt.update(|s, _| s.zoom = 0.875);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.env().scale, 1.75);
    assert_eq!(rt.core().text.platform_scale_for(rt.env().scale), 2.0);

    // Moving between displays via set_viewport and step_viewport tracks window_scale, not env.scale.
    rt.set_viewport((1280.0, 800.0), 1.0);
    assert_eq!(rt.env().scale, 0.875);
    assert_eq!(rt.core().text.platform_scale_for(rt.env().scale), 1.0);

    rt.step_viewport((1200.0, 800.0), 1.5);
    assert_eq!(rt.env().scale, 1.5 * 0.875);
    assert_eq!(rt.core().text.platform_scale_for(rt.env().scale), 1.5);
}
