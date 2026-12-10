use std::sync::Arc;

use crate::el::{Drag, Tx};
use crate::overlay::OverlaySpec;
use crate::{
    Align, AnyWindowSpec, App, AppSpec, Color, Cx, El, Env, OverlayInput, OverlayOptions,
    PopupItem, PopupMenu, Runtime, ScreenEdge, WebIsland, WindowOptions, WindowSpec, el,
};

use super::{ClickThroughSync, hit_test_rects, normalize_rects, resolve_click_through_empty};
use crate::platform::web_math::in_canvas::{InCanvasManager, PendingWebOverlay, WebOverlayDefaults};

fn empty_in_canvas() -> InCanvasManager {
    InCanvasManager::new(
        "main",
        (400.0, 300.0),
        1.0,
        true,
        Arc::new(|| {}),
        Arc::new(|| {}),
    )
}

#[test]
fn app_and_island_builders_default_off_and_document_mode_disables_click_through() {
    let spec = AppSpec::new("HUD", (400.0, 300.0), || (), |_, _| el());
    let default_app = App::new(spec);
    assert!(!default_app.click_through_empty);

    let enabled_app = default_app.click_through_empty(true);
    assert!(enabled_app.click_through_empty);
    assert!(!enabled_app.click_through_empty(false).click_through_empty);

    let default_island = WebIsland::new("hud", |_: &(), _| el());
    assert!(!default_island.click_through_empty);
    let enabled_island = default_island.click_through_empty(true);
    assert!(enabled_island.click_through_empty);
    assert!(!enabled_island.click_through_empty(false).click_through_empty);

    assert!(resolve_click_through_empty(true, false));
    assert!(!resolve_click_through_empty(true, true));
    assert!(!resolve_click_through_empty(false, false));
    assert!(!resolve_click_through_empty(false, true));
}

#[test]
fn normalize_rects_clips_prunes_contained_and_rejects_invalid_entries() {
    let raw = [
        // Valid outer card clipped to viewport [0..400, 0..300]
        -20.0, 10.0, 200.0, 120.0,
        // Inner button completely contained in card -> pruned
        20.0, 30.0, 120.0, 70.0,
        // Duplicate of card -> pruned
        0.0, 10.0, 200.0, 120.0,
        // Empty / inverted / NaN / offscreen -> rejected
        50.0, 50.0, 50.0, 80.0,
        60.0, 50.0, 40.0, 80.0,
        f32::NAN, 0.0, 10.0, 10.0,
        450.0, 10.0, 500.0, 50.0,
        // Separate chip -> kept
        250.0, 200.0, 350.0, 260.0,
        // Larger panel covering the chip -> replaces chip
        240.0, 190.0, 360.0, 270.0,
    ];
    let mut out = Vec::new();
    normalize_rects(&raw, (400.0, 300.0), &mut out);
    assert_eq!(out, vec![0.0, 10.0, 200.0, 120.0, 240.0, 190.0, 360.0, 270.0]);

    assert!(hit_test_rects(&out, (400.0, 300.0), 0.0, 10.0));
    assert!(hit_test_rects(&out, (400.0, 300.0), 199.5, 119.5));
    assert!(!hit_test_rects(&out, (400.0, 300.0), 200.0, 10.0), "half-open right edge misses");
    assert!(!hit_test_rects(&out, (400.0, 300.0), 220.0, 150.0), "empty gap between panels misses");
    assert!(hit_test_rects(&out, (400.0, 300.0), 300.0, 230.0));
    assert!(!hit_test_rects(&out, (400.0, 300.0), f32::NAN, 10.0));
    assert!(!hit_test_rects(&out, (400.0, 300.0), -1.0, 10.0));
}

