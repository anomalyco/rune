use rune::{Cursor, Cx, Env, Key, KeyEvent, Mods, Runtime, TouchPhase, col};

use super::*;

#[derive(Default)]
struct CursorApp {
    open: bool,
    modal: bool,
    movable: bool,
    header: bool,
    close_disabled: bool,
    clamp_x: Option<f32>,
    press_cursor: Option<Cursor>,
    disabled_cursor: Option<Cursor>,
    at: [f32; 2],
    moves: Vec<[f32; 2]>,
    closes: usize,
}

impl CursorApp {
    fn movable_open() -> Self {
        Self {
            open: true,
            modal: false,
            movable: true,
            header: true,
            ..Default::default()
        }
    }
}

fn view(s: &CursorApp, cx: &mut Cx<CursorApp>) -> El {
    if let Some(pc) = s.press_cursor {
        cx.press_cursor(pc);
    }
    if let Some(dc) = s.disabled_cursor {
        cx.disabled_cursor(dc);
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let clamp_x = s.clamp_x;
    let mut dlg = Dialog::new("cur", "Inspector")
        .description("Drag the header to reposition.")
        .open(s.open)
        .modal(s.modal)
        .header(s.header)
        .width(240.0)
        .fit()
        .close_disabled(s.close_disabled)
        .on_close(|s: &mut CursorApp| {
            s.closes += 1;
            s.open = false;
        })
        .child(col().key("body-content").w(200.0).h(60.0));
    if s.movable {
        dlg = dlg.movable(s.at, move |s: &mut CursorApp, at| {
            let next = match clamp_x {
                Some(limit) => [at[0].clamp(-limit, limit), at[1]],
                None => at,
            };
            s.at = next;
            s.moves.push(next);
        });
    }
    dlg.build(&k, &mut layer);
    crate::root(col().w_full().h_full(), layer)
}

fn mount(state: CursorApp) -> Runtime<CursorApp> {
    let mut rt = Runtime::new(state, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key}"))
        .rect
}

#[test]
fn movable_header_cursor_switches_grab_to_grabbing_and_restores_on_release_and_click() {
    // Non-movable baseline stays Default over both header and close button.
    let mut non_movable = mount(CursorApp { movable: false, ..CursorApp::movable_open() });
    let [nhx, nhy, _nhw, nhh] = rect_of(&non_movable, "header");
    non_movable.pointer_move(nhx + 24.0, nhy + nhh * 0.5);
    assert_eq!(non_movable.cursor(), Cursor::Default);
    let (ncx, ncy) = non_movable.find("close").expect("non-movable close");
    non_movable.pointer_move(ncx, ncy);
    assert_eq!(non_movable.cursor(), Cursor::Default);

    // Movable header shows Grab across title, description, and header padding; handle stays a11y-hidden.
    let mut rt = mount(CursorApp::movable_open());
    assert!(!rt.a11y_json().contains("header-drag"));
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    let (cx, cy) = rt.find("close").expect("close button");

    for (label, px, py) in [
        ("top-left padding", hx + 4.0, hy + 4.0),
        ("title row", hx + 24.0, cy),
        ("description area", hx + 24.0, hy + hh - 12.0),
    ] {
        rt.pointer_move(px, py);
        assert_eq!(rt.cursor(), Cursor::Grab, "{label} shows Grab");
    }

    // Pressing without moving switches Grab -> Grabbing and restores Grab on release without on_move.
    let start_x = hx + 24.0;
    rt.pointer_down(start_x, cy);
    rt.frame(0.016);
    assert_eq!(rt.cursor(), Cursor::Grabbing, "Phase::Down switches to Grabbing");
    assert!(rt.state.moves.is_empty(), "press alone does not fire on_move");
    rt.pointer_up(start_x, cy);
    rt.frame(0.032);
    assert_eq!(rt.cursor(), Cursor::Grab, "release over header without moving restores Grab");
    assert!(rt.state.moves.is_empty(), "click without moving does not fire on_move");

    // Dragging keeps Grabbing even when viewport clamping leaves the pointer outside or over close.
    rt.update(|s, _| s.clamp_x = Some(40.0));
    rt.frame(0.048);
    rt.pointer_down(start_x, cy);
    rt.frame(0.064);
    assert_eq!(rt.cursor(), Cursor::Grabbing);

    // Move far outside the clamped dialog.
    rt.pointer_move(580.0, cy);
    rt.frame(0.080);
    assert_eq!(rt.state.at, [40.0, 0.0]);
    assert_eq!(rt.cursor(), Cursor::Grabbing, "held drag keeps Grabbing outside dialog");

    // Move pointer directly over the clamped close button while drag stays held.
    let (clamped_cx, clamped_cy) = rt.find("close").expect("clamped close");
    assert!((clamped_cx - (cx + 40.0)).abs() < 0.5);
    assert!((clamped_cy - cy).abs() < 0.5);
    rt.pointer_move(clamped_cx, clamped_cy);
    rt.frame(0.096);
    assert_eq!(rt.state.at, [40.0, 0.0]);
    assert_eq!(rt.cursor(), Cursor::Grabbing, "held drag keeps Grabbing over close button");

    // Releasing over the close button ends drag without dismissing and restores normal button cursor.
    rt.pointer_up(clamped_cx, clamped_cy);
    rt.frame(0.112);
    assert!(rt.state.open, "releasing header drag over close button does not dismiss");
    assert_eq!(rt.state.closes, 0);
    assert_eq!(rt.cursor(), Cursor::Default, "release over close restores normal cursor");

    // Releasing outside the dialog restores Default, and hovering back over header restores Grab.
    let [hx2, _hy2, _hw2, _hh2] = rect_of(&rt, "header");
    rt.pointer_down(hx2 + 24.0, cy);
    rt.frame(0.128);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(580.0, 12.0);
    rt.frame(0.144);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_up(580.0, 12.0);
    rt.frame(0.160);
    assert_eq!(rt.cursor(), Cursor::Default, "release outside dialog restores Default");
    let [hx3, hy3, _hw3, hh3] = rect_of(&rt, "header");
    rt.pointer_move(hx3 + 24.0, hy3 + hh3 * 0.5);
    assert_eq!(rt.cursor(), Cursor::Grab, "re-entering header shows Grab");
}

#[test]
fn movable_header_cursor_resets_on_cancel_and_unmount() {
    let mut rt = mount(CursorApp::movable_open());
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    let grab_x = hx + 24.0;
    let grab_y = hy + hh * 0.5;

    // 1. Escape mid-press (no move) resets immediately to Grab over header.
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.016);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.032);
    assert!(rt.state.open, "Escape cancels drag without closing dialog");
    assert_eq!(rt.cursor(), Cursor::Grab, "Escape mid-press restores Grab");

    // 2. Escape mid-drag (after moving) resets offset and clears Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.048);
    rt.pointer_move(grab_x + 260.0, grab_y);
    rt.frame(0.064);
    assert_eq!(rt.state.at, [164.0, 0.0], "drag past right edge clamps to layer margin");
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.080);
    assert_eq!(rt.state.at, [0.0, 0.0]);
    assert!(rt.state.open);
    assert_ne!(rt.cursor(), Cursor::Grabbing);
    rt.pointer_move(520.0, grab_y);
    assert_eq!(rt.cursor(), Cursor::Default, "away from restored header shows Default");
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "over restored header shows Grab");

    // 3. Window focus loss mid-drag restores offset and clears Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.096);
    rt.pointer_move(grab_x + 50.0, grab_y + 20.0);
    rt.frame(0.112);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.window_focus(false);
    rt.frame(0.128);
    assert_eq!(rt.state.at, [0.0, 0.0]);
    rt.window_focus(true);
    rt.frame(0.144);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "focus loss clears Grabbing");

    // 4. Lost pointer capture (cancel_pointer) restores offset and clears Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.160);
    rt.pointer_move(grab_x - 40.0, grab_y + 15.0);
    rt.frame(0.176);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.cancel_pointer();
    rt.frame(0.192);
    assert_eq!(rt.state.at, [0.0, 0.0]);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "cancel_pointer clears Grabbing");

    // 5. Cancelled touch drag clears Grabbing for subsequent pointer hover.
    rt.touch(1, TouchPhase::Started, grab_x, grab_y, 0.20);
    rt.frame(0.216);
    rt.touch(1, TouchPhase::Moved, grab_x + 30.0, grab_y + 10.0, 0.22);
    rt.frame(0.232);
    rt.touch(1, TouchPhase::Cancelled, grab_x + 30.0, grab_y + 10.0, 0.24);
    rt.frame(0.248);
    assert_eq!(rt.state.at, [0.0, 0.0]);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "cancelled touch clears Grabbing");

    // 6. Closing and reopening dialog mid-drag never leaves stale Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.264);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.update(|s, _| s.open = false);
    rt.frame(0.280);
    rt.update(|s, _| s.open = true);
    rt.frame(0.296);
    rt.settle_all();
    rt.frame(0.312);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "reopened dialog starts with Grab");

    // 7. Turning movable off and back on mid-drag clears Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.328);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.update(|s, _| s.movable = false);
    rt.frame(0.344);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Default);
    rt.update(|s, _| s.movable = true);
    rt.frame(0.360);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "re-enabled movable starts with Grab");

    // 8. Hiding and restoring the header mid-drag clears Grabbing.
    rt.pointer_down(grab_x, grab_y);
    rt.frame(0.376);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    rt.update(|s, _| s.header = false);
    rt.frame(0.392);
    rt.update(|s, _| s.header = true);
    rt.frame(0.408);
    rt.pointer_move(grab_x, grab_y);
    assert_eq!(rt.cursor(), Cursor::Grab, "restored header starts with Grab");
}

