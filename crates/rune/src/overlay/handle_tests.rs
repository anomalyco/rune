//! Requests sent through an `OverlayHandle`: keys, show and hide, placement, input and urgent
//! updates.

use super::*;
use super::tests::width_overlay;

#[test]
fn the_latest_of_request_keys_and_release_keys_wins() {
    let shared = Arc::new(Shared::<u32>::default());
    let handle = OverlayHandle { shared: shared.clone() };
    handle.request_keys();
    handle.release_keys();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    assert_eq!(q.keys, Some(KeyRequest::Release));
    handle.release_keys();
    handle.request_keys();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    assert_eq!(q.keys, Some(KeyRequest::Take));
}

#[test]
fn handle_requests_collapse_and_updates_keep_their_order() {
    let shared = Arc::new(Shared::<u32>::default());
    let handle = OverlayHandle { shared: shared.clone() };
    assert_eq!(handle.availability(), Availability::Unknown);
    handle.show();
    handle.update(|n, _| *n += 1);
    handle.place(ScreenEdge::Bottom, 24.0);
    handle.set_align(Align::End, 12.0);
    handle.resize((300.0, 80.0));
    handle.update(|n, _| *n *= 3);
    handle.hide();
    let q = std::mem::take(&mut *shared.core.requests.lock().unwrap());
    let updates = shared.updates.lock().unwrap().take();
    assert_eq!(q.visible(), Some(false), "the latest show/hide wins");
    assert_eq!((q.edge, q.margin), (Some(ScreenEdge::Bottom), Some(24.0)));
    assert_eq!((q.align, q.size), (Some((Align::End, 12.0)), Some((300.0, 80.0))));
    let mut n = 0;
    for f in updates {
        f(&mut n, &mut Tx::default());
    }
    assert_eq!(n, 3);
    shared.core.availability.store(2, Ordering::Release);
    assert_eq!(handle.availability(), Availability::Unavailable);
}

#[test]
fn overlay_input_switch_waits_for_owned_drag_release() {
    fn view(_: &Vec<crate::Phase>, _: &mut Cx<Vec<crate::Phase>>) -> El {
        crate::el().w_full().h_full().hit().on_drag(|phases: &mut Vec<crate::Phase>, drag, _| phases.push(drag.phase))
    }
    let app = AppSpec {
        title: "input switch".into(), size: (100.0, 100.0), min_size: None, init: Vec::new, view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };
    let spec = OverlaySpec::new("input switch", app.size, view).options(OverlayOptions { input: OverlayInput::All, ..Default::default() });
    let (mut overlay, handle) = Overlay::new(spec, Vec::new(), &app);
    overlay.rt.frame(0.0);
    overlay.rt.pointer_down(10.0, 10.0);
    handle.set_input(OverlayInput::Regions);
    handle.set_input(OverlayInput::None);
    overlay.core.pending_input = overlay.shared.core.requests.lock().unwrap().input.take();
    overlay.apply_input();
    assert_eq!(overlay.options.input, OverlayInput::All, "an owned gesture retains its old native mode");
    overlay.rt.pointer_move(150.0, 150.0);
    overlay.rt.pointer_up(150.0, 150.0);
    overlay.apply_input();
    overlay.rt.frame(0.0);
    assert_eq!(overlay.options.input, OverlayInput::None);
    assert_eq!(overlay.rt.state.first(), Some(&crate::Phase::Down));
    assert_eq!(overlay.rt.state.last(), Some(&crate::Phase::Up), "release is delivered even outside the canvas");
    assert!(!overlay.rt.pointer_captured());
}

#[test]
fn overlay_update_urgent_latches_and_consumes_urgent_frame() {
    let mut overlay = width_overlay("urgent overlay");
    let handle = OverlayHandle { shared: overlay.shared.clone() };
    handle.update_urgent(|w, _| *w = 42.0);
    let updates = overlay.shared.updates.lock().unwrap().take();
    for f in updates { let _ = overlay.rt.update_if(f); }
    assert_eq!(overlay.rt.state, 42.0);
    assert!(overlay.rt.core_mut().take_urgent_frame());
    assert!(!overlay.rt.core_mut().take_urgent_frame());
}

fn poison_mutex<T>(m: &Mutex<T>) {
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = m.lock().unwrap();
        panic!("poison");
    })).is_err());
    assert!(m.is_poisoned());
}

