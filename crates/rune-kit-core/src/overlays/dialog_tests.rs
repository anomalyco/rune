use rune::{Color, Cx, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, col, el, text};

use super::*;
use crate::Button;

#[derive(Default)]
struct App {
    open: bool,
    shown: bool,
    variant: Option<IconButtonVariant>,
    disabled: bool,
    label: Option<&'static str>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let mut dlg = Dialog::new("d", "Delete “Notes”?")
        .open(s.open)
        .close_button(s.shown)
        .close_disabled(s.disabled)
        .on_close(|s: &mut App| s.open = false)
        .child(col().w(200.0).h(40.0));
    if let Some(variant) = s.variant {
        dlg = dlg.close_variant(variant);
    }
    if let Some(label) = s.label {
        dlg = dlg.close_label(label);
    }
    dlg.build(&k, &mut layer);
    crate::root(col().w_full().h_full(), layer)
}

fn close_button_shown(rt: &Runtime<App>) -> bool {
    rt.elements().into_iter().any(|e| e.key.as_deref() == Some("close"))
}

#[test]
fn close_button_false_leaves_out_the_x_and_escape_still_closes() {
    let mut rt = Runtime::new(App { open: true, shown: true, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(close_button_shown(&rt), "the default shows it");

    let mut rt = Runtime::new(App { open: true, shown: false, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!close_button_shown(&rt), "close_button(false) leaves it out");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0);
    assert!(!rt.state.open, "Escape still requests dismissal");
}

#[test]
fn close_variant_defaults_to_ghost_and_supports_danger_with_label_and_disabled() {
    let k = Kit::neutral(true);

    // Default (no close_variant call): Ghost look is unchanged.
    let mut rt = Runtime::new(App { open: true, shown: true, ..App::default() }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("close button");
    let icon = els.iter().find(|e| e.path == format!("{}/icon", close.path)).expect("close icon");
    assert_eq!(close.fill, Color::TRANSPARENT, "default close button stays Ghost (transparent)");
    assert_eq!(icon.text_color, Some(k.c.text_base));
    assert!(rt.presented_pose(&close.path).unwrap().shadows().is_empty());

    // Danger variant with custom close_label paints danger tokens and closes on click.
    let mut rt = Runtime::new(
        App { open: true, shown: true, variant: Some(IconButtonVariant::Danger), disabled: false, label: Some("Discard") },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("danger close button");
    let icon = els.iter().find(|e| e.path == format!("{}/icon", close.path)).expect("danger close icon");
    let pose = rt.presented_pose(&close.path).unwrap();
    let shadows = pose.shadows();
    assert_eq!(close.fill, k.c.danger.bg);
    assert_eq!(icon.text_color, Some(k.c.danger.fg));
    assert_eq!(close.label.as_deref(), Some("Discard"));
    assert_eq!(close.layer_opacity, 1.0);
    assert!(close.focusable);
    assert_eq!(shadows.len(), 1);
    assert!(shadows[0].inset && shadows[0].spread == 1.0 && shadows[0].color == k.c.danger.border);

    let (cx, cy) = rt.find("close").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert!(!rt.state.open, "danger close button still invokes on_close");

    // close_disabled(true) keeps the danger styling dimmed and blocks dismissal.
    let mut rt = Runtime::new(
        App { open: true, shown: true, variant: Some(IconButtonVariant::Danger), disabled: true, label: Some("Discard") },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let els = rt.elements();
    let close = els.iter().find(|e| e.key.as_deref() == Some("close")).expect("disabled danger close button");
    assert_eq!(close.fill, k.c.danger.bg);
    assert_eq!(close.layer_opacity, 0.5);
    assert!(!close.focusable);
    let (cx, cy) = rt.find("close").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.016);
    assert!(rt.state.open, "disabled danger close button does not close");

    // close_button(false) still omits the button even when close_variant is set.
    let mut rt = Runtime::new(
        App { open: true, shown: false, variant: Some(IconButtonVariant::Danger), disabled: false, label: None },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!close_button_shown(&rt));
}

#[test]
fn non_modal_leaves_background_interactive_without_scrim_and_blocks_panel_passthrough() {
    use rune::el;

    #[derive(Default)]
    struct CanvasApp {
        open: bool,
        modal: bool,
        bg_clicks: u32,
        bg_wheels: u32,
        bg_drags: u32,
        body_clicks: u32,
    }

    fn view(s: &CanvasApp, _: &mut Cx<CanvasApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("issues", "Import issues")
            .description("Click geometry behind this panel")
            .open(s.open)
            .modal(s.modal)
            .click_outside(true)
            .width(200.0)
            .fit()
            .on_close(|s: &mut CanvasApp| s.open = false)
            .child(
                col().w(160.0).h(60.0).child(
                    el().key("dlg-action")
                        .label("Apply")
                        .size(80.0, 24.0)
                        .focusable(true)
                        .on_press(|s: &mut CanvasApp| s.body_clicks += 1),
                ),
            )
            .build(&k, &mut layer);

        // Background fills the window with a canvas (wheel + drag) and a button in the top-left
        // corner (outside the centred dialog) plus a button behind the centred dialog.
        let bg = col()
            .key("bg-canvas")
            .w_full()
            .h_full()
            .on_wheel(|s: &mut CanvasApp, _, _| {
                s.bg_wheels += 1;
                true
            })
            .on_drag(|s: &mut CanvasApp, d, _| {
                if d.phase == rune::Phase::Move {
                    s.bg_drags += 1;
                }
            })
            .child(
                el().key("bg-corner-btn")
                    .role("button")
                    .label("Pan tool")
                    .absolute(8.0, 8.0)
                    .size(80.0, 32.0)
                    .focusable(true)
                    .on_press(|s: &mut CanvasApp| s.bg_clicks += 1),
            )
            .child(
                el().key("bg-behind-btn")
                    .role("button")
                    .label("Behind dialog")
                    .absolute(200.0, 150.0)
                    .size(160.0, 100.0)
                    .on_press(|s: &mut CanvasApp| s.bg_clicks += 1),
            );
        crate::root(bg, layer)
    }

    // Default modal=true mounts scrim, hides background from a11y, and marks dialog modal.
    let mut modal_rt = Runtime::new(
        CanvasApp { open: true, modal: true, ..Default::default() },
        view,
        (560.0, 400.0),
        Env::new(true, 1.0),
    );
    modal_rt.frame(0.0);
    assert!(modal_rt.elements().iter().any(|e| e.key.as_deref() == Some("issues-scrim")));
    let modal_a11y = modal_rt.accessibility_json().to_string();
    assert!(modal_a11y.contains("\"modal\""), "modal dialog advertises modal state: {modal_a11y}");
    assert!(!modal_a11y.contains("Pan tool"), "modal dialog hides background from a11y: {modal_a11y}");

    // Non-modal: no scrim, background stays interactive and exposed in a11y.
    let mut rt = Runtime::new(
        CanvasApp { open: true, modal: false, ..Default::default() },
        view,
        (560.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("issues-scrim")),
        "non-modal dialog must not mount a scrim"
    );

    // Accessibility: role dialog, NOT modal, and background button stays in the a11y tree.
    let a11y = rt.accessibility_json().to_string();
    assert!(a11y.contains("\"dialog\""), "non-modal dialog keeps dialog role: {a11y}");
    assert!(a11y.contains("Import issues"), "non-modal dialog keeps its label: {a11y}");
    assert!(!a11y.contains("\"modal\""), "non-modal dialog must not set modal state: {a11y}");
    assert!(a11y.contains("Pan tool"), "background button stays in a11y tree: {a11y}");

    // Clicking outside interacts with the background button and leaves the dialog open.
    let (bx, by) = rt.find("bg-corner-btn").expect("background corner button");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    assert!(rt.state.open, "clicking outside leaves non-modal dialog open");
    assert_eq!(rt.state.bg_clicks, 1, "background button receives click");

    // Wheeling and dragging outside reach the background canvas.
    rt.wheel_event(rune::WheelEvent::new(0.0, -30.0).at(20.0, 360.0));
    rt.frame(0.032);
    assert_eq!(rt.state.bg_wheels, 1, "wheel outside reaches background canvas");
    rt.pointer_down(20.0, 360.0);
    rt.pointer_move(60.0, 360.0);
    rt.pointer_up(60.0, 360.0);
    rt.frame(1.0);
    assert!(rt.state.bg_drags >= 1, "drag outside reaches background canvas");
    assert!(rt.state.open);

    // Clicking and wheeling over the dialog panel itself must NOT leak through to background.
    let ([px, py, pw, ph], _) = rt.presented("issues-dialog").expect("dialog rect");
    let blank_x = px + pw - 12.0;
    let blank_y = py + ph - 12.0;
    let clicks_before = rt.state.bg_clicks;
    let wheels_before = rt.state.bg_wheels;
    rt.pointer_down(blank_x, blank_y);
    rt.pointer_up(blank_x, blank_y);
    rt.wheel_event(rune::WheelEvent::new(0.0, -24.0).at(blank_x, blank_y));
    rt.frame(1.016);
    assert_eq!(rt.state.bg_clicks, clicks_before, "click on non-modal panel must not hit background");
    assert_eq!(rt.state.bg_wheels, wheels_before, "wheel on non-modal panel must not hit background");

    // Controls inside the dialog still work.
    let (ax, ay) = rt.find("dlg-action").expect("dialog action button");
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    rt.frame(0.080);
    assert_eq!(rt.state.body_clicks, 1);
}

#[test]
fn non_modal_escape_respects_builder_order_close_disabled_and_stacking() {
    use rune::el;

    #[derive(Default)]
    struct StackApp {
        first: bool,
        second: bool,
        top_modal: bool,
        close_first_order: bool,
        close_disabled: bool,
        with_on_close: bool,
        bg_clicks: u32,
    }

    fn view(s: &StackApp, _: &mut Cx<StackApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut d1 = Dialog::new("first", "First").open(s.first).width(220.0).fit();
        if s.close_first_order {
            if s.with_on_close {
                d1 = d1.on_close(|s: &mut StackApp| s.first = false);
            }
            d1 = d1.close_disabled(s.close_disabled).modal(false);
        } else {
            d1 = d1.modal(false).close_disabled(s.close_disabled);
            if s.with_on_close {
                d1 = d1.on_close(|s: &mut StackApp| s.first = false);
            }
        }
        d1.child(col().w(160.0).h(32.0)).build(&k, &mut layer);

        Dialog::new("second", "Second")
            .open(s.second)
            .modal(false)
            .width(220.0)
            .fit()
            .on_close(|s: &mut StackApp| s.second = false)
            .child(col().w(160.0).h(32.0))
            .build(&k, &mut layer);

        Dialog::new("top-modal", "Confirm")
            .open(s.top_modal)
            .width(220.0)
            .fit()
            .on_close(|s: &mut StackApp| s.top_modal = false)
            .child(col().w(160.0).h(32.0))
            .build(&k, &mut layer);

        let bg = col().w_full().h_full().child(
            el().key("bg")
                .absolute(8.0, 8.0)
                .size(60.0, 30.0)
                .on_press(|s: &mut StackApp| s.bg_clicks += 1),
        );
        crate::root(bg, layer)
    }

    // Both builder orders (on_close before modal(false) and modal(false) before on_close) close on Escape.
    for close_first_order in [false, true] {
        let mut rt = Runtime::new(
            StackApp { first: true, with_on_close: true, close_first_order, ..Default::default() },
            view,
            (480.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(0.016);
        assert!(!rt.state.first, "Escape closes non-modal dialog (close_first_order={close_first_order})");
    }

    // close_disabled(true) with modal(false) ignores Escape AND still leaves background live.
    let mut rt = Runtime::new(
        StackApp { first: true, with_on_close: true, close_disabled: true, ..Default::default() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.016);
    assert!(rt.state.first, "close_disabled blocks Escape on non-modal dialog");
    let (bx, by) = rt.find("bg").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.032);
    assert_eq!(rt.state.bg_clicks, 1, "close_disabled non-modal dialog still leaves background live");

    // Without on_close, modal(false) omits close button, ignores Escape, and keeps background live.
    let mut rt = Runtime::new(
        StackApp { first: true, with_on_close: false, ..Default::default() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("close")));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.016);
    assert!(rt.state.first);
    let (bx, by) = rt.find("bg").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.032);
    assert_eq!(rt.state.bg_clicks, 1);

    // Stacking: modal on top closes first on Escape, then topmost non-modal, then lower non-modal.
    let mut rt = Runtime::new(
        StackApp { first: true, second: true, top_modal: true, with_on_close: true, ..Default::default() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.016);
    assert!(!rt.state.top_modal && rt.state.second && rt.state.first, "modal closes first");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.032);
    assert!(!rt.state.second && rt.state.first, "topmost non-modal closes next");
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.048);
    assert!(!rt.state.first, "lower non-modal closes last");
}

#[test]
fn movable_draws_at_offset_sanitizes_non_finite_and_drags_instantly_from_header() {
    #[derive(Default)]
    struct MoveApp {
        open: bool,
        movable: bool,
        close_disabled: bool,
        at: [f32; 2],
        moves: Vec<[f32; 2]>,
    }

    fn view(s: &MoveApp, _: &mut Cx<MoveApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let mut dlg = Dialog::new("m", "Inspector")
            .open(s.open)
            .modal(false)
            .close_disabled(s.close_disabled)
            .width(240.0)
            .fit()
            .on_close(|s: &mut MoveApp| s.open = false)
            .child(col().key("content").w(200.0).h(80.0));
        if s.movable {
            dlg = dlg.movable(s.at, |s: &mut MoveApp, at| {
                s.at = at;
                s.moves.push(at);
            });
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    // Measure centred baseline (non-movable): header cursor is Default.
    let mut base_rt = Runtime::new(
        MoveApp { open: true, movable: false, ..Default::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    base_rt.frame(0.0);
    base_rt.settle_all();
    base_rt.frame(0.0);
    let (base_rect, _) = base_rt.presented("m-dialog").expect("centred panel");
    let (hx, hy) = base_rt.find("header").expect("header");
    base_rt.pointer_move(hx, hy);
    assert_eq!(base_rt.cursor(), rune::Cursor::Default, "non-movable header uses default cursor");

    // Non-finite offset components sanitize to 0.0 (panel sits at centred place).
    let mut nan_rt = Runtime::new(
        MoveApp { open: true, movable: true, at: [f32::NAN, f32::INFINITY], ..Default::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    nan_rt.frame(0.0);
    nan_rt.settle_all();
    nan_rt.frame(0.0);
    let (nan_rect, _) = nan_rt.presented("m-dialog").expect("sanitized panel");
    assert!((nan_rect[0] - base_rect[0]).abs() < 0.5 && (nan_rect[1] - base_rect[1]).abs() < 0.5);

    // Non-zero initial offset shifts panel by exactly [30, -20]; header shows Grab cursor.
    let mut rt = Runtime::new(
        MoveApp { open: true, movable: true, at: [30.0, -20.0], ..Default::default() },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let (r0, _) = rt.presented("m-dialog").expect("offset panel");
    assert!((r0[0] - (base_rect[0] + 30.0)).abs() < 0.5, "x shifted by +30: {r0:?} vs {base_rect:?}");
    assert!((r0[1] - (base_rect[1] - 20.0)).abs() < 0.5, "y shifted by -20: {r0:?} vs {base_rect:?}");

    let (hx, hy) = rt.find("header").expect("movable header");
    rt.pointer_move(hx, hy);
    assert_eq!(rt.cursor(), rune::Cursor::Grab, "movable header shows Grab cursor");

    // Dragging the header moves the panel by [start + travel] and lands on the very next frame (no spring).
    rt.pointer_down(hx, hy);
    rt.frame(0.016);
    assert!(rt.state.moves.is_empty(), "press alone does not fire on_move");
    rt.pointer_move(hx + 45.0, hy + 25.0);
    rt.frame(0.032);
    assert_eq!(rt.state.at, [75.0, 5.0]);
    let (r1, _) = rt.presented("m-dialog").expect("moved panel");
    assert!((r1[0] - (base_rect[0] + 75.0)).abs() < 0.5, "panel x lands immediately: {r1:?}");
    assert!((r1[1] - (base_rect[1] + 5.0)).abs() < 0.5, "panel y lands immediately: {r1:?}");
    rt.pointer_up(hx + 45.0, hy + 25.0);
    rt.frame(0.048);
    assert_eq!(rt.state.at, [75.0, 5.0]);

    // Dragging the body must NOT move the dialog.
    let (bx, by) = rt.find("content").expect("body content");
    let moves_before = rt.state.moves.len();
    rt.pointer_down(bx, by);
    rt.pointer_move(bx + 40.0, by + 30.0);
    rt.pointer_up(bx + 40.0, by + 30.0);
    rt.frame(0.064);
    assert_eq!(rt.state.moves.len(), moves_before, "dragging body does not fire on_move");
    assert_eq!(rt.state.at, [75.0, 5.0]);

    // Dragging a disabled close button does NOT move the dialog.
    rt.update(|s, _| s.close_disabled = true);
    rt.frame(0.080);
    let (cx, cy) = rt.find("close").expect("disabled close");
    let moves_before = rt.state.moves.len();
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx + 30.0, cy + 20.0);
    rt.pointer_up(cx + 30.0, cy + 20.0);
    rt.frame(0.096);
    assert_eq!(rt.state.moves.len(), moves_before, "disabled close button must not start header drag");
    assert!(rt.state.open);

    // Clicking the enabled close button closes without calling on_move.
    rt.update(|s, _| s.close_disabled = false);
    rt.frame(0.112);
    let (cx, cy) = rt.find("close").expect("enabled close");
    let moves_before = rt.state.moves.len();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.128);
    assert!(!rt.state.open, "close button dismisses movable dialog");
    assert_eq!(rt.state.moves.len(), moves_before, "close button click does not fire on_move");
}

#[test]
fn movable_cancel_restores_start_offset_for_escape_focus_loss_and_touch() {
    use rune::TouchPhase;

    #[derive(Default)]
    struct CancelApp {
        open: bool,
        at: [f32; 2],
    }

    fn view(s: &CancelApp, _: &mut Cx<CancelApp>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("c", "Layers")
            .open(s.open)
            .modal(false)
            .width(220.0)
            .fit()
            .movable(s.at, |s: &mut CancelApp, at| s.at = at)
            .on_close(|s: &mut CancelApp| s.open = false)
            .child(col().w(180.0).h(50.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    let mut rt = Runtime::new(
        CancelApp { open: true, at: [20.0, -10.0] },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);

    // Escape mid-drag restores [20, -10] and keeps the dialog open.
    let (hx, hy) = rt.find("header").expect("header");
    rt.pointer_down(hx, hy);
    rt.frame(0.016);
    rt.pointer_move(hx + 60.0, hy + 40.0);
    rt.frame(0.032);
    assert_eq!(rt.state.at, [80.0, 30.0]);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.048);
    assert_eq!(rt.state.at, [20.0, -10.0], "Escape cancels drag and restores starting offset");
    assert!(rt.state.open, "Escape cancelling a drag does not close the dialog");

    // Window focus loss mid-drag restores [20, -10].
    let (hx, hy) = rt.find("header").expect("header after restore");
    rt.pointer_down(hx, hy);
    rt.frame(0.064);
    rt.pointer_move(hx - 35.0, hy + 25.0);
    rt.frame(0.080);
    assert_eq!(rt.state.at, [-15.0, 15.0]);
    rt.window_focus(false);
    rt.frame(0.096);
    assert_eq!(rt.state.at, [20.0, -10.0], "window focus loss restores starting offset");
    rt.window_focus(true);
    rt.frame(0.112);

    // Touch drag moves the dialog, and TouchPhase::Cancelled restores the starting offset.
    let (hx, hy) = rt.find("header").expect("header for touch");
    rt.touch(1, TouchPhase::Started, hx, hy, 0.20);
    rt.frame(0.216);
    rt.touch(1, TouchPhase::Moved, hx + 50.0, hy + 30.0, 0.22);
    rt.frame(0.232);
    assert_eq!(rt.state.at, [70.0, 20.0], "touch drag moves dialog");
    rt.touch(1, TouchPhase::Ended, hx + 50.0, hy + 30.0, 0.24);
    rt.frame(0.248);
    assert_eq!(rt.state.at, [70.0, 20.0]);

    let (hx, hy) = rt.find("header").expect("header for cancelled touch");
    rt.touch(2, TouchPhase::Started, hx, hy, 0.30);
    rt.frame(0.316);
    rt.touch(2, TouchPhase::Moved, hx - 40.0, hy - 20.0, 0.32);
    rt.frame(0.332);
    assert_eq!(rt.state.at, [30.0, 0.0]);
    rt.touch(2, TouchPhase::Cancelled, hx - 40.0, hy - 20.0, 0.34);
    rt.frame(0.348);
    assert_eq!(rt.state.at, [70.0, 20.0], "cancelled touch restores drag start offset");

    // A second Escape (with no drag held) closes the dialog.
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(0.364);
    assert!(!rt.state.open, "Escape without an active drag closes the dialog");
}

#[test]
fn movable_supports_app_viewport_clamping_and_works_on_modal_dialogs() {
    #[derive(Default)]
    struct ClampModalApp {
        open: bool,
        modal: bool,
        at: [f32; 2],
    }

    fn view(s: &ClampModalApp, cx: &mut Cx<ClampModalApp>) -> El {
        let k = Kit::neutral(true);
        let (vw, vh) = cx.window_size();
        // Clamp so the 200x120 panel stays within 16pt viewport margins.
        let max_x = ((vw - 200.0) * 0.5 - 16.0).max(0.0);
        let max_y = ((vh - 120.0) * 0.5 - 16.0).max(0.0);
        let mut layer = Vec::new();
        Dialog::new("cm", "Layer settings")
            .open(s.open)
            .modal(s.modal)
            .width(200.0)
            .fit()
            .movable(s.at, move |s: &mut ClampModalApp, at| {
                s.at = [at[0].clamp(-max_x, max_x), at[1].clamp(-max_y, max_y)];
            })
            .on_close(|s: &mut ClampModalApp| s.open = false)
            .child(col().w(160.0).h(50.0))
            .build(&k, &mut layer);
        crate::root(col().w_full().h_full(), layer)
    }

    // Clamping inside on_move: dragging past the viewport edge clamps cleanly, and dragging back
    // stays anchored to the press origin without slipping.
    let mut rt = Runtime::new(
        ClampModalApp { open: true, modal: false, at: [0.0, 0.0] },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    let (hx, hy) = rt.find("header").unwrap();
    rt.pointer_down(hx, hy);
    rt.frame(0.016);
    rt.pointer_move(hx + 300.0, hy + 250.0);
    rt.frame(0.032);
    assert_eq!(rt.state.at, [184.0, 124.0], "offset clamped to viewport bounds");
    // Pull back to +100, +40 from press origin: must track exact press origin, not clamped edge.
    rt.pointer_move(hx + 100.0, hy + 40.0);
    rt.frame(0.048);
    assert_eq!(rt.state.at, [100.0, 40.0], "dragging back from clamp tracks press origin cleanly");
    rt.pointer_up(hx + 100.0, hy + 40.0);
    rt.frame(0.064);

    // Works on a modal dialog too: drag shifts the modal panel, clicking inside the moved panel
    // keeps it open, and clicking the old centred position (now outside) dismisses it.
    let mut modal_rt = Runtime::new(
        ClampModalApp { open: true, modal: true, at: [0.0, 0.0] },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
    );
    modal_rt.frame(0.0);
    modal_rt.settle_all();
    modal_rt.frame(0.0);
    let (orig_rect, _) = modal_rt.presented("cm-dialog").expect("modal panel at centre");
    let orig_left_x = orig_rect[0] + 12.0;
    let orig_mid_y = orig_rect[1] + orig_rect[3] * 0.5;

    let (hx, hy) = modal_rt.find("header").expect("modal header");
    modal_rt.pointer_down(hx, hy);
    modal_rt.frame(0.016);
    modal_rt.pointer_move(hx + 180.0, hy);
    modal_rt.frame(0.032);
    modal_rt.pointer_up(hx + 180.0, hy);
    modal_rt.frame(0.048);
    assert_eq!(modal_rt.state.at, [180.0, 0.0]);
    assert!(modal_rt.state.open);

    // Clicking inside the moved modal panel keeps it open.
    let (moved_rect, _) = modal_rt.presented("cm-dialog").expect("moved modal panel");
    modal_rt.pointer_down(moved_rect[0] + moved_rect[2] * 0.5, moved_rect[1] + moved_rect[3] * 0.5);
    modal_rt.pointer_up(moved_rect[0] + moved_rect[2] * 0.5, moved_rect[1] + moved_rect[3] * 0.5);
    modal_rt.frame(0.064);
    assert!(modal_rt.state.open, "clicking inside moved modal panel keeps it open");

    // Clicking where the left edge of the modal USED to be (now outside) dismisses it.
    modal_rt.pointer_down(orig_left_x, orig_mid_y);
    modal_rt.pointer_up(orig_left_x, orig_mid_y);
    modal_rt.frame(0.080);
    assert!(!modal_rt.state.open, "clicking old centred spot outside moved modal dismisses it");
}

#[test]
fn height_fixes_panel_clamps_to_viewport_scrolls_body_and_is_mutually_exclusive_with_fit() {
    #[derive(Clone, Copy)]
    enum Mode { Default, Fixed(f32), FitThenFixed(f32), FixedThenFit(f32), FitThenNonFinite(f32), DefaultThenNonFinite(f32) }

    fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let child = match *mode {
            Mode::Fixed(_) | Mode::FitThenFixed(_) => col()
                .key("list").w_full().grow(1.0).shrink().min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .children((0..60).map(|i| el().key(format!("row-{i}")).w_full().h(20.0).child(text(format!("Row {i}"))))),
            _ => el().key("content").w_full().h(100.0),
        };
        let mut dlg = Dialog::new("browser", "Knowledge browser")
            .width(680.0).open(true).on_close(|_: &mut Mode| {}).child(child);
        dlg = match *mode {
            Mode::Default => dlg,
            Mode::Fixed(h) | Mode::DefaultThenNonFinite(h) => dlg.height(h),
            Mode::FitThenFixed(h) | Mode::FitThenNonFinite(h) => dlg.fit().height(h),
            Mode::FixedThenFit(h) => dlg.height(h).fit(),
        };
        dlg.build(&k, &mut layer);
        crate::root(el().w_full().h_full(), layer)
    }

    let run = |mode: Mode, size: (f32, f32)| {
        let mut rt = Runtime::new(mode, view, size, Env::new(true, 1.0));
        rt.frame(0.0); rt.settle_all(); rt.frame(0.0);
        rt
    };
    let rect_of = |rt: &Runtime<Mode>, key: &str| {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap().rect
    };

    // Default stays 368 pt tall.
    assert_eq!(rect_of(&run(Mode::Default, (1000.0, 800.0)), "browser-dialog")[3], 368.0);

    // Explicit width(680).height(520) fixes panel height, body fills remainder, and list scrolls.
    let mut rt = run(Mode::Fixed(520.0), (1000.0, 800.0));
    let (panel, header, body, list) = (
        rect_of(&rt, "browser-dialog"), rect_of(&rt, "header"), rect_of(&rt, "body"), rect_of(&rt, "list"),
    );
    assert_eq!((panel[2], panel[3]), (680.0, 520.0));
    assert!((body[1] - (header[1] + header[3])).abs() < 0.5);
    assert!((body[3] - (panel[3] - header[3])).abs() < 0.5);
    assert!((list[3] - body[3]).abs() < 0.5);

    let before_y = rect_of(&rt, "row-0")[1];
    rt.wheel(list[0] + list[2] / 2.0, list[1] + list[3] / 2.0, -120.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    let after_y = rect_of(&rt, "row-0")[1];
    assert!(after_y < before_y - 10.0, "scrollable body inside fixed-height dialog scrolls: {before_y} -> {after_y}");

    // Short window clamps explicit height(520) to viewport height less the 16 pt margin.
    let rt_short = run(Mode::Fixed(520.0), (1000.0, 400.0));
    let (panel_s, header_s, body_s) = (rect_of(&rt_short, "browser-dialog"), rect_of(&rt_short, "header"), rect_of(&rt_short, "body"));
    assert!((panel_s[3] - (400.0 - 32.0)).abs() < 0.5, "clamped panel height: {panel_s:?}");
    assert!(panel_s[1] >= 16.0 - 0.5 && panel_s[1] + panel_s[3] <= 400.0 - 16.0 + 0.5);
    assert!((body_s[3] - (panel_s[3] - header_s[3])).abs() < 0.5);

    // fit().height(520) uses 520; height(520).fit() fits header + 100 pt body (last call wins).
    assert_eq!(rect_of(&run(Mode::FitThenFixed(520.0), (1000.0, 800.0)), "browser-dialog")[3], 520.0);
    let rt_fixed_then_fit = run(Mode::FixedThenFit(520.0), (1000.0, 800.0));
    let expected_fit_h = rect_of(&rt_fixed_then_fit, "header")[3] + 100.0;
    assert_eq!(rect_of(&rt_fixed_then_fit, "browser-dialog")[3], expected_fit_h);
    assert!(expected_fit_h < 368.0);

    // Non-finite heights are ignored; negative heights clamp to 0.0.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(rect_of(&run(Mode::DefaultThenNonFinite(bad), (1000.0, 800.0)), "browser-dialog")[3], 368.0);
        assert_eq!(rect_of(&run(Mode::FitThenNonFinite(bad), (1000.0, 800.0)), "browser-dialog")[3], expected_fit_h);
    }
    assert_eq!(rect_of(&run(Mode::Fixed(-20.0), (1000.0, 800.0)), "browser-dialog")[3], 0.0);
}

#[test]
fn header_false_omits_chrome_while_preserving_a11y_modal_trap_dismissal_and_sizing() {
    struct Local {
        open: bool,
        modal: bool,
        header: bool,
        restore_header: bool,
        fit: bool,
        height: Option<f32>,
        offset: Option<[f32; 2]>,
        click_outside: bool,
        close_disabled: bool,
        behind_clicks: usize,
        confirm_clicks: usize,
    }
    impl Default for Local {
        fn default() -> Self {
            Self {
                open: true,
                modal: true,
                header: false,
                restore_header: false,
                fit: false,
                height: None,
                offset: None,
                click_outside: true,
                close_disabled: false,
                behind_clicks: 0,
                confirm_clicks: 0,
            }
        }
    }

    fn view(s: &Local, _: &mut Cx<Local>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let behind = Button::new("Behind")
            .on_press(|s: &mut Local| s.behind_clicks += 1)
            .build(&k)
            .key("behind");
        let mut dlg = Dialog::new("custom", "Confirm delete")
            .description("Removes the selected item permanently.")
            .width(420.0)
            .open(s.open)
            .modal(s.modal)
            .header(s.header)
            .click_outside(s.click_outside)
            .close_disabled(s.close_disabled)
            .on_close(|s: &mut Local| s.open = false)
            .child(
                col().key("custom-content").w_full().h(120.0).child(
                    Button::new("Confirm")
                        .on_press(|s: &mut Local| s.confirm_clicks += 1)
                        .build(&k)
                        .key("confirm"),
                ),
            );
        if s.restore_header {
            dlg = dlg.header(true);
        }
        if s.fit {
            dlg = dlg.fit();
        }
        if let Some(h) = s.height {
            dlg = dlg.height(h);
        }
        if let Some(at) = s.offset {
            dlg = dlg.movable(at, |s: &mut Local, next| s.offset = Some(next));
        }
        dlg.build(&k, &mut layer);
        crate::root(col().w_full().h_full().child(behind), layer)
    }

    let mount = |state: Local, size: (f32, f32)| {
        let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(0.0);
        rt
    };
    fn find_a11y<'a>(tree: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if tree.get("key").and_then(|v| v.as_str()) == Some(key) {
            return Some(tree);
        }
        tree.get("children")
            .and_then(|v| v.as_array())
            .and_then(|children| children.iter().find_map(|c| find_a11y(c, key)))
    }

    // header(false) + height(500): no header or close button, scrim + elevation preserved, body fills panel.
    let mut rt = mount(Local { height: Some(500.0), ..Default::default() }, (1000.0, 800.0));
    let k = Kit::neutral(true);
    let els = rt.elements();
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("header")), "header row omitted");
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("close")), "close button omitted");
    assert!(els.iter().any(|e| e.key.as_deref() == Some("custom-scrim")), "scrim preserved");
    let panel = els.iter().find(|e| e.key.as_deref() == Some("custom-dialog")).expect("dialog panel");
    let body = els.iter().find(|e| e.key.as_deref() == Some("body")).expect("dialog body");
    assert_eq!(panel.fill, k.c.layer_01);
    assert!(!rt.presented_pose(&panel.path).unwrap().shadows().is_empty(), "panel elevation preserved");
    assert_eq!(panel.rect[2], 420.0);
    assert_eq!(panel.rect[3], 500.0);
    assert!((body.rect[1] - panel.rect[1]).abs() < 0.5, "body starts at panel top");
    assert!((body.rect[3] - 500.0).abs() < 0.5, "body fills full fixed height");

    // Accessibility: AccessKit and web mirror retain dialog role, title name, description, and modal state.
    let tree = rt.accessibility_json();
    let dlg_node = find_a11y(&tree, "custom-dialog").expect("dialog in a11y tree");
    assert_eq!(dlg_node["role"].as_str(), Some("dialog"));
    assert_eq!(dlg_node["name"].as_str(), Some("Confirm delete"));
    assert_eq!(dlg_node["description"].as_str(), Some("Removes the selected item permanently."));
    let states: Vec<&str> = dlg_node["states"]
        .as_array()
        .map_or(Vec::new(), |s| s.iter().filter_map(rune::rune_json::Value::as_str).collect());
    assert!(states.contains(&"modal"), "dialog reports modal state: {dlg_node}");
    assert!(find_a11y(&tree, "header").is_none());
    assert!(find_a11y(&tree, "close").is_none());
    assert!(find_a11y(&tree, "behind").is_none(), "background hidden while modal");
    assert!(find_a11y(&tree, "confirm").is_some(), "body controls remain accessible");

    let mirror: Vec<rune::rune_json::Value> = rune::rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().expect("json array");
    assert!(
        mirror.iter().any(|v| {
            v["o"] == "dialog"
                && v["t"] == "Confirm delete"
                && v["d"] == "Removes the selected item permanently."
        }),
        "web a11y mirror preserves dialog role, title, and description: {mirror:?}"
    );

    // Body control is interactive while clicking outside dismisses without clicking behind.
    let (bx, by) = rt.find("confirm").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.016);
    assert_eq!(rt.state.confirm_clicks, 1);
    assert!(rt.state.open);

    rt.pointer_down(10.0, 10.0);
    rt.pointer_up(10.0, 10.0);
    rt.frame(0.016);
    assert!(!rt.state.open, "outside click dismisses body-only dialog");
    assert_eq!(rt.state.behind_clicks, 0, "modal trap blocks background clicks");

    // Escape dismisses when on_close is active and click_outside(false) keeps outside clicks from closing.
    let mut rt_esc = mount(Local { fit: true, click_outside: false, ..Default::default() }, (1000.0, 800.0));
    let els = rt_esc.elements();
    let panel = els.iter().find(|e| e.key.as_deref() == Some("custom-dialog")).unwrap();
    let body = els.iter().find(|e| e.key.as_deref() == Some("body")).unwrap();
    assert_eq!(panel.rect[3], 120.0, "fit() + header(false) sizes tightly to body");
    assert_eq!(body.rect[3], 120.0);

    rt_esc.pointer_down(10.0, 10.0);
    rt_esc.pointer_up(10.0, 10.0);
    rt_esc.frame(0.016);
    assert!(rt_esc.state.open, "click_outside(false) stays open on backdrop click");
    assert_eq!(rt_esc.state.behind_clicks, 0);

    rt_esc.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_esc.frame(0.016);
    assert!(!rt_esc.state.open, "Escape still closes header(false) dialog");

    // close_disabled(true) blocks Escape even without header chrome.
    let mut rt_disabled = mount(Local { fit: true, close_disabled: true, ..Default::default() }, (1000.0, 800.0));
    rt_disabled.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_disabled.frame(0.016);
    assert!(rt_disabled.state.open, "close_disabled(true) blocks Escape");

    // Non-modal + movable + header(false): omits scrim and header, still honors offset, closes on Escape.
    let mut rt_nonmodal = mount(
        Local { modal: false, fit: true, offset: Some([40.0, -30.0]), ..Default::default() },
        (1000.0, 800.0),
    );
    let els = rt_nonmodal.elements();
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("custom-scrim")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("header")));
    let moved = els.iter().find(|e| e.key.as_deref() == Some("custom-dialog")).unwrap();
    assert!((moved.rect[0] - ((1000.0 - 420.0) / 2.0 + 40.0)).abs() < 0.5);
    assert!((moved.rect[1] - ((800.0 - 120.0) / 2.0 - 30.0)).abs() < 0.5);
    rt_nonmodal.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt_nonmodal.frame(0.016);
    assert!(!rt_nonmodal.state.open, "Escape closes non-modal header(false) dialog");

    // header(false).header(true) restores the default header row.
    let rt_restored = mount(Local { restore_header: true, fit: true, ..Default::default() }, (1000.0, 800.0));
    assert!(rt_restored.elements().iter().any(|e| e.key.as_deref() == Some("header")));
}
