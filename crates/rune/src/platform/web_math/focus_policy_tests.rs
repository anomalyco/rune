#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::input::host_events::{ButtonAction, WebActivate, web_mouse_activate, web_touch_end_activate};
use crate::{
    App, AppSpec, Cx, El, Env, Key, KeyEvent, Mods, PopupItem, PopupMenu, Runtime, TextEdit,
    TextStyle, WebIsland, WindowOptions, col, el, text_input,
};

fn test_runtime<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (400.0, 240.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn resolve_disables_preserve_host_focus_in_web_document_mode() {
    assert!(!resolve_preserve_host_focus(false, false));
    assert!(!resolve_preserve_host_focus(false, true));
    assert!(resolve_preserve_host_focus(true, false));
    assert!(!resolve_preserve_host_focus(true, true));
}

#[test]
fn app_and_island_builders_default_false_and_compose_cleanly() {
    let spec = AppSpec::new("Widget", (320.0, 200.0), || (), |_, _| el());
    let default_app = App::new(spec);
    assert!(!default_app.preserve_host_focus);

    let spec2 = AppSpec::new("Overlay", (320.0, 200.0), || (), |_, _| el());
    let overlay_app = App::new(spec2)
        .canvas_id("nav")
        .window_options(WindowOptions::default().transparent(true))
        .click_through_empty(true)
        .preserve_host_focus(true);
    assert!(overlay_app.preserve_host_focus);
    assert!(overlay_app.click_through_empty);
    assert!(overlay_app.window_options.transparent);

    let default_island = WebIsland::new("island-a", |_: &(), _| el());
    assert!(!default_island.preserve_host_focus);

    let configured_island = WebIsland::new("island-b", |_: &(), _| el())
        .transparent(true)
        .click_through_empty(true)
        .preserve_host_focus(true);
    assert!(configured_island.preserve_host_focus);
    assert!(configured_island.click_through_empty);
    assert!(configured_island.transparent);
}

#[test]
fn non_focusing_clicks_do_not_activate_under_preserve_host_focus() {
    #[derive(Default)]
    struct State {
        clicks: usize,
    }
    let mut rt = test_runtime(State::default(), |_, _| {
        el().size(400.0, 240.0).child(
            el().key("btn")
                .size(120.0, 40.0)
                .on_press(|s: &mut State| s.clicks += 1),
        )
    });

    // Click empty area: neither control focus nor text proxy is active.
    rt.pointer_move(300.0, 200.0);
    rt.pointer_down(300.0, 200.0);
    rt.frame(0.0);
    rt.pointer_up(300.0, 200.0);
    rt.frame(0.0);
    let act = web_mouse_activate(ButtonAction::PrimaryDown);
    assert!(
        should_activate_web_for_policy(act, rt.core(), false),
        "default mode keeps activating canvas on PrimaryDown"
    );
    assert!(
        !should_activate_web_for_policy(act, rt.core(), true),
        "preserve_host_focus must not steal DOM focus on empty canvas click"
    );

    // Click non-focusable button: press runs without taking keyboard focus.
    rt.pointer_move(50.0, 20.0);
    rt.pointer_down(50.0, 20.0);
    rt.frame(0.0);
    rt.pointer_up(50.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(!rt.core().has_focus());
    assert!(
        !should_activate_web_for_policy(WebActivate::Always, rt.core(), true),
        "non-focusable button click must not steal host focus"
    );
    let tap = web_touch_end_activate(rt.core(), false, false);
    assert!(
        !should_activate_web_for_policy(tap, rt.core(), true),
        "non-focusing touch tap must not steal host focus"
    );
}

#[test]
fn clicking_text_input_and_focusable_control_activates_under_preserve_host_focus() {
    #[derive(Default)]
    struct State {
        field: TextEdit,
    }
    let mut rt = test_runtime(State::default(), |s, _| {
        col().size(400.0, 240.0).gap(8.0).children([
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("input")
                .size(200.0, 32.0)
                .on_edit(|st: &mut State| &mut st.field),
            el().key("ctrl")
                .size(120.0, 32.0)
                .focusable(true)
                .on_press(|_: &mut State| {}),
        ])
    });

    // Click text input -> activates text proxy.
    rt.pointer_move(60.0, 16.0);
    rt.pointer_down(60.0, 16.0);
    rt.frame(0.0);
    rt.pointer_up(60.0, 16.0);
    rt.frame(0.0);
    assert!(rt.core().web_has_text_proxy_focus());
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), true));
    assert!(should_activate_web_for_policy(WebActivate::IfFieldFocused, rt.core(), true));

    // Blur -> no longer activates.
    let field_path = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("input")).unwrap().path.clone();
    assert!(rt.core_mut().web_field_blur(&field_path));
    rt.frame(0.0);
    assert!(!rt.core().has_focus());
    assert!(!should_activate_web_for_policy(WebActivate::Always, rt.core(), true));

    // Click focusable non-text control -> activates canvas focus for keyboard + a11y parity.
    rt.pointer_move(60.0, 56.0);
    rt.pointer_down(60.0, 56.0);
    rt.frame(0.0);
    rt.pointer_up(60.0, 56.0);
    rt.frame(0.0);
    assert!(rt.core().has_focus());
    assert!(!rt.core().web_has_text_proxy_focus());
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), true));
    assert!(!should_activate_web_for_policy(WebActivate::IfFieldFocused, rt.core(), true));

    // External canvas blur clears focused non-text control cleanly.
    assert!(rt.core_mut().web_canvas_blur());
    rt.frame(0.0);
    assert!(!rt.core().has_focus());
    assert!(!rt.core_mut().web_canvas_blur(), "second canvas_blur is a no-op when unfocused");
}

