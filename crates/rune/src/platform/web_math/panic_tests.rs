use std::any::Any;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, Location, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use crate::platform::web_math::islands::{SharedIslandDefaults, SharedIslandRuntime};
use crate::runtime::panic_recovery::{LocationScopeGuard, RecoveryScopeGuard, in_recovery_scope};
use crate::{App, AppSpec, Env, PanicPhase, WebIsland, el, text};

use super::{
    ActiveIsland, ActiveIslandStack, CleanupRegistry, NON_STRING_PANIC_MESSAGE, PANIC_DOM_ATTR,
    PANIC_DOM_ATTR_VALUE, PANIC_EVENT_NAME, PANIC_SOURCE_DOM_ATTR, PanicDispatchPlan,
    PanicEnterStatus, PanicGate, PanicTargetMeta, WebPanicInfo, resolve_panic_dispatch,
    should_defer_fatal_teardown, should_redraw_after_recovered_panic,
};

#[test]
fn extract_payload_handles_str_string_empty_and_non_string() {
    let static_msg: &(dyn Any + Send) = &"canvas exploded";
    assert_eq!(WebPanicInfo::extract_payload(static_msg), "canvas exploded");

    let owned_msg: &(dyn Any + Send) = &String::from("formatted panic 42");
    assert_eq!(WebPanicInfo::extract_payload(owned_msg), "formatted panic 42");

    let empty_msg: &(dyn Any + Send) = &"";
    assert_eq!(WebPanicInfo::extract_payload(empty_msg), "");

    struct CustomPayload(u32);
    let payload = CustomPayload(7);
    assert_eq!(payload.0, 7);
    let custom: &(dyn Any + Send) = &payload;
    assert_eq!(WebPanicInfo::extract_payload(custom), NON_STRING_PANIC_MESSAGE);

    let int_payload: &(dyn Any + Send) = &123usize;
    assert_eq!(WebPanicInfo::extract_payload(int_payload), NON_STRING_PANIC_MESSAGE);
}

#[test]
fn location_extraction_formats_file_line_column_and_handles_missing() {
    assert_eq!(
        WebPanicInfo::format_location("src/view.rs", 42, 9).as_deref(),
        Some("src/view.rs:42:9"),
    );
    assert_eq!(WebPanicInfo::format_location("", 10, 1), None);
    assert_eq!(WebPanicInfo::extract_location(None), None);

    let caller = Location::caller();
    let expected = format!("{}:{}:{}", caller.file(), caller.line(), caller.column());
    assert_eq!(WebPanicInfo::extract_location(Some(caller)), Some(expected));
}

#[test]
fn web_panic_info_formats_console_message_and_builds_panic_report() {
    let with_loc = WebPanicInfo {
        message: "index out of bounds".into(),
        location: Some("src/main.rs:88:13".into()),
        phase: PanicPhase::View,
        island: None,
    };
    assert_eq!(
        with_loc.console_message(),
        "rune panicked (view) at src/main.rs:88:13: index out of bounds",
    );

    let report = with_loc.into_report(12.5);
    assert_eq!(report.phase(), PanicPhase::View);
    assert_eq!(report.message(), "index out of bounds");
    assert_eq!(report.count(), 1);
    assert!(!report.is_repeat());
    assert_eq!(report.clock(), 12.5);
    assert_eq!(report.location(), Some("src/main.rs:88:13"));
    assert_eq!(report.context(), None);
    assert_eq!(report.details(), "[view] index out of bounds at src/main.rs:88:13");

    let with_island = WebPanicInfo {
        message: "second view failed".into(),
        location: Some("src/view.rs:19:5".into()),
        phase: PanicPhase::View,
        island: Some("second".into()),
    };
    assert_eq!(
        with_island.console_message(),
        "rune panicked (view, island=second) at src/view.rs:19:5: second view failed",
    );
    let island_report = with_island.into_report(3.0);
    assert_eq!(island_report.context(), Some("island=second"));
    assert_eq!(
        island_report.details(),
        "[view] second view failed (island=second) at src/view.rs:19:5",
    );

    let with_loc_empty = WebPanicInfo {
        message: String::new(),
        location: Some("src/main.rs:12:5".into()),
        phase: PanicPhase::Handler,
        island: None,
    };
    assert_eq!(with_loc_empty.console_message(), "rune panicked (handler) at src/main.rs:12:5");

    let no_loc = WebPanicInfo {
        message: "boom".into(),
        location: None,
        phase: PanicPhase::Update,
        island: None,
    };
    assert_eq!(no_loc.console_message(), "rune panicked (update): boom");

    let no_loc_empty = WebPanicInfo {
        message: String::new(),
        location: None,
        phase: PanicPhase::Poll,
        island: None,
    };
    assert_eq!(no_loc_empty.console_message(), "rune panicked (poll)");
}