#[test]
fn overlay_handle_and_core_tolerate_poisoned_shared_mutexes() {
    let mut overlay = width_overlay("poisoned overlay");
    let handle = OverlayHandle { shared: overlay.shared.clone() };
    {
        let core = &overlay.shared.core;
        *core.native.lock().unwrap() = (
            Some(77),
            crate::OverlayCapabilities::placed(
                OverlaySupport::Supported,
                OverlaySupport::Supported,
                OverlaySupport::Supported,
            ),
        );
        *core.failure.lock().unwrap() = Some("prior error".into());
        *core.surface.lock().unwrap() = Some("Metal on M3".into());
        poison_mutex(&core.native);
        poison_mutex(&core.requests);
        poison_mutex(&core.failure);
        poison_mutex(&core.surface);
        poison_mutex(&core.wake);
    }

    assert_eq!(handle.window_number(), Some(77));
    assert_eq!(handle.capture_exclusion(), OverlaySupport::Supported);
    assert_eq!(handle.failure().as_deref(), Some("prior error"));
    assert_eq!(handle.surface_description().as_deref(), Some("Metal on M3"));

    handle.show();
    overlay.fail("second error".into());
    assert_eq!(handle.failure().as_deref(), Some("second error"));
    overlay.ready(false);
    assert_eq!(handle.failure(), None);
    overlay.core.park();
    assert_eq!(handle.surface_description(), None);
    drop(overlay);
    assert_eq!(handle.window_number(), None);
}

#[test]
fn generic_request_queue_preserves_open_take_and_closed_rejection() {
    let mut q: requests::Queue<u32> = requests::Queue::default();
    assert!(q.is_empty());
    assert_eq!(q.push(10), None);
    assert_eq!(q.push(20), None);
    assert!(!q.is_empty() && q.len() == 2);

    assert_eq!(q.take(), vec![10, 20]);
    assert!(q.is_empty());
    assert_eq!(q.push(30), None);
    assert_eq!(q.len(), 1);

    assert_eq!(q.close(), vec![30]);
    assert!(q.is_empty());
    assert_eq!(q.push(40), Some(40));
    assert!(q.take().is_empty());
    assert!(q.close().is_empty());
}

#[test]
fn inhibit_idle_handle_reflects_option_coalesces_requests_and_respects_close() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }
    let app = AppSpec {
        title: "idle inhibit".into(), size: (100.0, 100.0), min_size: None, init: || (), view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };

    // Default option starts false with Unknown capability until a surface is created.
    let default_spec = OverlaySpec::new("default", app.size, view).options(OverlayOptions::default());
    let (_overlay, default_handle) = Overlay::new(default_spec, (), &app);
    assert!(!default_handle.inhibits_idle());
    assert_eq!(default_handle.capabilities().idle_inhibit, OverlaySupport::Unknown);

    // Option enabled at build is visible immediately via inhibits_idle() before any turn.
    let awake_spec = OverlaySpec::new("awake", app.size, view)
        .options(OverlayOptions { inhibit_idle: true, ..Default::default() });
    let (overlay, handle) = Overlay::new(awake_spec, (), &app);
    assert!(handle.inhibits_idle());

    // Latest call in one turn wins and is immediately observable.
    handle.set_inhibit_idle(false);
    assert!(!handle.inhibits_idle());
    handle.set_inhibit_idle(true);
    assert!(handle.inhibits_idle());
    handle.set_inhibit_idle(false);
    assert!(!handle.inhibits_idle());
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.inhibit_idle, Some(false));

    // After close, further calls neither queue nor mutate inhibits_idle().
    handle.close();
    handle.set_inhibit_idle(true);
    assert!(!handle.inhibits_idle());
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.inhibit_idle, None);
}

#[test]
fn pending_overlay_preserves_pre_build_set_inhibit_idle_override() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }
    let app = AppSpec {
        title: "pending idle inhibit".into(), size: (100.0, 100.0), min_size: None, init: || (), view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };
    let defaults = app::OverlayDefaults::from_spec(
        &app,
        app::AppOverlayDefaults::default(),
        None,
        crate::PrewarmEffects::NONE,
        None,
    );

    // Pre-build call overrides the option built later.
    let (builder, handle) = make_pending_overlay(move || {
        let spec = OverlaySpec::new("pending", (100.0, 100.0), view)
            .options(OverlayOptions { inhibit_idle: true, ..Default::default() });
        (spec, ())
    });
    handle.set_inhibit_idle(false);
    assert!(!handle.inhibits_idle());
    let _host = builder(&defaults).expect("built overlay host");
    assert!(!handle.inhibits_idle(), "deferred builder must not clobber pre-build set_inhibit_idle");

    // Without a pre-build call, the deferred builder seeds inhibits_idle() from options.
    let (builder2, handle2) = make_pending_overlay(move || {
        let spec = OverlaySpec::new("pending-2", (100.0, 100.0), view)
            .options(OverlayOptions { inhibit_idle: true, ..Default::default() });
        (spec, ())
    });
    assert!(!handle2.inhibits_idle());
    let _host2 = builder2(&defaults).expect("built overlay host 2");
    assert!(handle2.inhibits_idle());
}