#[test]
fn ime_cursor_and_popup_menu_respect_preserve_host_focus() {
    #[derive(Default)]
    struct State {
        ime_active: bool,
    }
    let mut rt = test_runtime(State::default(), |s, _| {
        el().size(400.0, 240.0)
            .child(
                el().key("menu-btn")
                    .size(120.0, 32.0)
                    .focusable(true)
                    .on_press(|_: &mut State| {}),
            )
            .children(s.ime_active.then(|| {
                el().key("caret")
                    .absolute(10.0, 10.0)
                    .size(2.0, 16.0)
                    .ime_cursor()
            }))
    });

    // App-drawn IME cursor warrants activation even without a built-in text_input.
    rt.update(|s, _| s.ime_active = true);
    rt.frame(0.0);
    assert!(rt.core().web_has_text_proxy_focus());
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), true));
    assert!(should_activate_web_for_policy(WebActivate::IfFieldFocused, rt.core(), true));

    // Opening a popup menu suppresses canvas/proxy activation so the menu owns DOM focus.
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("a", "Action"));
        tx.popup_menu(menu, "menu-btn", |_: &mut State, _: Option<&str>, _| {});
    });
    rt.frame(0.0);
    assert!(rt.core().popup_menu().is_some());
    assert!(!should_activate_web_for_policy(WebActivate::Always, rt.core(), true));
    assert!(!should_activate_dom_event(true, true, rt.core(), true));
}

#[test]
fn dom_event_activation_respects_preserve_host_focus() {
    let mut rt = test_runtime((), |_, _| {
        el().size(400.0, 240.0).child(
            el().key("btn")
                .size(100.0, 32.0)
                .focusable(true)
                .on_press(|_: &mut ()| {}),
        )
    });

    // Unfocused: key or a11y_press without resulting focus does not steal DOM focus.
    assert!(!should_activate_dom_event(true, false, rt.core(), true));
    assert!(!should_activate_dom_event(false, true, rt.core(), true));
    // Default mode keeps activate=true for key events.
    assert!(should_activate_dom_event(true, false, rt.core(), false));

    // After Tab focuses the control, DOM activation is allowed so a11y/keyboard stay synced.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.core().has_focus());
    assert!(should_activate_dom_event(false, true, rt.core(), true));
    assert!(should_activate_dom_event(true, false, rt.core(), true));
}

