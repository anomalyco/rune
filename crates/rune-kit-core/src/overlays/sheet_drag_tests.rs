use std::cell::Cell;

use rune::{Env, Key, KeyEvent, Mods, Runtime};

use super::tests::{App, VIEW_BUILDS, assert_near, settle, view};
use super::{SheetConfig, SheetDetent, sheet_grabber_key, sheet_key};

fn sheet_top(rt: &Runtime<App>) -> f32 {
    rt.presented(&sheet_key("details")).expect("sheet presented").0[1]
}

fn grabber_center(rt: &Runtime<App>) -> (f32, f32) {
    let [x, y, w, h] = rt.presented(&sheet_grabber_key("details")).expect("grabber presented").0;
    (x + w * 0.5, y + h * 0.5)
}

#[test]
fn catching_settling_sheet_holds_position_and_follows_pointer() {
    let mut app = App::new(SheetDetent::Medium);
    app.sheet.set_config(SheetConfig::default().dismissible(false));
    let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);

    let rest = sheet_top(&rt);
    let (gx, gy) = grabber_center(&rt);

    // Pull down and release quickly so the settle spring is mid-flight (including overshoot).
    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    rt.pointer_move(gx, gy + 20.0);
    rt.frame(0.016);
    rt.pointer_move(gx, gy + 60.0);
    rt.frame(0.016);
    rt.pointer_up(gx, gy + 60.0);
    rt.frame(0.0);
    rt.frame(0.032);

    let caught = sheet_top(&rt);
    assert!(caught > rest + 5.0, "expected sheet still displaced: rest={rest}, caught={caught}");

    let catch_y = gy + (caught - rest);
    VIEW_BUILDS.with(|c| c.set(0));
    rt.pointer_down(gx, catch_y);
    rt.frame(0.0);
    assert!(rt.state.sheet.is_dragging());
    assert_near(sheet_top(&rt), caught, "pointer down must hold presented position");
    assert_eq!(VIEW_BUILDS.with(Cell::get), 0, "catching must stay live-only");

    // Holding still must keep the spring frozen instead of drifting back to rest.
    rt.frame(0.05);
    assert_near(sheet_top(&rt), caught, "held press must freeze settle spring");

    // Moving upward tracks continuously from the caught position, not from rest.
    rt.pointer_move(gx, catch_y - 15.0);
    rt.frame(0.016);
    assert_near(sheet_top(&rt), caught - 15.0, "drag move must continue from caught position");
    assert_eq!(VIEW_BUILDS.with(Cell::get), 0, "drag move must stay live-only");

    // Releasing settles cleanly back to the resting detent.
    for _ in 0..8 {
        rt.frame(0.02);
    }
    rt.pointer_up(gx, catch_y - 15.0);
    settle(&mut rt);
    assert!(!rt.state.sheet.is_dragging());
    assert_eq!(rt.state.sheet.detent(), SheetDetent::Medium);
    assert_near(sheet_top(&rt), rest, "release settles back to rest");
}

#[test]
fn catching_settling_dismissible_sheet_keeps_scrim_and_continues_to_dismiss() {
    let mut rt = Runtime::new(App::new(SheetDetent::Medium), view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);

    let rest = sheet_top(&rt);
    let (gx, gy) = grabber_center(&rt);

    // Drag down 110 pt (below the 35% of 422 = 147.7 pt dismiss cutoff) and release slowly.
    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    rt.pointer_move(gx, gy + 110.0);
    rt.frame(0.016);
    for _ in 0..10 {
        rt.frame(0.02);
    }
    rt.pointer_up(gx, gy + 110.0);
    rt.frame(0.0);
    rt.frame(0.032);
    assert!(rt.state.sheet.is_open());

    let caught = sheet_top(&rt);
    let caught_dy = caught - rest;
    assert!(caught_dy > 60.0, "expected sheet still well below rest: caught_dy={caught_dy}");

    let catch_y = gy + caught_dy;
    rt.pointer_down(gx, catch_y);
    rt.frame(0.0);
    assert!(rt.state.sheet.is_dragging());
    assert_near(sheet_top(&rt), caught, "dismissible catch must hold presented position");
    let scrim_alpha = rt.presented(&rune_headless::scrim_key("details")).expect("scrim").1;
    assert!(scrim_alpha < 0.95, "scrim must stay faded at caught offset, got {scrim_alpha}");

    // Dragging an extra 100 pt is under 147.7 pt on its own, but crosses the cutoff from `caught`.
    rt.pointer_move(gx, catch_y + 100.0);
    rt.frame(0.016);
    assert_near(sheet_top(&rt), caught + 100.0, "move adds onto caught offset");
    for _ in 0..10 {
        rt.frame(0.02);
    }
    rt.pointer_up(gx, catch_y + 100.0);
    settle(&mut rt);
    assert!(!rt.state.sheet.is_open(), "release from combined offset must dismiss");
    assert_eq!(rt.state.closes, 1);
}

#[test]
fn cancelling_caught_sheet_drag_springs_back_to_rest() {
    let mut app = App::new(SheetDetent::Medium);
    app.sheet.set_config(SheetConfig::default().dismissible(false));
    let mut rt = Runtime::new(app, view, (390.0, 844.0), Env::new(true, 1.0));
    settle(&mut rt);

    let rest = sheet_top(&rt);
    let (gx, gy) = grabber_center(&rt);

    rt.pointer_down(gx, gy);
    rt.frame(0.016);
    rt.pointer_move(gx, gy + 60.0);
    rt.frame(0.016);
    rt.pointer_up(gx, gy + 60.0);
    rt.frame(0.0);
    rt.frame(0.032);

    let caught = sheet_top(&rt);
    assert!(caught > rest + 5.0, "expected sheet mid-settle: rest={rest}, caught={caught}");

    rt.pointer_down(gx, gy + (caught - rest));
    rt.frame(0.0);
    assert!(rt.state.sheet.is_dragging());
    assert_near(sheet_top(&rt), caught, "caught position held before cancel");

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.state.sheet.is_dragging(), "Escape cancels the caught drag");
    assert_near(sheet_top(&rt), caught, "cancel springs back instead of snapping");

    settle(&mut rt);
    assert_near(sheet_top(&rt), rest, "cancelled drag settles to rest");

    // A fresh drag from rest starts at zero offset.
    rt.pointer_down(gx, gy);
    rt.frame(0.0);
    assert_near(sheet_top(&rt), rest, "fresh drag starts at rest");
    rt.pointer_move(gx, gy - 20.0);
    rt.frame(0.016);
    assert_near(sheet_top(&rt), rest - 20.0, "fresh drag does not reuse stale caught offset");
}
