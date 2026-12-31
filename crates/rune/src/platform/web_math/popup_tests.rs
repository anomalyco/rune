use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use rune_json::json;

use crate::platform::web_math::islands::{
    IslandRegistry, SharedIslandDefaults, SharedIslandRuntime, shared_window_initial_position,
    shared_window_initial_size,
};
use crate::platform::web_math::platform_events::{
    InitAction, VisibilityAction, apply_init_scoped, apply_visibility_scoped,
};
use crate::{App, AppSpec, Cx, El, Env, SharedWindowSpec, Tx, WindowPlacement, el, text};

use super::{
    MIN_POPUP_DIM, PopupGeometry, format_popup_features, placement_from_popup_bounds,
    popup_registry_key, resolve_popup_geometry, validate_shared_window_key,
};

#[test]
fn popup_geometry_and_features_format_size_position_and_flags() {
    let geom = resolve_popup_geometry((480.4, 320.6), Some((120.2, 80.8)), false, true, None);
    assert_eq!(
        geom,
        PopupGeometry {
            width: 480,
            height: 321,
            left: Some(120),
            top: Some(81),
            resizable: true,
        }
    );
    let features = format_popup_features(&geom);
    assert_eq!(features, "popup=yes,width=480,height=321,left=120,top=81,resizable=yes,scrollbars=no");
    assert!(!features.contains("noopener"));

    let fixed = resolve_popup_geometry((10.0, f32::NAN), Some((f64::NAN, 50.0)), false, false, None);
    assert_eq!(fixed.width, MIN_POPUP_DIM);
    assert_eq!(fixed.height, 480);
    assert_eq!((fixed.left, fixed.top), (None, None));
    assert_eq!(
        format_popup_features(&fixed),
        "popup=yes,width=100,height=480,resizable=no,scrollbars=no"
    );
}

#[test]
fn popup_geometry_centers_inside_screen_work_area() {
    let geom = resolve_popup_geometry(
        (400.0, 300.0),
        None,
        true,
        true,
        Some((100.0, 25.0, 1400.0, 900.0)),
    );
    assert_eq!((geom.left, geom.top), (Some(600), Some(325)));

    // Explicit position wins over `centered`.
    let explicit = resolve_popup_geometry(
        (400.0, 300.0),
        Some((-200.0, 40.0)),
        true,
        true,
        Some((0.0, 0.0, 1440.0, 900.0)),
    );
    assert_eq!((explicit.left, explicit.top), (Some(-200), Some(40)));
}

#[test]
fn popup_key_validation_and_registry_isolation() {
    assert!(validate_shared_window_key("", Some("main"), std::iter::empty()).is_err());
    assert!(validate_shared_window_key("   ", Some("main"), std::iter::empty()).is_err());
    assert!(validate_shared_window_key("main", Some("main"), std::iter::empty()).is_err());
    assert!(validate_shared_window_key("inspector", Some("main"), ["inspector"].into_iter()).is_err());
    assert!(validate_shared_window_key("player", Some("main"), ["inspector"].into_iter()).is_ok());

    // A popup window keyed "inspector" does not collide with an inline `<canvas id="inspector">`.
    let mut reg = IslandRegistry::new(Some("main".into()), true, false);
    assert!(reg.register(1, "inspector").is_ok());
    assert!(reg.register(2, &popup_registry_key("inspector")).is_ok());
    assert!(reg.register(3, &popup_registry_key("inspector")).is_err());
}

#[test]
fn placement_from_popup_bounds_scales_css_pixels() {
    let (placement, outer) = placement_from_popup_bounds(
        [100.0, 50.0, 400.0, 300.0, 400.0, 328.0],
        2.0,
        Some((0.0, 24.0, 1440.0, 876.0)),
    );
    assert_eq!(placement.position, (200, 100));
    assert_eq!(placement.content_position, (200, 156));
    assert_eq!(placement.content_size, (800, 600));
    assert_eq!(placement.scale, 2.0);
    assert_eq!(placement.logical_position(), (100.0, 50.0));
    assert_eq!(placement.logical_content_size(), (400.0, 300.0));
    assert_eq!(placement.work_area, Some(((0, 48), (2880, 1752))));
    assert_eq!(outer, (400.0, 328.0));
}

#[test]
fn shared_window_initial_placement_precedence() {
    let view = |_: &(), _: &mut Cx<()>| el();
    let mut spec = SharedWindowSpec::new("inspector", "Inspector", (320.0, 240.0), view);
    spec.options.position = Some((10, 20));
    assert_eq!(shared_window_initial_position(&spec), Some((10.0, 20.0)));
    assert_eq!(shared_window_initial_size(&spec), (320.0, 240.0));

    spec.placement.initial_placement = Some(WindowPlacement {
        position: (200, 100),
        content_position: (200, 128),
        content_size: (1000, 600),
        scale: 2.0,
        maximized: false,
        minimized: false,
        full_screen: false,
        restore: None,
        display: None,
        work_area: None,
    });
    assert_eq!(shared_window_initial_position(&spec), Some((100.0, 50.0)));
    assert_eq!(shared_window_initial_size(&spec), (500.0, 300.0));

    spec.placement.logical_position = Some((42.0, 84.0));
    assert_eq!(shared_window_initial_position(&spec), Some((42.0, 84.0)));
}

#[derive(Default)]
struct PopState {
    closed: u32,
    value: i32,
}