#[test]
fn start_web_runtime_and_shared_island_wire_preserve_host_focus_and_on_focus_exit() {
    use std::sync::Arc;
    use crate::FocusExit;
    use crate::platform::web_math::islands::{SharedIslandDefaults, SharedIslandRuntime};
    use crate::platform::web_math::start_web_runtime;

    #[derive(Default)]
    struct State {
        primary_exits: Vec<FocusExit>,
        sibling_exits: Vec<FocusExit>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().size(240.0, 120.0).child(
            el().key("only")
                .size(100.0, 32.0)
                .focusable(true)
                .role("button"),
        )
    }

    let wake: crate::Waker = Arc::new(|| {});

    // Inline app with preserve_host_focus(true) enables boundary exit on RuntimeCore.
    let app = App::new(AppSpec::new("Inline", (240.0, 120.0), State::default, view))
        .canvas_id("inline")
        .preserve_host_focus(true)
        .on_focus_exit(|s: &mut State, exit, _| s.primary_exits.push(exit));
    let (mut rt, shared, _, _, spec_fonts) =
        start_web_runtime(app, (240.0, 120.0), Env::new(true, 1.0), wake.clone(), wake.clone());
    assert!(rt.core().preserve_host_focus());
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(rt.core().has_focus());
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert!(!rt.core().has_focus());
    assert_eq!(rt.core_mut().take_tab_exit(), Some(FocusExit::Forward));
    assert_eq!(rt.state.primary_exits, vec![FocusExit::Forward]);

    // web_document() disables preserve_host_focus on RuntimeCore even when requested.
    let doc_app = App::new(AppSpec::new("Doc", (240.0, 120.0), State::default, view))
        .web_document()
        .preserve_host_focus(true);
    let (doc_rt, ..) =
        start_web_runtime(doc_app, (240.0, 120.0), Env::new(true, 1.0), wake.clone(), wake.clone());
    assert!(!doc_rt.core().preserve_host_focus());

    // SharedIslandRuntime propagates WebIsland::preserve_host_focus and WebIsland::on_focus_exit per island.
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("Inter", "ui-monospace"),
        srgb_blend: true,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let island = WebIsland::new("island-two", view)
        .preserve_host_focus(true)
        .on_focus_exit(|s: &mut State, exit, _| s.sibling_exits.push(exit));
    let mut sibling = primary.spawn_sibling(&island, (240.0, 120.0), Env::new(true, 1.0), wake);
    assert!(sibling.rt().preserve_host_focus());
    sibling.with_driver(&mut |core, app| {
        let _ = core.frame(app, 0.0);
        assert!(core.web_tab_enter(app, true));
        let _ = core.frame(app, 0.0);
        assert!(core.has_focus());
        core.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
        let _ = core.frame(app, 0.0);
        assert!(!core.has_focus());
        assert_eq!(core.take_tab_exit(), Some(FocusExit::Backward));
    });
    assert_eq!(sibling.state.borrow().sibling_exits, vec![FocusExit::Backward]);
}

