use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{App, AppSpec, Cx, El, Env, Tx, WebIsland, col, el, text};
use super::{IslandRegistry, SharedIslandDefaults, SharedIslandRuntime, window_key_for_island};

#[derive(Default)]
struct CounterState {
    count: i32,
    poll_ticks: i32,
    live_moves: i32,
}

fn list_view(s: &CounterState, _cx: &mut Cx<CounterState>) -> El {
    col().key("list-root")
        .w(200.0)
        .h(80.0)
        .child(
            el().key("inc-btn")
                .w(120.0)
                .h(40.0)
                .on_press(|state: &mut CounterState| {
                    state.count += 1;
                })
                .child(text(format!("List: {}", s.count))),
        )
        .child(
            el().key("live-btn")
                .w(120.0)
                .h(40.0)
                .on_press(|state: &mut CounterState, tx: &mut Tx| {
                    state.live_moves += 1;
                    tx.live_only();
                })
                .child(text("Live")),
        )
}

fn board_view(s: &CounterState, _cx: &mut Cx<CounterState>) -> El {
    el().key("board-root")
        .w(300.0)
        .h(100.0)
        .child(text(format!("Board: {}", s.count)))
}

fn make_pair(poll: Option<fn(&mut CounterState, f64, &mut crate::Tx) -> bool>) -> (SharedIslandRuntime<CounterState>, SharedIslandRuntime<CounterState>, crate::AppHandle<CounterState>, Rc<Cell<u32>>) {
    let mut spec = AppSpec::new("Islands", (200.0, 80.0), CounterState::default, list_view);
    spec.poll = poll;
    let app = App::new(spec).canvas_id("list");
    let handle = app.handle();
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 80.0),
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
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let notify_count = Rc::new(Cell::new(0u32));
    let notify_ref = Rc::clone(&notify_count);
    primary.set_on_mutate(move |_group_id| {
        notify_ref.set(notify_ref.get() + 1);
    });
    let island_spec = WebIsland::new("board", board_view).size((300.0, 100.0));
    let sibling = primary.spawn_sibling(&island_spec, (300.0, 100.0), Env::new(false, 1.0), wake);
    (primary, sibling, handle, notify_count)
}

fn frame_island(island: &mut SharedIslandRuntime<CounterState>, dt: f64) -> bool {
    let mut animating = false;
    island.with_driver(&mut |core, app| {
        animating = core.frame(app, dt);
    });
    animating
}

#[test]
fn shared_state_mutation_in_island_a_dirties_island_b_without_ping_pong() {
    let (mut island_a, mut island_b, _handle, notifies) = make_pair(None);

    // Initial frames settle both islands.
    frame_island(&mut island_a, 0.0);
    frame_island(&mut island_b, 0.0);
    assert_eq!(notifies.get(), 0, "initial view builds must not report state mutations");
    assert!(!island_b.sync_from_shared(), "sibling starts in sync");
    let b_commits_0 = island_b.rt().stats.commits;

    // Click inc-btn in Island A -> mutates shared CounterState.
    island_a.with_driver(&mut |core, app| {
        core.pointer_move(app, 20.0, 20.0);
        core.pointer_down(app, 20.0, 20.0);
        core.pointer_up(app, 20.0, 20.0);
        core.frame(app, 0.016);
    });
    assert_eq!(island_a.state.state.borrow().count, 1);
    assert!(notifies.get() >= 1, "mutating shared state in island A must notify sibling group");

    // Island B sees the bumped version, invalidates, and commits once on its next frame.
    assert!(island_b.sync_from_shared(), "island B must become dirty after island A mutates S");
    let notifies_before_b_rebuild = notifies.get();
    frame_island(&mut island_b, 0.016);
    assert_eq!(island_b.rt().stats.commits, b_commits_0 + 1, "island B commits once for the new shared state");
    assert_eq!(notifies.get(), notifies_before_b_rebuild, "island B view rebuild must NOT ping-pong back to island A");
    assert!(!island_a.sync_from_shared(), "island A stays clean after island B rebuilds");
}