#[test]
fn movable_close_button_keeps_normal_cursor_and_respects_cx_defaults() {
    let mut rt = mount(CursorApp::movable_open());
    let [hx, hy, _hw, hh] = rect_of(&rt, "header");
    let (cx, cy) = rt.find("close").expect("close button");

    // Default (no press_cursor / disabled_cursor): enabled and disabled close both show Default.
    rt.pointer_move(hx + 24.0, hy + hh * 0.5);
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::Default, "enabled close does not inherit Grab");
    assert_ne!(rt.cursor(), Cursor::Grab);
    assert_ne!(rt.cursor(), Cursor::Grabbing);

    rt.update(|s, _| s.close_disabled = true);
    rt.frame(0.016);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::Default, "disabled close does not inherit Grab");

    // With Cx::press_cursor(Pointer): enabled close shows Pointer; disabled close stays Default.
    rt.update(|s, _| {
        s.press_cursor = Some(Cursor::Pointer);
        s.close_disabled = false;
    });
    rt.frame(0.032);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::Pointer, "enabled close honors Cx::press_cursor");
    rt.pointer_move(hx + 24.0, hy + hh * 0.5);
    assert_eq!(rt.cursor(), Cursor::Grab, "header still shows Grab beside press_cursor close");

    rt.update(|s, _| s.close_disabled = true);
    rt.frame(0.048);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::Default, "disabled close shows Default under press_cursor alone");

    // With Cx::disabled_cursor(NotAllowed): disabled close shows NotAllowed and never drags.
    rt.update(|s, _| s.disabled_cursor = Some(Cursor::NotAllowed));
    rt.frame(0.064);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::NotAllowed, "disabled close honors Cx::disabled_cursor");
    rt.pointer_down(cx, cy);
    rt.frame(0.080);
    assert_ne!(rt.cursor(), Cursor::Grabbing, "pressing disabled close does not switch to Grabbing");
    rt.pointer_move(cx + 30.0, cy + 15.0);
    rt.frame(0.096);
    assert_ne!(rt.cursor(), Cursor::Grabbing);
    assert!(rt.state.moves.is_empty(), "dragging disabled close does not move dialog");
    rt.pointer_up(cx + 30.0, cy + 15.0);
    rt.frame(0.112);
    assert!(rt.state.open);

    // Pressing and clicking enabled close dismisses without dragging or showing Grabbing.
    rt.update(|s, _| s.close_disabled = false);
    rt.frame(0.128);
    rt.pointer_move(cx, cy);
    assert_eq!(rt.cursor(), Cursor::Pointer);
    rt.pointer_down(cx, cy);
    rt.frame(0.144);
    assert_eq!(rt.cursor(), Cursor::Pointer, "pressing enabled close keeps button cursor");
    assert!(rt.state.moves.is_empty());
    rt.pointer_up(cx, cy);
    rt.frame(0.160);
    assert!(!rt.state.open, "clicking close dismisses movable dialog");
    assert_eq!(rt.state.closes, 1);
    assert!(rt.state.moves.is_empty(), "clicking close does not fire on_move");
}