#[test]
fn touch_scroll_pan_lift_skips_immediate_full_frame_and_suppresses_stale_keyboard_reopen() {
    use crate::{Drag, Phase, ScrollSpec, TouchPhase, Tx};

    #[derive(Default)]
    struct State {
        field: TextEdit,
        other: TextEdit,
    }

    let mut rt = test_runtime(State::default(), |s, _| {
        col().size(400.0, 240.0).children([
            text_input(&s.field, TextStyle::new(14.0, 400.0))
                .key("input")
                .size(200.0, 32.0)
                .on_edit(|st: &mut State| &mut st.field),
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .key("other")
                .size(200.0, 32.0)
                .on_edit(|st: &mut State| &mut st.other),
            el().key("drag-focus")
                .size(200.0, 32.0)
                .on_drag(|_: &mut State, d: &mut Drag, tx: &mut Tx| {
                    if d.phase == Phase::Up {
                        tx.focus("other", true);
                    }
                }),
            col().key("list")
                .size(400.0, 144.0)
                .scroll(ScrollSpec::default())
                .children((0..20).map(|i| {
                    el().key(format!("row-{i}"))
                        .size(400.0, 40.0)
                        .on_press(|_: &mut State| {})
                })),
        ])
    });

    // Focus the primary text input first via a deliberate touch tap.
    let (ix, iy) = rt.find("input").unwrap();
    rt.touch(1, TouchPhase::Started, ix, iy, 0.00);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Ended, ix, iy, 0.04);
    rt.frame(0.0);
    assert!(rt.core().web_has_text_proxy_focus());

    // 1. A normal `PanOrigin::Pressed` single-finger scroll fling lift skips the synchronous
    // immediate frame, stays `ScrollOnly` for the next rAF, and suppresses DOM re-activation even
    // though the text input remains logically focused (so a dismissed iOS keyboard stays closed).
    let (lx, ly) = (200.0, 210.0);
    rt.touch(2, TouchPhase::Started, lx, ly, 0.10);
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Moved, lx, ly - 30.0, 0.11);
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Moved, lx, ly - 80.0, 0.12);
    rt.frame(0.0);
    let was_touch_pan = rt.core().touch_pan_active_for(2);
    let was_select_drag = rt.core().touch_in_select_drag();
    let suppress = rt.core().touch_suppresses_activation();
    let was_moved = rt.core().touch_release_is_moved_gesture(2, Some((lx, ly - 80.0)));
    let gen_before = rt.core().focus_gen();
    assert!(was_touch_pan && was_moved && !was_select_drag && !suppress);

    rt.touch(2, TouchPhase::Ended, lx, ly - 80.0, 0.125);
    assert_eq!(
        plan_web_touch_end(rt.core(), was_touch_pan, true, was_select_drag),
        WebTouchEndPlan { immediate: false, scroll_only: true },
        "pure finger scroll-pan lift must defer to the next rAF on the ScrollOnly path"
    );
    assert!(
        !rt.core_mut().prepare_deferred_touch_coast_for_pose(),
        "without an armed retained layer the deferred lift must not claim PoseOnly or spin"
    );
    assert!(!rt.core().touch_coast_animating());
    assert_eq!(
        plan_web_touch_end(rt.core(), was_touch_pan, false, was_select_drag),
        WebTouchEndPlan { immediate: true, scroll_only: false },
        "non-finger touch lifts must keep committing immediately"
    );
    // Deferred lift skips synchronous `frame(0.0)`; even if a caller ran the activation helper
    // (e.g. non-finger lift), unchanged `focus_gen` keeps DOM activation disabled.
    assert!(rt.core().web_has_text_proxy_focus());
    assert_eq!(rt.core().focus_gen(), gen_before);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, suppress, was_moved, gen_before),
        WebActivate::Never
    );
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), true, suppress, was_moved, gen_before),
        WebActivate::Never
    );
    // Advance one rAF step instead of a synchronous `frame(0.0)`.
    let _ = rt.frame(1.0 / 60.0);

    // 2. A deliberate tap directly on the already-focused text input still commits immediately and
    // returns `WebActivate::Always` so the user can re-open the soft keyboard on demand.
    rt.touch(3, TouchPhase::Started, ix, iy, 0.30);
    rt.frame(0.0);
    let was_touch_pan = rt.core().touch_pan_active_for(3);
    let was_select_drag = rt.core().touch_in_select_drag();
    let suppress = rt.core().touch_suppresses_activation();
    let was_moved = rt.core().touch_release_is_moved_gesture(3, Some((ix, iy)));
    let gen_before = rt.core().focus_gen();
    assert!(!was_touch_pan && !was_moved && !suppress);

    rt.touch(3, TouchPhase::Ended, ix, iy, 0.33);
    assert_eq!(
        plan_web_touch_end(rt.core(), was_touch_pan, true, was_select_drag),
        WebTouchEndPlan { immediate: true, scroll_only: false }
    );
    rt.frame(0.0);
    assert_eq!(rt.core().focus_gen(), gen_before);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, suppress, was_moved, gen_before),
        WebActivate::Always
    );
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), false));

    // 3. When a gesture release handler explicitly moves focus to another editable field,
    // `focus_gen` advances and activation returns `WebActivate::IfFieldFocused`.
    let (dx, dy) = rt.find("drag-focus").unwrap();
    rt.touch(4, TouchPhase::Started, dx, dy, 0.50);
    rt.frame(0.0);
    rt.touch(4, TouchPhase::Moved, dx + 24.0, dy, 0.52);
    rt.frame(0.0);
    let was_touch_pan = rt.core().touch_pan_active_for(4);
    let was_select_drag = rt.core().touch_in_select_drag();
    let suppress = rt.core().touch_suppresses_activation();
    let was_moved = rt.core().touch_release_is_moved_gesture(4, Some((dx + 24.0, dy)));
    let gen_before = rt.core().focus_gen();
    assert!(!was_touch_pan && was_moved && !suppress);

    rt.touch(4, TouchPhase::Ended, dx + 24.0, dy, 0.54);
    assert_eq!(
        plan_web_touch_end(rt.core(), was_touch_pan, true, was_select_drag),
        WebTouchEndPlan { immediate: true, scroll_only: false }
    );
    rt.frame(0.0);
    assert_ne!(rt.core().focus_gen(), gen_before);
    assert!(rt.core().web_has_text_proxy_focus());
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, suppress, was_moved, gen_before),
        WebActivate::IfFieldFocused
    );
    assert!(should_activate_web_for_policy(WebActivate::IfFieldFocused, rt.core(), false));

    // Explicit suppression, deferred click-through policy, and open pop-up menus.
    assert!(should_sync_click_through_on_deferred_touch(true, true));
    assert!(should_sync_click_through_on_deferred_touch(true, false));
    assert!(!should_sync_click_through_on_deferred_touch(false, true));
    assert!(should_sync_click_through_on_deferred_touch(false, false));
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, true, was_moved, gen_before),
        WebActivate::Never
    );
    rt.update(|_, tx| {
        let menu = PopupMenu::new().item(PopupItem::new("a", "Action"));
        tx.popup_menu(menu, "drag-focus", |_: &mut State, _: Option<&str>, _| {});
    });
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, false, false, rt.core().focus_gen()),
        WebActivate::Never
    );
}