#[test]
fn live_only_handler_in_island_a_does_not_dirty_island_b() {
    let (mut island_a, mut island_b, _handle, notifies) = make_pair(None);
    frame_island(&mut island_a, 0.0);
    frame_island(&mut island_b, 0.0);
    notifies.set(0);

    // Click live-btn (y=55, inside second 40px child) which calls tx.live_only().
    island_a.with_driver(&mut |core, app| {
        core.pointer_move(app, 20.0, 55.0);
        core.pointer_down(app, 20.0, 55.0);
        core.pointer_up(app, 20.0, 55.0);
        core.frame(app, 0.016);
    });
    assert_eq!(island_a.state.state.borrow().live_moves, 1);
    assert_eq!(notifies.get(), 0, "live_only handler must not broadcast state invalidation");
    assert!(!island_b.sync_from_shared(), "island B remains clean on live_only");
}

#[test]
fn app_handle_update_and_update_if_fan_out_cleanly() {
    let (mut island_a, mut island_b, handle, notifies) = make_pair(None);
    frame_island(&mut island_a, 0.0);
    frame_island(&mut island_b, 0.0);
    notifies.set(0);

    // update_if returning false does not dirty sibling.
    handle.update_if(|_, _| false);
    assert!(island_a.drain_updates());
    assert_eq!(notifies.get(), 0);
    assert!(!island_b.sync_from_shared());

    // update returning true dirties sibling and advances shared state.
    handle.update(|s, _| s.count = 42);
    assert!(island_a.drain_updates());
    assert_eq!(island_a.state.state.borrow().count, 42);
    assert_eq!(notifies.get(), 1);
    assert!(island_b.sync_from_shared());
}

#[test]
fn poll_mutation_dirties_sibling_while_idle_poll_does_not() {
    fn poll_fn(s: &mut CounterState, _clock: f64, _tx: &mut crate::Tx) -> bool {
        s.poll_ticks += 1;
        if s.poll_ticks == 2 {
            s.count = 7;
            true
        } else {
            false
        }
    }
    let (mut island_a, mut island_b, _handle, notifies) = make_pair(Some(poll_fn));
    // Frame 1: poll_ticks=1 returns false.
    frame_island(&mut island_a, 0.0);
    frame_island(&mut island_b, 0.0);
    assert_eq!(notifies.get(), 0);
    assert!(!island_b.sync_from_shared());

    // Frame 2: poll_ticks=2 returns true -> mutates S and notifies sibling.
    frame_island(&mut island_a, 0.016);
    assert_eq!(island_a.state.state.borrow().count, 7);
    assert_eq!(notifies.get(), 1);
    assert!(island_b.sync_from_shared());
}