#[test]
fn runtime_empty_root_passes_through_while_interactive_surfaces_and_popovers_intercept() {
    struct State {
        show_menu: bool,
        show_modal: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .w_full()
            .h_full()
            .child(
                el().key("btn")
                    .size(100.0, 40.0)
                    .pin(Some(20.0), Some(30.0), None, None)
                    .on_press(|_: &mut State| {}),
            )
            .child(
                el().key("scroller")
                    .size(80.0, 60.0)
                    .pin(Some(200.0), Some(30.0), None, None)
                    .scroll_xy(),
            )
            .child(
                el().key("tip")
                    .size(50.0, 20.0)
                    .pin(Some(20.0), Some(120.0), None, None)
                    .help("Info"),
            )
            .child(
                el().key("disabled-btn")
                    .role("button")
                    .disabled(true)
                    .size(70.0, 24.0)
                    .pin(Some(20.0), Some(180.0), None, None),
            );
        if s.show_menu {
            root = root.child(
                el().key("popover")
                    .size(120.0, 80.0)
                    .above("btn", 6.0)
                    .hit()
                    .fill(Color::WHITE),
            );
        }
        if s.show_modal {
            root = root.child(
                el().key("dialog")
                    .size(160.0, 100.0)
                    .pin(Some(100.0), Some(100.0), None, None)
                    .modal(true, |st: &mut State| st.show_modal = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        State { show_menu: false, show_modal: false },
        view,
        (400.0, 300.0),
        Env::default(),
    );
    let mgr = empty_in_canvas();
    let mut sync = ClickThroughSync::new(true);

    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("initial sync emits snapshot");
    assert!(!capture, "idle overlay must not capture empty canvas");
    let vp = rt.core().window_viewport();
    // Interactive button, scroll area, tooltip trigger, and disabled button all intercept.
    assert!(hit_test_rects(rects, vp, 50.0, 50.0), "button hits");
    assert!(hit_test_rects(rects, vp, 230.0, 60.0), "scroll container hits");
    assert!(hit_test_rects(rects, vp, 40.0, 130.0), "help trigger hits");
    assert!(hit_test_rects(rects, vp, 40.0, 190.0), "disabled control hits");
    // Empty transparent regions miss cleanly.
    assert!(!hit_test_rects(rects, vp, 350.0, 250.0), "empty corner misses");
    assert!(!hit_test_rects(rects, vp, 150.0, 50.0), "gap between button and scroller misses");
    assert!(!hit_test_rects(rects, vp, 5.0, 5.0), "top-left margin misses");

    // Unchanged frame produces no redundant sync crossing.
    rt.frame(0.0);
    assert!(sync.sync(rt.core(), &mgr).is_none());

    // Opening an anchored popover adds its surface immediately.
    rt.update(|s, _| s.show_menu = true);
    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("popover opening updates rects");
    assert!(!capture);
    // Above/below btn at y=30..70 (gutter 6 -> placed below at y=76..156 since above doesn't fit 80px in 30px).
    assert!(hit_test_rects(rects, vp, 60.0, 100.0), "popover panel hits");
    assert!(!hit_test_rects(rects, vp, 350.0, 250.0), "empty canvas still misses while non-modal popover is open");

    // Closing the popover releases its region immediately.
    rt.update(|s, _| s.show_menu = false);
    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("popover closing updates rects");
    assert!(!capture);
    assert!(!hit_test_rects(rects, vp, 60.0, 100.0), "closed popover stops intercepting");

    // Opening a whole-window modal holds capture so outside clicks dismiss modal rather than clicking host DOM.
    rt.update(|s, _| s.show_modal = true);
    rt.frame(0.0);
    let (capture, _) = sync.sync(rt.core(), &mgr).expect("modal opening enables capture");
    assert!(capture, "whole-window modal must capture outside clicks");

    rt.update(|s, _| s.show_modal = false);
    rt.frame(0.0);
    let (capture, _) = sync.sync(rt.core(), &mgr).expect("modal closing releases capture");
    assert!(!capture);
}

#[test]
fn active_drag_and_popup_menu_pin_capture_until_released() {
    struct State {
        drags: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().w_full().h_full().child(
            el().key("handle")
                .size(80.0, 32.0)
                .pin(Some(20.0), Some(20.0), None, None)
                .on_drag(|s: &mut State, _: &mut Drag, _: &mut Tx| s.drags += 1),
        )
    }

    let mut rt = Runtime::new(State { drags: 0 }, view, (400.0, 300.0), Env::default());
    let mgr = empty_in_canvas();
    let mut sync = ClickThroughSync::new(true);

    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("initial sync");
    assert!(!capture);
    assert!(hit_test_rects(rects, (400.0, 300.0), 40.0, 30.0));
    assert!(!hit_test_rects(rects, (400.0, 300.0), 300.0, 220.0));

    // Press on handle -> capture latches true, even after dragging into empty canvas space.
    rt.pointer_move(40.0, 30.0);
    rt.pointer_down(40.0, 30.0);
    rt.frame(0.0);
    let (capture, _) = sync.sync(rt.core(), &mgr).expect("press enables capture");
    assert!(capture, "active press must pin capture");

    rt.pointer_move(300.0, 220.0);
    rt.frame(0.0);
    assert!(rt.core().pressing() || rt.core().pointer_captured());
    // Still captured while dragging over empty area (no flip back to false!).
    if let Some((capture, _)) = sync.sync(rt.core(), &mgr) {
        assert!(capture, "drag over empty space must stay captured");
    }

    // Releasing over empty space clears capture immediately.
    rt.pointer_up(300.0, 220.0);
    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("release clears capture");
    assert!(!capture, "release over empty space clears capture");
    assert!(!hit_test_rects(rects, (400.0, 300.0), 300.0, 220.0));

    // Opening a Tx::popup_menu also pins capture until resolved.
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("one", "One"));
        tx.popup_menu(menu, "handle", |_: &mut State, _: Option<String>, _| {});
    });
    rt.frame(0.0);
    let (capture, _) = sync.sync(rt.core(), &mgr).expect("open popup menu pins capture");
    assert!(capture, "open popup menu must pin capture");

    rt.resolve_popup(None).expect("resolve popup");
    rt.frame(0.0);
    let (capture, _) = sync.sync(rt.core(), &mgr).expect("resolving popup clears capture");
    assert!(!capture, "resolved popup menu must clear capture");
}