#[test]
fn web_panic_info_from_parts_combines_payload_location_phase_and_island() {
    let payload: &(dyn Any + Send) = &String::from("bad state");
    let loc = Location::caller();
    let info = WebPanicInfo::from_parts(payload, Some(loc), PanicPhase::Handler)
        .with_island(Some("pane-2".into()));
    assert_eq!(info.message, "bad state");
    assert_eq!(
        info.location,
        Some(format!("{}:{}:{}", loc.file(), loc.line(), loc.column())),
    );
    assert_eq!(info.phase, PanicPhase::Handler);
    assert_eq!(info.island.as_deref(), Some("pane-2"));
    assert_eq!(
        WebPanicInfo::from_parts(payload, None, PanicPhase::Update)
            .with_island(Some(String::new()))
            .island,
        None,
        "empty island id must normalize to None",
    );
    assert_eq!(PANIC_EVENT_NAME, "runepanic");
    assert_eq!(PANIC_DOM_ATTR, "data-rune-panicked");
    assert_eq!(PANIC_SOURCE_DOM_ATTR, "data-rune-panic-source");
    assert_eq!(PANIC_DOM_ATTR_VALUE, "true");
}

#[test]
fn active_island_stack_tracks_primary_sibling_non_island_and_unwinds_cleanly() {
    let stack = ActiveIslandStack::new();
    assert_eq!(stack.current(), None);
    assert_eq!(stack.depth(), 0);

    {
        let _primary = stack.enter(Some(ActiveIsland::new(1, Some("island".into()))));
        assert_eq!(
            stack.current(),
            Some(ActiveIsland { target_id: 1, canvas_id: Some("island".into()) }),
        );
        assert_eq!(stack.depth(), 1);

        {
            let _sibling = stack.enter(Some(ActiveIsland::new(2, Some("second".into()))));
            assert_eq!(
                stack.current(),
                Some(ActiveIsland { target_id: 2, canvas_id: Some("second".into()) }),
            );
            assert_eq!(stack.depth(), 2);

            // An explicit non-island scope (e.g. AppHandle::update) clears attribution even when
            // nested inside an island scope, then restores the enclosing island on drop.
            {
                let _update = stack.enter(None);
                assert_eq!(stack.current(), None);
                assert_eq!(stack.depth(), 3);
            }
            assert_eq!(
                stack.current(),
                Some(ActiveIsland { target_id: 2, canvas_id: Some("second".into()) }),
            );
        }

        // Empty canvas id normalizes to None while preserving target_id.
        {
            let _anon = stack.enter(Some(ActiveIsland::new(3, Some(String::new()))));
            assert_eq!(stack.current(), Some(ActiveIsland { target_id: 3, canvas_id: None }));
        }

        // Unwinding inside a nested scope pops the inner entry and restores the outer island.
        let unwound = catch_unwind(AssertUnwindSafe(|| {
            let _inner = stack.enter(Some(ActiveIsland::new(4, Some("panicking".into()))));
            assert_eq!(
                stack.current(),
                Some(ActiveIsland { target_id: 4, canvas_id: Some("panicking".into()) }),
            );
            panic!("boom inside island");
        }));
        assert!(unwound.is_err());
        assert_eq!(
            stack.current(),
            Some(ActiveIsland { target_id: 1, canvas_id: Some("island".into()) }),
        );
        assert_eq!(stack.depth(), 1);
    }

    assert_eq!(stack.current(), None);
    assert_eq!(stack.depth(), 0);
}