#[test]
fn touch_drags_at_once_zero_movement_tap_keeps_ime_keyboard_activation() {
    use crate::{Drag, TouchPhase, Tx};

    let mut rt = test_runtime((), |_, _| {
        col().size(400.0, 240.0).child(
            el().key("ime-drag")
                .size(200.0, 32.0)
                .focusable(true)
                .touch_drags_at_once()
                .on_drag(|_: &mut (), _: &mut Drag, _: &mut Tx| {})
                .child(
                    el().key("ime-caret")
                        .absolute(4.0, 4.0)
                        .size(2.0, 18.0)
                        .ime_cursor(),
                ),
        )
    });
    rt.update(|_, tx| tx.focus("ime-drag", true));
    rt.frame(0.0);
    assert!(rt.core().has_focus());
    assert!(rt.core().web_has_text_proxy_focus());

    let (cx, cy) = rt.find("ime-drag").unwrap();

    // 1. Zero-movement tap enters `Mode::Drag` immediately on touch-down, yet must still keep
    // keyboard activation because the pointer never crossed `TOUCH_SLOP`.
    rt.touch(1, TouchPhase::Started, cx, cy, 0.00);
    rt.frame(0.0);
    assert!(rt.core().touch_gesture_active());
    let suppress = rt.core().touch_suppresses_activation();
    let was_moved = rt.core().touch_release_is_moved_gesture(1, Some((cx, cy)));
    let gen_before = rt.core().focus_gen();
    assert!(!suppress && !was_moved);
    rt.touch(1, TouchPhase::Ended, cx, cy, 0.03);
    assert_eq!(
        plan_web_touch_end(rt.core(), false, true, false),
        WebTouchEndPlan { immediate: true, scroll_only: false }
    );
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, suppress, was_moved, gen_before),
        WebActivate::Always
    );
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), true));
    assert!(should_activate_web_for_policy(WebActivate::Always, rt.core(), false));

    // 2. Sub-slop jitter tap also keeps keyboard activation.
    rt.touch(2, TouchPhase::Started, cx, cy, 0.10);
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Moved, cx + 3.0, cy + 2.0, 0.11);
    rt.frame(0.0);
    let was_moved = rt.core().touch_release_is_moved_gesture(2, Some((cx + 3.0, cy + 2.0)));
    assert!(!was_moved);
    let gen_before = rt.core().focus_gen();
    rt.touch(2, TouchPhase::Ended, cx + 3.0, cy + 2.0, 0.13);
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, false, was_moved, gen_before),
        WebActivate::Always
    );

    // 3. Dragging past `TOUCH_SLOP` and returning to origin stays latched as a moved drag.
    rt.touch(3, TouchPhase::Started, cx, cy, 0.20);
    rt.frame(0.0);
    rt.touch(3, TouchPhase::Moved, cx + 24.0, cy, 0.21);
    rt.frame(0.0);
    rt.touch(3, TouchPhase::Moved, cx, cy, 0.22);
    rt.frame(0.0);
    let was_moved = rt.core().touch_release_is_moved_gesture(3, Some((cx, cy)));
    assert!(was_moved);
    let gen_before = rt.core().focus_gen();
    rt.touch(3, TouchPhase::Ended, cx, cy, 0.24);
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, false, was_moved, gen_before),
        WebActivate::Never
    );

    // 4. Direct release past `TOUCH_SLOP` with no intermediate `Moved` also suppresses re-open.
    rt.touch(4, TouchPhase::Started, cx, cy, 0.30);
    rt.frame(0.0);
    let was_moved = rt.core().touch_release_is_moved_gesture(4, Some((cx + 24.0, cy)));
    assert!(was_moved);
    let gen_before = rt.core().focus_gen();
    rt.touch(4, TouchPhase::Ended, cx + 24.0, cy, 0.32);
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, false, was_moved, gen_before),
        WebActivate::Never
    );

    // 5. Lifting a secondary finger while the primary holds a stationary `touch_drags_at_once`
    // contact suppresses activation instead of re-opening the keyboard mid-gesture.
    rt.touch(5, TouchPhase::Started, cx, cy, 0.40);
    rt.touch(6, TouchPhase::Started, cx + 10.0, cy, 0.41);
    assert!(rt.core().touch_release_is_moved_gesture(6, Some((cx + 10.0, cy))));
    rt.touch(6, TouchPhase::Ended, cx + 10.0, cy, 0.42);
    rt.touch(5, TouchPhase::Ended, cx, cy, 0.43);
    assert!(!rt.core().touching());
}