#[test]
fn inhibit_shortcuts_handle_reflects_option_coalesces_requests_and_respects_close() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }
    let app = AppSpec {
        title: "shortcuts inhibit".into(), size: (100.0, 100.0), min_size: None, init: || (), view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };

    let default_spec = OverlaySpec::new("default", app.size, view).options(OverlayOptions::default());
    let (_default_overlay, default_handle) = Overlay::new(default_spec, (), &app);
    assert!(!default_handle.inhibits_shortcuts());
    assert_eq!(default_handle.capabilities().shortcuts_inhibit, OverlaySupport::Unknown);

    let spec = OverlaySpec::new("grab", app.size, view)
        .options(OverlayOptions { keys: KeyPolicy::Exclusive, inhibit_shortcuts: true, ..Default::default() });
    let (overlay, handle) = Overlay::new(spec, (), &app);
    assert!(handle.inhibits_shortcuts());
    assert_eq!(handle.capabilities().shortcuts_inhibit, OverlaySupport::Unknown);

    // Latest call in one turn wins and is immediately observable.
    handle.set_inhibit_shortcuts(false);
    assert!(!handle.inhibits_shortcuts());
    handle.set_inhibit_shortcuts(true);
    assert!(handle.inhibits_shortcuts());
    handle.set_inhibit_shortcuts(false);
    assert!(!handle.inhibits_shortcuts());
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.inhibit_shortcuts, Some(false));

    // After close, further calls neither queue nor mutate inhibits_shortcuts().
    handle.close();
    handle.set_inhibit_shortcuts(true);
    assert!(!handle.inhibits_shortcuts());
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.inhibit_shortcuts, None);
}

#[test]
fn pending_overlay_preserves_pre_build_set_inhibit_shortcuts_override() {
    fn view(_: &(), _: &mut Cx<()>) -> El { crate::el() }
    let app = AppSpec {
        title: "pending shortcuts inhibit".into(), size: (100.0, 100.0), min_size: None, init: || (), view,
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };
    let defaults = app::OverlayDefaults::from_spec(
        &app,
        app::AppOverlayDefaults::default(),
        None,
        crate::PrewarmEffects::NONE,
        None,
    );

    // Pre-build call overrides the option built later.
    let (builder, handle) = make_pending_overlay(move || {
        let spec = OverlaySpec::new("pending", (100.0, 100.0), view)
            .options(OverlayOptions { keys: KeyPolicy::Exclusive, inhibit_shortcuts: true, ..Default::default() });
        (spec, ())
    });
    handle.set_inhibit_shortcuts(false);
    assert!(!handle.inhibits_shortcuts());
    let _host = builder(&defaults).expect("built overlay host");
    assert!(!handle.inhibits_shortcuts(), "deferred builder must not clobber pre-build set_inhibit_shortcuts");

    // Without a pre-build call, the deferred builder seeds inhibits_shortcuts() from options.
    let (builder2, handle2) = make_pending_overlay(move || {
        let spec = OverlaySpec::new("pending-2", (100.0, 100.0), view)
            .options(OverlayOptions { keys: KeyPolicy::Exclusive, inhibit_shortcuts: true, ..Default::default() });
        (spec, ())
    });
    assert!(!handle2.inhibits_shortcuts());
    let _host2 = builder2(&defaults).expect("built overlay host 2");
    assert!(handle2.inhibits_shortcuts());
}