#[test]
fn resolve_panic_dispatch_routes_to_panicking_island_or_window_for_non_island_update() {
    let targets = vec![
        PanicTargetMeta { id: 1, has_canvas: true, canvas_id: Some("island".into()) },
        PanicTargetMeta { id: 2, has_canvas: true, canvas_id: Some("second".into()) },
    ];

    // Sibling island panic routes directly to the sibling canvas with island = "second".
    let sibling_active = ActiveIsland::new(2, Some("second".into()));
    assert_eq!(
        resolve_panic_dispatch(&targets, Some(&sibling_active)),
        PanicDispatchPlan {
            target_id: Some(2),
            island: Some("second".into()),
            mark_document: false,
        },
    );

    // Primary island panic routes to the primary canvas with island = "island".
    let primary_active = ActiveIsland::new(1, Some("island".into()));
    assert_eq!(
        resolve_panic_dispatch(&targets, Some(&primary_active)),
        PanicDispatchPlan {
            target_id: Some(1),
            island: Some("island".into()),
            mark_document: false,
        },
    );

    // Non-island panic (e.g. AppHandle::update) routes to window (target_id: None) with
    // island: None instead of falsely naming the primary canvas.
    assert_eq!(
        resolve_panic_dispatch(&targets, None),
        PanicDispatchPlan {
            target_id: None,
            island: None,
            mark_document: false,
        },
    );

    // Anonymous full-viewport canvas (no HTML id) routes to that canvas with island: None.
    let anon_targets = vec![PanicTargetMeta { id: 10, has_canvas: true, canvas_id: None }];
    let anon_active = ActiveIsland::new(10, None);
    assert_eq!(
        resolve_panic_dispatch(&anon_targets, Some(&anon_active)),
        PanicDispatchPlan {
            target_id: Some(10),
            island: None,
            mark_document: false,
        },
    );

    // Startup panic before any canvas exists marks documentElement and dispatches on window.
    let pre_canvas_targets = vec![PanicTargetMeta { id: 1, has_canvas: false, canvas_id: Some("island".into()) }];
    assert_eq!(
        resolve_panic_dispatch(&pre_canvas_targets, None),
        PanicDispatchPlan {
            target_id: None,
            island: None,
            mark_document: true,
        },
    );
    assert_eq!(
        resolve_panic_dispatch(&[], None),
        PanicDispatchPlan {
            target_id: None,
            island: None,
            mark_document: true,
        },
    );
}

#[test]
fn cleanup_registry_supports_multi_island_unmount_panic_drain_and_idempotency() {
    let log = Rc::new(RefCell::new(Vec::<&'static str>::new()));
    let mut reg = CleanupRegistry::default();
    assert!(reg.is_empty());

    let push = |label: &'static str| {
        let log = Rc::clone(&log);
        Box::new(move || log.borrow_mut().push(label)) as Box<dyn FnOnce()>
    };

    let primary_bridge = reg.register(push("primary-bridge"));
    let primary_observer = reg.register(push("primary-observer"));
    let sibling_bridge = reg.register(push("sibling-bridge"));
    let sibling_observer = reg.register(push("sibling-observer"));
    assert_eq!(reg.len(), 4);

    // Clean unmount of the sibling removes its cleanup hooks without firing them.
    assert!(reg.unregister(sibling_bridge));
    assert!(!reg.unregister(sibling_bridge), "repeat unregister is a no-op");
    assert_eq!(reg.len(), 3);
    assert!(log.borrow().is_empty());

    // Fatal panic drains remaining hooks in LIFO order so observers detach cleanly.
    let disposers = reg.take_all();
    assert!(reg.is_empty());
    assert_eq!(disposers.len(), 3);
    for dispose in disposers {
        dispose();
    }
    assert_eq!(
        log.borrow().as_slice(),
        &["sibling-observer", "primary-observer", "primary-bridge"],
    );

    // Subsequent drains and unregisters are strictly idempotent (zero double-disposals).
    assert!(reg.take_all().is_empty());
    assert!(!reg.unregister(primary_bridge));
    assert!(!reg.unregister(primary_observer));
    assert!(!reg.unregister(sibling_observer));
    assert_eq!(log.borrow().len(), 3);
}

#[test]
fn should_defer_fatal_teardown_and_recovery_scope_guards_track_nesting_and_unwind() {
    assert!(!should_defer_fatal_teardown(false, false));
    assert!(!should_defer_fatal_teardown(false, true));
    assert!(!should_defer_fatal_teardown(true, false));
    assert!(should_defer_fatal_teardown(true, true));

    // Only schedule a fallback redraw on the first caught panic for a previously healthy island;
    // suppress further redraws when already panicked or marked repeat to prevent infinite loops.
    assert!(should_redraw_after_recovered_panic(false, false));
    assert!(!should_redraw_after_recovered_panic(false, true));
    assert!(!should_redraw_after_recovered_panic(true, false));
    assert!(!should_redraw_after_recovered_panic(true, true));

    assert!(!in_recovery_scope());
    {
        let _outer = LocationScopeGuard::enter(false);
        assert!(in_recovery_scope());
        {
            let _inner = RecoveryScopeGuard::enter();
            assert!(in_recovery_scope());
        }
        assert!(in_recovery_scope(), "outer scope stays active after inner guard drops");
    }
    assert!(!in_recovery_scope());

    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let _guard = LocationScopeGuard::enter(false);
        assert!(in_recovery_scope());
        panic!("recoverable panic");
    }));
    assert!(unwound.is_err());
    assert!(!in_recovery_scope(), "recovery scope resets cleanly on unwind");
}

