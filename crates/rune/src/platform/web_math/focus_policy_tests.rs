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
        web_idle_surface_reconfigure: None,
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