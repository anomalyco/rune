//! Verifies that `rune-kit` `Dialog`, `Sheet`, and `Drawer` expose off-thread stall-replay
//! motion scopes (`RigidTranslate` for entering offset overlays, `motion_quads` for fading/exiting
//! isolated layers and modal scrims) under macOS's default atlas-mask `FontSmoothing::On`.

#![cfg(feature = "extra-widgets")]

use rune::{Cx, El, Env, FontSmoothing, Runtime, SwipeEdge, col, el, text};
use rune_kit_core::{Dialog, Drawer, DrawerState, Kit, Sheet, SheetState, root};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Dialog,
    Drawer,
    Sheet,
}

struct App {
    which: Which,
    dialog_open: bool,
    drawer: DrawerState,
    sheet: SheetState,
}

fn view(s: &App, cx: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    match s.which {
        Which::Dialog => {
            Dialog::new("dlg", "Confirm action")
                .open(s.dialog_open)
                .on_close(|s: &mut App| s.dialog_open = false)
                .child(text("Dialog body text"))
                .build(&k, &mut layer);
        }
        Which::Drawer => {
            Drawer::new("drw", &s.drawer)
                .edge(SwipeEdge::Left)
                .width(300.0)
                .bind(|s: &mut App| &mut s.drawer)
                .child(text("Drawer body text"))
                .build(&k, cx, &mut layer);
        }
        Which::Sheet => {
            Sheet::new("sht", &s.sheet)
                .title("Details")
                .bind(|s: &mut App| &mut s.sheet)
                .child(text("Sheet body text"))
                .build(&k, cx, &mut layer);
        }
    }
    let base = col().w_full().h_full().child(el().child(text("Background window text")));
    root(base, layer)
}

fn make_rt(which: Which, size: (f32, f32)) -> Runtime<App> {
    let mut rt = Runtime::new(
        App {
            which,
            dialog_open: false,
            drawer: DrawerState::new(),
            sheet: SheetState::new(),
        },
        view,
        size,
        Env::new(true, 2.0),
    );
    rt.set_font_smoothing(FontSmoothing::On);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn dialog_records_layer_and_scrim_motion_quads_on_enter_and_exit() {
    let mut rt = make_rt(Which::Dialog, (800.0, 600.0));
    rt.update(|s, tx| {
        s.dialog_open = true;
        tx.animated();
    });
    let (mut saw_layer, mut saw_scrim) = (false, false);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
        let qs = &rt.core().paint.spatial.rigid.motion_quads;
        saw_layer |= qs.iter().any(|q| q.is_layer);
        saw_scrim |= qs.iter().any(|q| !q.is_layer);
    }
    assert!(saw_layer, "entering Dialog should record a top-level animating layer quad");
    assert!(saw_scrim, "entering Dialog should record a fading scrim rect quad");

    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, tx| {
        s.dialog_open = false;
        tx.animated();
    });
    let (mut exit_layer, mut exit_scrim) = (false, false);
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
        let qs = &rt.core().paint.spatial.rigid.motion_quads;
        exit_layer |= qs.iter().any(|q| q.is_layer);
        exit_scrim |= qs.iter().any(|q| !q.is_layer);
    }
    assert!(exit_layer, "exiting Dialog should record a top-level animating layer quad");
    assert!(exit_scrim, "exiting Dialog should record a fading scrim rect quad");
}

#[test]
fn drawer_promotes_rigid_scope_on_enter_and_layer_quad_on_exit() {
    let mut rt = make_rt(Which::Drawer, (800.0, 600.0));
    rt.update(|s, _| {
        drop(s.drawer.open());
    });
    let (mut saw_rigid, mut saw_scrim) = (false, false);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
        let sp = &rt.core().paint.spatial;
        saw_rigid |= sp.rigid.scopes.iter().any(|r| r.offset_owned);
        saw_scrim |= sp.rigid.motion_quads.iter().any(|q| !q.is_layer);
    }
    assert!(
        saw_rigid,
        "entering Drawer should open an offset-owned RigidTranslate scope (entries={:?}, quads={:?})",
        rt.core().paint.spatial.entries.len(),
        rt.core().paint.spatial.rigid.motion_quads,
    );
    assert!(saw_scrim, "entering Drawer should record a fading scrim rect quad");

    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        drop(s.drawer.close());
    });
    let (mut exit_layer, mut exit_scrim) = (false, false);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
        let qs = &rt.core().paint.spatial.rigid.motion_quads;
        exit_layer |= qs.iter().any(|q| q.is_layer);
        exit_scrim |= qs.iter().any(|q| !q.is_layer);
    }
    assert!(exit_layer, "exiting Drawer should record a top-level animating layer quad (quads={:?}, active={})", rt.core().paint.spatial.rigid.motion_quads, rt.core().scene.store().active_len());
    assert!(exit_scrim, "exiting Drawer should record a fading scrim rect quad");
}

#[test]
fn sheet_promotes_rigid_scope_on_enter_and_layer_quad_on_exit() {
    // Narrow viewport forces bottom-sheet presentation rather than desktop dialog fallback.
    let mut rt = make_rt(Which::Sheet, (390.0, 844.0));
    rt.update(|s, _| {
        drop(s.sheet.open());
    });
    let (mut saw_rigid, mut saw_scrim) = (false, false);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
        let sp = &rt.core().paint.spatial;
        saw_rigid |= sp.rigid.scopes.iter().any(|r| r.offset_owned);
        saw_scrim |= sp.rigid.motion_quads.iter().any(|q| !q.is_layer);
    }
    assert!(
        saw_rigid,
        "entering Sheet should open an offset-owned RigidTranslate scope (entries={:?}, quads={:?})",
        rt.core().paint.spatial.entries.len(),
        rt.core().paint.spatial.rigid.motion_quads,
    );
    assert!(saw_scrim, "entering Sheet should record a fading scrim rect quad");

    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    rt.update(|s, _| {
        drop(s.sheet.close());
    });
    let (mut exit_layer, mut exit_scrim) = (false, false);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
        let qs = &rt.core().paint.spatial.rigid.motion_quads;
        exit_layer |= qs.iter().any(|q| q.is_layer);
        exit_scrim |= qs.iter().any(|q| !q.is_layer);
    }
    assert!(exit_layer, "exiting Sheet should record a top-level animating layer quad (quads={:?}, active={})", rt.core().paint.spatial.rigid.motion_quads, rt.core().scene.store().active_len());
    assert!(exit_scrim, "exiting Sheet should record a fading scrim rect quad");
}