#[test]
fn shared_sibling_island_inherits_panic_recovery_and_isolates_view_panic_from_primary() {
    #[derive(Default)]
    struct State {
        boom: bool,
        panics: Vec<(PanicPhase, Option<String>)>,
    }

    fn view_a(_s: &State, _cx: &mut crate::Cx<State>) -> crate::El {
        el().key("primary").child(text("Primary OK"))
    }

    fn view_b(s: &State, _cx: &mut crate::Cx<State>) -> crate::El {
        assert!(!s.boom, "sibling view boom");
        el().key("sibling").child(text("Sibling OK"))
    }

    let spec = AppSpec::new("MultiIsland", (320.0, 200.0), State::default, view_a);
    let app = App::new(spec)
        .canvas_id("island")
        .recover_panics(true)
        .on_panic(|s: &mut State, report, _tx| {
            s.panics.push((report.phase(), report.context().map(str::to_owned)));
        });
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (320.0, 200.0),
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
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let sibling_spec = WebIsland::new("second", view_b).size((320.0, 200.0));
    let mut sibling = primary.spawn_sibling(&sibling_spec, (320.0, 200.0), Env::new(false, 1.0), wake);

    assert!(primary.rt().panic_recovery_enabled());
    assert!(
        sibling.rt().panic_recovery_enabled(),
        "shared-state sibling must inherit App::recover_panics(true)",
    );

    // First healthy frame on both islands.
    primary.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    sibling.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(!primary.rt().is_panicked());
    assert!(!sibling.rt().is_panicked());

    // Trigger a view panic only in sibling "second".
    primary.state.borrow_mut().boom = true;
    primary.state.bump();
    assert!(sibling.sync_from_shared());
    sibling.with_driver(&mut |core, app| { core.frame(app, 0.016); });

    assert!(sibling.rt().is_panicked(), "sibling catches its own view panic");
    assert_eq!(
        sibling.rt().panic_report().and_then(crate::PanicReport::context),
        Some("window=second"),
    );
    assert!(!primary.rt().is_panicked(), "primary island stays healthy");

    // Primary continues stepping frames cleanly even while sibling renders its fallback UI.
    let primary_commits_before = primary.rt().stats.commits;
    primary.rt_mut().invalidate();
    primary.with_driver(&mut |core, app| { core.frame(app, 0.016); });
    assert_eq!(primary.rt().stats.commits, primary_commits_before + 1);
    assert!(!primary.rt().is_panicked());
    assert_eq!(
        primary.state.borrow().panics.as_slice(),
        &[(PanicPhase::View, Some("window=second".into()))],
    );
}