#[test]
fn zoom_maps_hit_rects_into_logical_canvas_css_points() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(1.5);
        el().w_full().h_full().child(
            el().key("chip")
                .size(40.0, 20.0)
                .pin(Some(20.0), Some(10.0), None, None)
                .hit(),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::default());
    let mgr = empty_in_canvas();
    let mut sync = ClickThroughSync::new(true);

    rt.frame(0.0);
    // Zoom takes effect on frame commit; run a second frame so layout/paint settle at zoom 1.5.
    rt.frame(0.0);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("zoomed sync");
    assert!(!capture);
    // View rect [20, 10, 60, 30] * 1.5 = [30, 15, 90, 45] in logical window CSS points.
    assert!(hit_test_rects(rects, (400.0, 300.0), 35.0, 20.0));
    assert!(hit_test_rects(rects, (400.0, 300.0), 85.0, 40.0));
    assert!(!hit_test_rects(rects, (400.0, 300.0), 25.0, 12.0));
    assert!(!hit_test_rects(rects, (400.0, 300.0), 95.0, 46.0));
}

#[test]
fn disabled_sync_is_noop_and_in_canvas_windows_and_overlays_contribute_hit_rects() {
    let mut rt = Runtime::new((), |_, _| el().w_full().h_full(), (600.0, 400.0), Env::default());
    rt.frame(0.0);

    let mut mgr = InCanvasManager::new(
        "main",
        (600.0, 400.0),
        1.0,
        true,
        Arc::new(|| {}),
        Arc::new(|| {}),
    );

    let mut off = ClickThroughSync::new(false);
    assert!(!off.is_enabled());
    assert!(off.sync(rt.core(), &mgr).is_none());

    // Add a visible normal in-canvas window and a click-through in-canvas window.
    let win_spec = WindowSpec::new(
        "panel",
        AppSpec::new("Panel", (180.0, 100.0), || (), |_, _| el().w_full().h_full().fill(Color::WHITE)),
    )
    .options(WindowOptions::default().borderless(true).position((50, 40)));
    assert!(mgr.open_spec(AnyWindowSpec::from(win_spec)).is_some());

    let through_spec = WindowSpec::new(
        "ghost",
        AppSpec::new("Ghost", (180.0, 100.0), || (), |_, _| el().w_full().h_full().fill(Color::WHITE)),
    )
    .options(WindowOptions::default().borderless(true).click_through(true).position((300, 40)));
    assert!(mgr.open_spec(AnyWindowSpec::from(through_spec)).is_some());

    // Add an in-canvas overlay with OverlayInput::Regions (only its .hit() chip should intercept).
    // Bottom edge, margin 20, centered in 600x400 => overlay rect x=200..400, y=320..380.
    let ov_spec = OverlaySpec::new("hud", (200.0, 60.0), |_: &(), _| {
        el().size(200.0, 60.0).child(el().size(50.0, 60.0).hit())
    })
    .edge(ScreenEdge::Bottom)
    .margin(20.0)
    .align(Align::Center)
    .options(OverlayOptions {
        input: OverlayInput::Regions,
        ..OverlayOptions::default()
    });
    let (pending_ov, ov_handle) = PendingWebOverlay::new(ov_spec, (), &WebOverlayDefaults::default());
    mgr.add_overlay(pending_ov);
    ov_handle.show();
    let drained = mgr.drain_all(None);
    let summary = mgr.step_all(0.0);
    drop((drained, summary));

    let mut sync = ClickThroughSync::new(true);
    let (capture, rects) = sync.sync(rt.core(), &mgr).expect("in-canvas sync");
    assert!(!capture);
    // Normal window at (50, 40, 180, 100) hits; click-through window at (300, 40, 180, 100) misses.
    assert!(hit_test_rects(rects, (600.0, 400.0), 100.0, 80.0), "visible in-canvas window hits");
    assert!(!hit_test_rects(rects, (600.0, 400.0), 350.0, 80.0), "click-through in-canvas window misses");
    // Regions overlay hits only its left 50x60 strip (x=200..250, y=320..380), not x=300..400.
    assert!(hit_test_rects(rects, (600.0, 400.0), 220.0, 350.0), "overlay .hit() region hits");
    assert!(!hit_test_rects(rects, (600.0, 400.0), 350.0, 350.0), "empty half of regions overlay misses");
    // Empty space misses.
    assert!(!hit_test_rects(rects, (600.0, 400.0), 10.0, 10.0));
}