#[test]
fn app_handle_mount_web_island_queues_and_island_handle_unmount_flags_idempotently() {
    let (island_a, _island_b, handle, _) = make_pair(None);
    let island_handle = handle.mount_web_island(
        WebIsland::new("summary", board_view).fit_content_height().transparent(true),
    );
    assert_eq!(island_handle.canvas_id(), "summary");
    let queued = island_a.take_queued_islands();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].0.canvas_id(), "summary");
    assert!(queued[0].0.fit_content_height);
    assert!(queued[0].0.transparent);

    // Simulate live mount + redraw request + clean idempotent unmount.
    let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let woken_ref = Arc::clone(&woken);
    queued[0].1.inner.connect(Arc::new(move || {
        woken_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    queued[0].1.inner.mark_mounted(true);
    assert!(island_handle.is_mounted());

    island_handle.request_redraw();
    assert!(queued[0].1.inner.take_redraw_requested());
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 1);

    island_handle.unmount();
    assert!(!island_handle.is_mounted());
    assert!(queued[0].1.inner.unmount_requested());
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 2);

    // Second unmount and post-unmount redraw are no-ops.
    island_handle.unmount();
    island_handle.request_redraw();
    assert_eq!(woken.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn island_registry_guards_duplicates_frees_on_unmount_and_exits_when_last_leaves() {
    let mut reg = IslandRegistry::new(Some("list".into()), true, true);
    assert!(reg.register(1, "").is_err(), "empty canvas_id rejected");
    assert!(reg.register(1, "list").is_err(), "duplicate of primary canvas rejected");
    assert!(reg.register(1, "board").is_ok());
    assert!(reg.register(2, "board").is_err(), "duplicate of sibling island rejected");
    assert!(reg.can_attach_inline_app(Some("chart"), true, false).unwrap());
    assert!(reg.can_attach_inline_app(Some("board"), true, false).is_err());
    assert!(!reg.can_attach_inline_app(Some("chart"), false, false).unwrap(), "full-viewport app does not attach as island");
    assert!(!reg.can_attach_inline_app(Some("chart"), true, true).unwrap(), "web_document does not attach as island");

    // Retiring primary leaves island 1 alive; loop must not exit yet.
    reg.retire_primary();
    assert!(!reg.should_exit_loop());
    assert!(!reg.has_canvas("list"), "retired primary canvas_id freed for remount");

    // Unmounting island 1 frees its canvas_id and lets the loop exit.
    assert!(reg.unregister(1));
    assert!(!reg.has_canvas("board"));
    assert!(reg.should_exit_loop());

    // Remounting onto the previously unmounted canvas_id succeeds cleanly.
    assert!(reg.register(3, "board").is_ok());
    assert!(!reg.should_exit_loop());
}

#[test]
fn shared_web_island_exposes_canvas_id_as_window_key() {
    #[derive(Default)]
    struct KeyState {
        press_key: Option<String>,
        focus_key: Option<String>,
    }

    fn view(_s: &KeyState, cx: &mut Cx<KeyState>) -> El {
        let key = cx.window_key().unwrap_or("none").to_owned();
        el().key(format!("island-{key}"))
            .w(120.0)
            .h(40.0)
            .on_press(|s: &mut KeyState, tx: &mut crate::Tx| {
                s.press_key = tx.window_key().map(str::to_owned);
            })
    }

    let spec = AppSpec::new("Web", (200.0, 80.0), KeyState::default, view);
    let app = App::new(spec);
    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake.clone(),
    );
    rt.core_mut().set_window_key(Some("main"));
    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false,
    };
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let island = WebIsland::new("board", view)
        .size((200.0, 80.0))
        .on_focus(|s: &mut KeyState, _focused, tx| {
            s.focus_key = tx.window_key().map(str::to_owned);
        });
    let mut sibling = primary.spawn_sibling(&island, (200.0, 80.0), Env::new(false, 1.0), wake);

    assert_eq!(primary.rt().window_key(), Some("main"));
    assert_eq!(sibling.rt().window_key(), Some("board"));

    primary.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    sibling.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(primary.rt().find("island-main").is_some());
    assert!(sibling.rt().find("island-board").is_some());

    let (x, y) = sibling.rt().find("island-board").unwrap();
    sibling.with_driver(&mut |core, app| {
        core.pointer_down(app, x, y);
        core.pointer_up(app, x, y);
        core.window_focus(app, true);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(sibling.state.state.borrow().press_key.as_deref(), Some("board"));
    assert_eq!(sibling.state.state.borrow().focus_key.as_deref(), Some("board"));
}

#[test]
fn local_only_handler_el_poll_update_and_focus_in_island_a_do_not_dirty_island_b() {
    use crate::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

    #[derive(Default)]
    struct LocalState {
        shared: i32,
        local_clicks: i32,
        el_clicks: i32,
        filter: TextEdit,
        poll_local: bool,
    }

    fn island_a_view(s: &LocalState, _: &mut Cx<LocalState>) -> El {
        col().key("a-root").w(240.0).h(200.0).children([
            el().key("tx-local-btn")
                .w(120.0)
                .h(30.0)
                .on_press(|st: &mut LocalState, tx: &mut Tx| {
                    st.local_clicks += 1;
                    tx.local_only();
                })
                .child(text(format!("Local: {}", s.local_clicks))),
            el().key("el-local-btn")
                .w(120.0)
                .h(30.0)
                .on_press(|st: &mut LocalState| {
                    st.el_clicks += 1;
                })
                .local_only(true),
            text_input(&s.filter, TextStyle::new(14.0, 400.0))
                .on_edit(|st: &mut LocalState| &mut st.filter)
                .local_only(true)
                .key("local-field")
                .w(160.0)
                .h(30.0),
            el().key("focus-only").focusable(true).w(120.0).h(30.0),
            el().key("shared-btn")
                .w(120.0)
                .h(30.0)
                .on_press(|st: &mut LocalState| {
                    st.shared += 1;
                }),
        ])
    }

    fn island_b_view(s: &LocalState, _: &mut Cx<LocalState>) -> El {
        el().key("b-root").w(200.0).h(80.0).child(text(format!("Shared: {}", s.shared)))
    }

    fn poll_local(s: &mut LocalState, _: f64, tx: &mut crate::Tx) -> bool {
        if s.poll_local {
            s.poll_local = false;
            s.local_clicks += 1;
            tx.local_only();
            true
        } else {
            false
        }
    }

    let mut spec = AppSpec::new("LocalIslands", (240.0, 200.0), LocalState::default, island_a_view);
    spec.poll = Some(poll_local);
    let app = App::new(spec).canvas_id("a");
    let handle = app.handle();
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (240.0, 200.0),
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
    };
    let mut island_a = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let notifies = Rc::new(Cell::new(0u32));
    let notify_ref = Rc::clone(&notifies);
    island_a.set_on_mutate(move |_| notify_ref.set(notify_ref.get() + 1));
    let mut island_b = island_a.spawn_sibling(
        &WebIsland::new("b", island_b_view).size((200.0, 80.0)),
        (200.0, 80.0),
        Env::new(false, 1.0),
        wake,
    );

    island_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    island_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    notifies.set(0);

    // 1. Tx::local_only() press commits Island A without notifying Island B.
    let commits_a = island_a.rt().stats.commits;
    let (bx, by) = island_a.rt().find("tx-local-btn").unwrap();
    island_a.with_driver(&mut |core, app| {
        core.pointer_down(app, bx, by);
        core.pointer_up(app, bx, by);
        core.frame(app, 0.016);
    });
    assert_eq!(island_a.state.state.borrow().local_clicks, 1);
    assert_eq!(island_a.rt().stats.commits, commits_a + 1, "Island A commits on tx.local_only()");
    assert_eq!(notifies.get(), 0, "tx.local_only() must not notify sibling island");
    assert!(!island_b.sync_from_shared());

    // 2. El::local_only(true) on_press and text_input on_edit commit Island A without notifying Island B.
    let (ex, ey) = island_a.rt().find("el-local-btn").unwrap();
    let (fx, fy) = island_a.rt().find("local-field").unwrap();
    island_a.with_driver(&mut |core, app| {
        core.pointer_down(app, ex, ey);
        core.pointer_up(app, ex, ey);
        core.frame(app, 0.016);
        core.pointer_down(app, fx, fy);
        core.pointer_up(app, fx, fy);
        core.frame(app, 0.016);
        core.key(KeyEvent { key: Key::Text("q".into()), mods: Mods::default() });
        core.frame(app, 0.016);
    });
    assert_eq!(island_a.state.state.borrow().el_clicks, 1);
    assert_eq!(island_a.state.state.borrow().filter.text, "q");
    assert_eq!(notifies.get(), 0, "El::local_only(true) on_press/on_edit must not notify sibling island");
    assert!(!island_b.sync_from_shared());

    // 3. Pure-local focus change does not notify Island B.
    let (cx, cy) = island_a.rt().find("focus-only").unwrap();
    island_a.with_driver(&mut |core, app| {
        core.pointer_down(app, cx, cy);
        core.pointer_up(app, cx, cy);
        core.frame(app, 0.016);
    });
    assert_eq!(notifies.get(), 0, "pure-local FocusControl must not notify sibling island");
    assert!(!island_b.sync_from_shared());

    // 4. AppHandle::update + poll with tx.local_only() stay local to Island A.
    handle.update(|s, tx| {
        s.poll_local = true;
        tx.local_only();
    });
    assert!(island_a.drain_updates());
    assert_eq!(notifies.get(), 0, "local_only update must not notify sibling island");
    island_a.with_driver(&mut |core, app| { core.frame(app, 0.016); });
    assert_eq!(island_a.state.state.borrow().local_clicks, 2);
    assert_eq!(notifies.get(), 0, "local_only poll must not notify sibling island");
    assert!(!island_b.sync_from_shared());

    // 5. Same-frame local + shared actions DO notify Island B.
    let (sx, sy) = island_a.rt().find("shared-btn").unwrap();
    island_a.with_driver(&mut |core, app| {
        core.pointer_down(app, bx, by);
        core.pointer_up(app, bx, by);
        core.pointer_down(app, sx, sy);
        core.pointer_up(app, sx, sy);
        core.frame(app, 0.016);
    });
    assert_eq!(island_a.state.state.borrow().shared, 1);
    assert_eq!(notifies.get(), 1, "shared action in same frame must notify sibling island");
    assert!(island_b.sync_from_shared());
}

#[test]
fn window_key_for_island_preserves_canvas_id_and_synthesizes_when_blank() {
    assert_eq!(window_key_for_island("chart", 7), "chart");
    assert_eq!(window_key_for_island("", 42), "canvas-42");
    assert_eq!(window_key_for_island("   ", 9), "canvas-9");
}

#[test]
fn island_registry_supports_element_mounts_alongside_id_mounts_without_false_id_collisions() {
    // Primary mounted via direct HtmlCanvasElement (no global ID claimed) stays inline.
    let mut reg = IslandRegistry::new(None, true, true);
    assert!(reg.can_attach_inline_element(true, false));
    assert!(!reg.can_attach_inline_element(false, false), "full-viewport app does not attach");
    assert!(!reg.can_attach_inline_element(true, true), "web_document does not attach");
    assert!(reg.can_attach_inline_app(Some("chart"), true, false).unwrap());

    // Two direct-element islands (e.g. Web Components with duplicate local id="chart" inside
    // separate shadow roots) both register cleanly without claiming the global "chart" ID.
    assert!(reg.register_target(10, None).is_ok());
    assert!(reg.register_target(11, None).is_ok());
    assert!(!reg.has_canvas("chart"), "element mounts do not claim global IDs");

    // An ID-targeted island can still claim "chart" (for example in light DOM) once.
    assert!(reg.register_target(12, Some("chart")).is_ok());
    assert!(reg.register_target(13, Some("chart")).is_err(), "duplicate ID mount still rejected");

    // Retiring primary and unregistering the ID island keeps the loop alive while element
    // islands remain mounted.
    reg.retire_primary();
    assert!(reg.unregister(12));
    assert!(!reg.has_canvas("chart"));
    assert!(!reg.should_exit_loop(), "element islands still keep loop alive");

    assert!(reg.unregister(10));
    assert!(!reg.should_exit_loop());
    assert!(reg.unregister(11));
    assert!(reg.should_exit_loop(), "loop exits once last element island unmounts");
}

#[test]
fn shared_web_island_without_id_synthesizes_deterministic_window_key() {
    fn view(_s: &CounterState, cx: &mut Cx<CounterState>) -> El {
        el().key(cx.window_key().unwrap_or("missing").to_owned()).w(100.0).h(40.0)
    }
    let spec = AppSpec::new("Web", (100.0, 40.0), CounterState::default, view);
    let app = App::new(spec);
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (100.0, 40.0),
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
    };
    let primary = SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let (state, defaults) = primary.sibling_blueprint();
    let island = WebIsland::new("", view);
    let synthetic_key = window_key_for_island(island.canvas_id(), 17);
    assert_eq!(synthetic_key, "canvas-17");
    let mut sibling = SharedIslandRuntime::new_sibling(
        state,
        defaults,
        &island,
        &synthetic_key,
        (100.0, 40.0),
        Env::new(false, 1.0),
        wake,
    );
    assert_eq!(sibling.rt().window_key(), Some("canvas-17"));
    sibling.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    assert!(sibling.rt().find("canvas-17").is_some());
}