#[test]
fn multi_finger_primary_lift_while_draining_is_not_deferred() {
    use crate::{ScrollSpec, TouchPhase};

    let mut rt = test_runtime((), |_, _| {
        col().size(400.0, 240.0).child(
            col().key("list")
                .size(400.0, 240.0)
                .scroll(ScrollSpec::default())
                .children((0..20).map(|i| el().key(format!("r-{i}")).size(400.0, 40.0))),
        )
    });
    rt.touch(1, TouchPhase::Started, 200.0, 200.0, 0.00);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Moved, 200.0, 170.0, 0.01);
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Started, 230.0, 160.0, 0.015);
    assert!(rt.core().touch_pan_active_for(1));
    let was_moved = rt.core().touch_release_is_moved_gesture(1, Some((200.0, 170.0)));
    let gen_before = rt.core().focus_gen();
    assert!(was_moved);

    // Primary lifts while finger 2 stays down (`TouchState::Draining`): must commit immediately.
    rt.touch(1, TouchPhase::Ended, 200.0, 170.0, 0.02);
    assert!(rt.core().touching());
    assert_eq!(
        plan_web_touch_end(rt.core(), true, true, false),
        WebTouchEndPlan { immediate: true, scroll_only: false },
        "primary lift while secondary finger remains must not defer as a pure single-finger release"
    );
    rt.frame(0.0);
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, false, was_moved, gen_before),
        WebActivate::Never
    );

    // Secondary lifts while `Draining`: also immediate and suppressed.
    let suppress_second = rt.core().touch_suppresses_activation();
    assert!(suppress_second);
    rt.touch(2, TouchPhase::Ended, 230.0, 160.0, 0.03);
    assert!(!rt.core().touching());
    assert_eq!(
        plan_web_touch_end(rt.core(), false, true, false),
        WebTouchEndPlan { immediate: true, scroll_only: false }
    );
    assert_eq!(
        resolve_web_touch_end_activate(rt.core(), false, suppress_second, false, gen_before),
        WebActivate::Never
    );
}