#[test]
fn panic_gate_blocks_reentrancy_and_latches_panicked_state() {
    let gate = PanicGate::new();
    assert!(!gate.is_panicked());
    assert!(!gate.in_hook());

    {
        let first = gate.try_enter().expect("first panic enters hook");
        assert!(first.is_first());
        assert!(gate.is_panicked());
        assert!(gate.in_hook());

        // A nested panic triggered while inside the hook must not recurse.
        assert!(gate.try_enter().is_none(), "re-entrant entry must be blocked");
        assert_eq!(gate.enter_status(), PanicEnterStatus::Reentrant);
        assert!(gate.in_hook(), "blocked re-entrant check must not clear in_hook");
        assert!(gate.is_panicked());
    }

    assert!(!gate.in_hook(), "dropping guard clears in_hook");
    assert!(gate.is_panicked(), "panicked stays latched permanently");

    // A later non-reentrant panic enters as Subsequent (skipping duplicate DOM/on_panic dispatch)
    // while still blocking any nested re-entrancy of its own.
    {
        let second = gate.try_enter().expect("subsequent panic enters as non-first");
        assert!(!second.is_first());
        assert!(gate.in_hook());
        assert!(gate.try_enter().is_none(), "nested re-entrancy stays blocked");
    }
    assert!(!gate.in_hook());
    assert!(gate.is_panicked());

    // latch_shutdown marks a fresh gate dead without setting in_hook.
    let shutdown_gate = PanicGate::new();
    shutdown_gate.latch_shutdown();
    assert!(shutdown_gate.is_panicked());
    assert!(!shutdown_gate.in_hook());
}

#[test]
fn panic_gate_releases_in_hook_when_guarded_body_unwinds() {
    let gate = PanicGate::new();
    let unwound = catch_unwind(AssertUnwindSafe(|| {
        let guard = gate.try_enter().expect("first entry");
        assert!(guard.is_first());
        assert!(gate.in_hook());
        panic!("hook body panicked");
    }));
    assert!(unwound.is_err());
    assert!(!gate.in_hook(), "Drop guard must clear in_hook even on unwind");
    assert!(gate.is_panicked(), "panicked latch stays set after unwind");
}

#[test]
fn shared_island_try_invoke_on_panic_runs_when_unborrowed_and_skips_when_borrowed() {
    #[derive(Default)]
    struct State {
        seen: Vec<String>,
    }

    let seen_log = Rc::new(RefCell::new(Vec::<String>::new()));
    let seen_clone = Rc::clone(&seen_log);
    let spec = AppSpec::new("WebPanic", (320.0, 200.0), State::default, |_, _| el());
    let app = App::new(spec).on_panic(move |state: &mut State, report, _tx| {
        state.seen.push(report.details());
        seen_clone.borrow_mut().push(report.details());
    });
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (320.0, 200.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake,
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
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut island = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );

    let report = WebPanicInfo {
        message: "boom".into(),
        location: Some("src/app.rs:10:5".into()),
        phase: PanicPhase::View,
        island: None,
    }
    .into_report(1.0);

    // When state is already borrowed on the stack (e.g. panic inside `view`), try_invoke_on_panic
    // returns false cleanly instead of triggering a nested BorrowMutError panic.
    {
        let shared_state = Rc::clone(&island.state);
        let _active_borrow = shared_state.borrow();
        assert!(!island.try_invoke_on_panic(&report));
    }
    assert!(seen_log.borrow().is_empty());

    // When state is not borrowed, try_invoke_on_panic invokes App::on_panic with &mut S.
    assert!(island.try_invoke_on_panic(&report));
    assert_eq!(seen_log.borrow().as_slice(), &["[view] boom at src/app.rs:10:5"]);
    assert_eq!(island.state.borrow().seen.as_slice(), &["[view] boom at src/app.rs:10:5"]);

    // Without on_panic registered, try_invoke_on_panic returns false cleanly.
    let plain_spec = AppSpec::new("Plain", (320.0, 200.0), State::default, |_, _| el());
    let plain_app = App::new(plain_spec);
    let plain_wake: crate::Waker = Arc::new(|| {});
    let (plain_rt, plain_shared, _, _, plain_fonts) = crate::platform::web_math::start_web_runtime(
        plain_app,
        (320.0, 200.0),
        Env::new(false, 1.0),
        plain_wake.clone(),
        plain_wake,
    );
    let plain_defaults = SharedIslandDefaults {
        fonts: plain_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
        inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut plain_island = SharedIslandRuntime::from_primary(
        plain_rt,
        plain_shared,
        plain_defaults,
        #[cfg(debug_assertions)]
        None,
    );
    assert!(!plain_island.try_invoke_on_panic(&report));

}