#[test]
fn movable_drag_cursor_isolated_between_sibling_dialogs() {
    #[derive(Default)]
    struct PairApp {
        drags: RefCell<Option<Rc<RefCell<ActiveDrags>>>>,
        at_a: [f32; 2],
        at_b: [f32; 2],
    }

    fn pair_view(s: &PairApp, _: &mut Cx<PairApp>) -> El {
        *s.drags.borrow_mut() = Some(active_drags());
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("a", "First")
            .open(true)
            .modal(false)
            .width(180.0)
            .fit()
            .movable(s.at_a, |s: &mut PairApp, at| s.at_a = at)
            .child(col().w(140.0).h(40.0))
            .build(&k, &mut layer);
        Dialog::new("b", "Second")
            .open(true)
            .modal(false)
            .width(180.0)
            .fit()
            .movable(s.at_b, |s: &mut PairApp, at| s.at_b = at)
            .child(col().w(140.0).h(40.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        PairApp { drags: RefCell::new(None), at_a: [-140.0, 0.0], at_b: [140.0, 0.0] },
        pair_view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    let drags = rt.state.drags.borrow().clone().expect("runtime drags slot");
    assert!(!is_dragging(&drags, "a"));
    assert!(!is_dragging(&drags, "b"));

    let header_a = rt
        .elements()
        .into_iter()
        .find(|e| e.path.contains("a-dialog") && e.key.as_deref() == Some("header"))
        .expect("dialog a header")
        .rect;
    let header_b = rt
        .elements()
        .into_iter()
        .find(|e| e.path.contains("b-dialog") && e.key.as_deref() == Some("header"))
        .expect("dialog b header")
        .rect;
    let (ax, ay) = (header_a[0] + 24.0, header_a[1] + header_a[3] * 0.5);
    let (bx, by) = (header_b[0] + 24.0, header_b[1] + header_b[3] * 0.5);

    rt.pointer_down(ax, ay);
    rt.frame(0.016);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    assert!(is_dragging(&drags, "a"), "dialog a marked dragging");
    assert!(!is_dragging(&drags, "b"), "dialog b not marked dragging");

    rt.pointer_up(ax, ay);
    rt.frame(0.032);
    assert_eq!(rt.cursor(), Cursor::Grab);
    assert!(!is_dragging(&drags, "a"), "dialog a drag cleared on release");
    assert!(!is_dragging(&drags, "b"));

    rt.pointer_move(bx, by);
    assert_eq!(rt.cursor(), Cursor::Grab, "dialog b header stays Grab");

    // Dropping the runtime mid-drag releases its active-drag store immediately.
    let weak = Rc::downgrade(&drags);
    drop(drags);
    rt.pointer_down(ax, ay);
    rt.frame(0.016);
    assert_eq!(rt.cursor(), Cursor::Grabbing);
    drop(rt);
    assert!(weak.upgrade().is_none(), "ActiveDrags must drop with its Runtime even mid-drag");
}