fn main_view(s: &PopState, _cx: &mut Cx<PopState>) -> El {
    el().child(text(format!("main:{}", s.value)))
}

fn popup_view(s: &PopState, cx: &mut Cx<PopState>) -> El {
    let key = cx.window_key().unwrap_or("none");
    el().child(text(format!("{key}:{}", s.value)))
}

#[test]
fn shared_island_runtime_drains_shared_window_and_runs_on_close_once() {
    let app = App::new(AppSpec::new("Main", (400.0, 300.0), PopState::default, main_view));
    let app_handle = app.handle();
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (400.0, 300.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None,
        whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let notifications = Rc::new(Cell::new(0u32));
    let notify_ref = Rc::clone(&notifications);
    primary.set_on_mutate(move |_| notify_ref.set(notify_ref.get() + 1));

    // Queue via AppHandle::open_shared_window and via Tx::open_shared_window.
    let h1 = app_handle.open_shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (320.0, 240.0), popup_view)
            .on_close(|s: &mut PopState, _tx: &mut Tx| {
                s.closed += 1;
                s.value = 99;
            }),
    );
    app_handle.update(|_s, tx| {
        let _ = tx.open_shared_window(SharedWindowSpec::new("player", "Player", (300.0, 200.0), popup_view));
    });
    let _ = primary.drain_updates_checked();

    let mut queued = primary.take_queued_shared_windows();
    assert_eq!(queued.len(), 2);
    assert_eq!(queued[0].0.key(), "inspector");
    assert_eq!(queued[1].0.key(), "player");
    assert!(!h1.is_closed());

    let (mut spec, _handle) = queued.remove(0);
    let (state, defs) = primary.sibling_blueprint();
    let (mut popup_rt, _obs) = SharedIslandRuntime::start_shared_window(
        state,
        defs,
        &mut spec,
        (320.0, 240.0),
        Env::new(false, 1.0),
        wake,
    );
    assert_eq!(popup_rt.rt().window_key(), Some("inspector"));
    assert_eq!(popup_rt.rt().host.window_title.current(), Some("Inspector"));

    // Popup visibility stays isolated from the opener's SharedCore::is_visible().
    let shared_core = primary.shared_handle().unwrap().core.clone();
    shared_core.set_visible(false); // opener tab is hidden
    let mut popup_visible = true;
    let mut init_action = InitAction::CommitHidden;
    popup_rt.with_driver(&mut |core, driver| {
        init_action = apply_init_scoped(
            core,
            driver,
            &shared_core,
            Some(&mut popup_visible),
            &json!({ "kind": "init", "visible": true, "focused": true }),
            false,
            false,
        )
        .action;
    });
    assert_ne!(init_action, InitAction::CommitHidden);
    assert!(popup_visible);
    assert!(!shared_core.is_visible());

    // Hiding the popup does not flip the opener's SharedCore when the opener is visible.
    shared_core.set_visible(true);
    let mut vis_action = VisibilityAction::NoOp;
    popup_rt.with_driver(&mut |core, driver| {
        vis_action = apply_visibility_scoped(
            core,
            driver,
            &shared_core,
            Some(&mut popup_visible),
            &json!({ "kind": "visibility", "visible": false, "focused": false }),
        );
    });
    assert_eq!(vis_action, VisibilityAction::Hide);
    assert!(!popup_visible);
    assert!(shared_core.is_visible());

    // Closing runs `on_close` once and notifies the primary window of the shared-state change.
    let before = notifications.get();
    assert!(popup_rt.run_on_close());
    assert!(!popup_rt.run_on_close());
    assert_eq!(primary.state.borrow().closed, 1);
    assert_eq!(primary.state.borrow().value, 99);
    assert!(notifications.get() > before);
}

#[test]
fn shared_island_runtime_forwards_shared_window_spec_overrides_and_hooks() {
    let app = App::new(AppSpec::new("Main", (400.0, 300.0), PopState::default, main_view));
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (400.0, 300.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None,
        whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let mut spec = SharedWindowSpec::new("tools", "Tools", (320.0, 240.0), popup_view)
        .color_scheme(crate::ColorScheme::Dark)
        .wheel_glide(false)
        .in_window_popup_menus(true)
        .modifier_keys()
        .tab_visits_controls(true)
        .on_popup_menu(|s: &mut PopState, _req, _tx| s.value += 1)
        .on_field_menu(|s: &mut PopState, _req, _tx| s.value += 10)
        .on_file_drag(|s: &mut PopState, active, _tx| {
            if active {
                s.value += 100;
            }
        });
    let (state, defs) = primary.sibling_blueprint();
    let (mut popup_rt, _obs) = SharedIslandRuntime::start_shared_window(
        state,
        defs,
        &mut spec,
        (320.0, 240.0),
        Env::new(false, 1.0),
        wake,
    );
    assert_eq!(popup_rt.rt().host.color_scheme, crate::ColorScheme::Dark);
    assert!(!popup_rt.rt().wheel_glide());
    assert!(popup_rt.rt().in_window_popup_menus());
    assert!(popup_rt.rt().modifier_keys());
    assert!(popup_rt.rt().kbd.tab_visits_controls);
    popup_rt.with_driver(&mut |core, driver| {
        assert!(driver.has_on_popup_menu());
        assert!(driver.has_on_field_menu());
        assert!(driver.has_on_file_drag());
        assert!(core.drop_target_kinds_all().0);
    });
}