#[test]
fn outside_handle_coalesces_latest_area_respects_close_and_delivers_press_callback() {
    #[derive(Default)]
    struct State {
        buttons: Vec<crate::PointerButton>,
        close_on_press: bool,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El { crate::el() }
    fn on_outside(state: &mut State, button: crate::PointerButton, tx: &mut crate::Tx) {
        state.buttons.push(button);
        if state.close_on_press {
            tx.close_window();
        }
    }
    let app = AppSpec {
        title: "outside".into(), size: (100.0, 100.0), min_size: None, init: || (), view: |_: &(), _| crate::el(),
        scenes: &[], fonts: &[], families: ("sans-serif", "monospace"), setup: None, poll: None, on_key: None,
    };

    let spec = OverlaySpec::new("popover", (320.0, 240.0), view)
        .options(OverlayOptions::default())
        .outside("popover-catcher", on_outside);
    let (mut overlay, handle) = Overlay::new(spec, State::default(), &app);
    assert_eq!(overlay.outside_namespace.as_deref(), Some("popover-catcher"));
    assert!(!overlay.outside_all_outputs);
    assert_eq!(overlay.outside_layer, None);
    assert_eq!(overlay.outside_hole_frame, crate::OutsideHoleFrame::Catcher);
    assert_eq!(handle.capabilities().outside, OverlaySupport::Unknown);

    // Latest set_outside call in one turn wins (Some -> Some -> None).
    handle.set_outside(Some(crate::OutsideArea { holes: vec![[10.0, 10.0, 100.0, 100.0]], bands: [0.0; 4] }));
    handle.set_outside(Some(crate::OutsideArea { holes: vec![[20.0, 20.0, 50.0, 50.0]], bands: [1.0, 2.0, 10.0, 4.0] }));
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(
        q.outside,
        Some(Some(crate::OutsideArea { holes: vec![[20.0, 20.0, 50.0, 50.0]], bands: [1.0, 2.0, 10.0, 4.0] }))
    );

    handle.set_outside(None);
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.outside, Some(None));

    // Delivering an outside press invokes the callback and honors tx.close().
    overlay.mark_shown_for_test();
    assert!(overlay.presence.shown());
    overlay.deliver_outside_press(crate::PointerButton::Secondary);
    assert_eq!(overlay.rt.state.buttons, vec![crate::PointerButton::Secondary]);
    assert!(overlay.presence.shown());

    overlay.rt.state.close_on_press = true;
    overlay.deliver_outside_press(crate::PointerButton::Primary);
    assert_eq!(overlay.rt.state.buttons, vec![crate::PointerButton::Secondary, crate::PointerButton::Primary]);
    assert!(!overlay.presence.shown(), "tx.close() from on_outside_press must hide the overlay");

    // After close, set_outside queues nothing.
    handle.close();
    handle.set_outside(Some(crate::OutsideArea::default()));
    let q = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert_eq!(q.outside, None);

    // outside_all_outputs and outside_layer builders work regardless of call order.
    let all_top = OverlaySpec::new("card", (320.0, 240.0), view)
        .options(OverlayOptions::default())
        .outside_all_outputs(true)
        .outside_layer(crate::WaylandLayer::Top)
        .outside_hole_frame(crate::OutsideHoleFrame::Overlay)
        .outside("card-catcher", on_outside);
    let (card, _) = Overlay::new(all_top, State::default(), &app);
    assert_eq!(card.outside_namespace.as_deref(), Some("card-catcher"));
    assert!(card.outside_all_outputs);
    assert_eq!(card.outside_layer, Some(crate::WaylandLayer::Top));
    assert_eq!(card.outside_hole_frame, crate::OutsideHoleFrame::Overlay);

    let reset_single = OverlaySpec::new("card2", (320.0, 240.0), view)
        .options(OverlayOptions::default())
        .outside("card2-catcher", on_outside)
        .outside_all_outputs(true)
        .outside_all_outputs(false)
        .outside_layer(crate::WaylandLayer::Bottom)
        .outside_hole_frame(crate::OutsideHoleFrame::Overlay)
        .outside_hole_frame(crate::OutsideHoleFrame::Catcher);
    let (card2, _) = Overlay::new(reset_single, State::default(), &app);
    assert!(!card2.outside_all_outputs);
    assert_eq!(card2.outside_layer, Some(crate::WaylandLayer::Bottom));
    assert_eq!(card2.outside_hole_frame, crate::OutsideHoleFrame::Catcher);
}
#[test]
fn with_raw_handle_and_with_raw_display_handle_return_err_when_unbound_or_disconnected() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<OverlayHandle<u32>>();

    for handle in [OverlayHandle::<u32>::pending().1, OverlayHandle::<u32>::disconnected()] {
        let mut window_called = false;
        let mut display_called = false;
        let window_err = handle.with_raw_handle(|raw| {
            window_called = true;
            format!("{:?}", raw.as_raw())
        });
        let display_err = handle.with_raw_display_handle(|raw| {
            display_called = true;
            format!("{:?}", raw.as_raw())
        });
        assert!(!window_called && !display_called);
        assert_eq!(window_err, Err("overlay has no native surface".into()));
        assert_eq!(display_err, Err("overlay has no native surface".into()));
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(unsafe_code)]
#[test]
fn with_raw_handles_borrow_nest_reject_other_thread_and_clear_on_release_close_and_drop() {
    use std::ptr::NonNull;
    use winit::raw_window_handle::{
        RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
    };

    let display_sentinel = 1u8;
    let surface_a = 2u8;
    let surface_b = 3u8;
    let raw_display =
        RawDisplayHandle::Wayland(WaylandDisplayHandle::new(NonNull::from(&display_sentinel).cast()));
    let raw_surface_a =
        RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::from(&surface_a).cast()));
    let raw_surface_b =
        RawWindowHandle::Wayland(WaylandWindowHandle::new(NonNull::from(&surface_b).cast()));

    let mut overlay = width_overlay("raw handles");
    let handle = OverlayHandle { shared: overlay.shared.clone() };

    // SAFETY: the sentinel addresses outlive every `clear`/`release`/`drop` below and are only
    // compared via `as_raw()`, never dereferenced as Wayland objects.
    unsafe { overlay.shared.core.raw_handles.set(Some((raw_display, raw_surface_a))) };

    // Nested borrows on the owning thread succeed without deadlocking.
    let nested = handle.with_raw_display_handle(|d| {
        handle.with_raw_handle(|w| (d.as_raw(), w.as_raw()))
    });
    assert_eq!(nested, Ok(Ok((raw_display, raw_surface_a))));

    // Off-thread borrows are rejected without invoking the callback.
    let off_thread = handle.clone();
    let (off_win, off_disp, called) = std::thread::spawn(move || {
        let mut called = false;
        let w = off_thread.with_raw_handle(|_| called = true);
        let d = off_thread.with_raw_display_handle(|_| called = true);
        (w, d, called)
    })
    .join()
    .unwrap();
    assert!(!called);
    assert_eq!(off_win, Err("overlay raw handle must be borrowed on the UI thread".into()));
    assert_eq!(off_disp, Err("overlay raw handle must be borrowed on the UI thread".into()));

    // Replacing the published entry (e.g. after hide and recreate) returns the new surface.
    // SAFETY: `display_sentinel` and `surface_b` outlive the subsequent `release()`.
    unsafe { overlay.shared.core.raw_handles.set(Some((raw_display, raw_surface_b))) };
    assert_eq!(handle.with_raw_handle(|w| w.as_raw()), Ok(raw_surface_b));

    // `release()` clears the slot.
    overlay.core.release();
    assert_eq!(handle.with_raw_handle(|_| ()), Err("overlay has no native surface".into()));
    assert_eq!(handle.with_raw_display_handle(|_| ()), Err("overlay has no native surface".into()));

    // `sync_raw_handles()` with no backing surface clears any prior entry.
    // SAFETY: `display_sentinel` and `surface_a` outlive the subsequent `sync_raw_handles()`.
    unsafe { overlay.shared.core.raw_handles.set(Some((raw_display, raw_surface_a))) };
    overlay.core.sync_raw_handles();
    assert_eq!(handle.with_raw_handle(|_| ()), Err("overlay has no native surface".into()));

    // `handle.close()` immediately blocks further borrows, including after calling `close()`
    // inside a borrow callback (no deadlock).
    // SAFETY: `display_sentinel` and `surface_a` outlive `handle.close()`.
    unsafe { overlay.shared.core.raw_handles.set(Some((raw_display, raw_surface_a))) };
    let seen = handle.with_raw_handle(|w| {
        handle.close();
        w.as_raw()
    });
    assert_eq!(seen, Ok(raw_surface_a));
    assert_eq!(handle.with_raw_handle(|_| ()), Err("overlay has no native surface".into()));
    assert_eq!(handle.with_raw_display_handle(|_| ()), Err("overlay has no native surface".into()));

    // Dropping `OverlayCore` also clears the slot.
    let dropped_overlay = width_overlay("raw handles drop");
    let dropped_handle = OverlayHandle { shared: dropped_overlay.shared.clone() };
    // SAFETY: `display_sentinel` and `surface_b` outlive `drop(dropped_overlay)`.
    unsafe { dropped_overlay.shared.core.raw_handles.set(Some((raw_display, raw_surface_b))) };
    drop(dropped_overlay);
    assert_eq!(dropped_handle.with_raw_handle(|_| ()), Err("overlay has no native surface".into()));
    assert_eq!(
        dropped_handle.with_raw_display_handle(|_| ()),
        Err("overlay has no native surface".into())
    );
}
