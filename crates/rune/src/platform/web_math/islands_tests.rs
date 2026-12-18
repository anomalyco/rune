use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{App, AppSpec, Cx, El, Env, Tx, WebIsland, col, el, text};
use super::{IslandRegistry, SharedIslandDefaults, SharedIslandRuntime};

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
    assert_eq!(island_a.state.borrow().count, 1);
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
    assert_eq!(island_a.state.borrow().live_moves, 1);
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
    assert_eq!(island_a.state.borrow().count, 42);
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
    assert_eq!(island_a.state.borrow().count, 7);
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
        keep_awake: false, inhibit_shortcuts: false,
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
    assert_eq!(sibling.state.borrow().press_key.as_deref(), Some("board"));
    assert_eq!(sibling.state.borrow().focus_key.as_deref(), Some("board"));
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
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto,
        web_idle_surface_reconfigure: None, whole_frames: false,
        prewarm_effects: crate::PrewarmEffects::NONE,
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
    assert_eq!(island_a.state.borrow().local_clicks, 1);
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
    assert_eq!(island_a.state.borrow().el_clicks, 1);
    assert_eq!(island_a.state.borrow().filter.text, "q");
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
    assert_eq!(island_a.state.borrow().local_clicks, 2);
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
    assert_eq!(island_a.state.borrow().shared, 1);
    assert_eq!(notifies.get(), 1, "shared action in same frame must notify sibling island");
    assert!(island_b.sync_from_shared());
}

#[test]
fn shared_island_and_primary_both_run_on_frame_drawn_with_independent_trees_and_live_state() {
    use std::sync::Mutex;

    let primary_log: Arc<Mutex<Vec<(Option<String>, i32, bool, bool)>>> = Arc::default();
    let primary_sink = Arc::clone(&primary_log);

    let spec = AppSpec::new("IslandsFrameDrawn", (200.0, 80.0), CounterState::default, list_view);
    let mut app = App::new(spec)
        .canvas_id("list")
        .on_frame_drawn(move |rt| {
            let has_list = rt.elements().iter().any(|e| e.key.as_deref() == Some("list-root"));
            let has_board = rt.elements().iter().any(|e| e.key.as_deref() == Some("board-root"));
            primary_sink
                .lock()
                .unwrap()
                .push((rt.window_key().map(str::to_owned), rt.state.count, has_list, has_board));
        });

    let sibling_log: Arc<Mutex<Vec<(Option<String>, i32, bool, bool)>>> = Arc::default();
    let sibling_sink = Arc::clone(&sibling_log);
    let island_handle = app.web_island_with(
        WebIsland::new("board", board_view)
            .size((300.0, 100.0))
            .on_frame_drawn(move |rt| {
                let has_list = rt.elements().iter().any(|e| e.key.as_deref() == Some("list-root"));
                let has_board = rt.elements().iter().any(|e| e.key.as_deref() == Some("board-root"));
                sibling_sink
                    .lock()
                    .unwrap()
                    .push((rt.window_key().map(str::to_owned), rt.state.count, has_list, has_board));
            }),
    );

    assert!(super::app_uses_shared_islands(&app));
    assert!(super::check_pending_web_app(&mut app).is_ok());
    assert_eq!(island_handle.mount_error(), None);

    let mut initial = std::mem::take(&mut app.web_islands);
    assert_eq!(initial.len(), 1);
    let (mut island_spec, _handle) = initial.remove(0);
    let mut sibling_hook: Option<crate::frame::encoded::OnFrameDrawn<CounterState>> =
        island_spec.on_frame_drawn.take().map(|f| f as crate::frame::encoded::OnFrameDrawn<CounterState>);
    assert!(sibling_hook.is_some());

    let app_handle = app.handle();
    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, _, mut primary_hook, spec_fonts) =
        crate::platform::web_math::start_web_runtime(
            app,
            (200.0, 80.0),
            Env::new(false, 1.0),
            wake.clone(),
            wake.clone(),
        );
    assert!(primary_hook.is_some());
    rt.core_mut().set_window_key(Some("main"));

    let defaults = SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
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
    let mut sibling = primary.spawn_sibling(&island_spec, (300.0, 100.0), Env::new(false, 1.0), wake);

    // Frame 1: both draw with initial count = 0 and independent element trees.
    frame_island(&mut primary, 0.0);
    primary.with_runtime_temporarily(|rt| primary_hook.as_mut().unwrap()(rt));
    frame_island(&mut sibling, 0.0);
    sibling.with_runtime_temporarily(|rt| sibling_hook.as_mut().unwrap()(rt));

    // Mutate shared S via AppHandle::update -> primary drains, sibling syncs, both re-frame.
    app_handle.update(|s, _| s.count = 9);
    assert!(primary.drain_updates());
    assert!(sibling.sync_from_shared());
    frame_island(&mut primary, 1.0 / 60.0);
    primary.with_runtime_temporarily(|rt| primary_hook.as_mut().unwrap()(rt));
    frame_island(&mut sibling, 1.0 / 60.0);
    sibling.with_runtime_temporarily(|rt| sibling_hook.as_mut().unwrap()(rt));

    assert_eq!(
        *primary_log.lock().unwrap(),
        vec![
            (Some("main".into()), 0, true, false),
            (Some("main".into()), 9, true, false),
        ],
    );
    assert_eq!(
        *sibling_log.lock().unwrap(),
        vec![
            (Some("board".into()), 0, false, true),
            (Some("board".into()), 9, false, true),
        ],
    );
}

#[test]
fn with_runtime_temporarily_restores_state_and_core_on_panic() {
    let (mut primary, mut sibling, handle, _) = make_pair(None);
    primary.rt_mut().set_window_key(Some("main"));
    handle.update(|s, _| s.count = 5);
    assert!(primary.drain_updates());
    assert!(sibling.sync_from_shared());
    frame_island(&mut primary, 0.0);
    frame_island(&mut sibling, 0.0);

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        primary.with_runtime_temporarily(|rt| {
            assert_eq!(rt.window_key(), Some("main"));
            assert_eq!(rt.state.count, 5);
            panic!("boom inside on_frame_drawn");
        });
    }));
    assert!(unwound.is_err());

    // Core, hooks, and shared state must all be intact after unwind.
    assert_eq!(primary.rt().window_key(), Some("main"));
    assert_eq!(primary.state.borrow().count, 5);
    assert_eq!(sibling.state.borrow().count, 5);

    // Subsequent frames and temporary borrows on both primary and sibling succeed cleanly.
    handle.update(|s, _| s.count = 11);
    assert!(primary.drain_updates());
    assert!(sibling.sync_from_shared());
    frame_island(&mut primary, 1.0 / 60.0);
    frame_island(&mut sibling, 1.0 / 60.0);
    assert_eq!(primary.with_runtime_temporarily(|rt| rt.state.count), 11);
    assert_eq!(sibling.with_runtime_temporarily(|rt| rt.state.count), 11);
}

#[test]
fn pending_and_runtime_reject_shared_islands_for_compositor_and_playground() {
    struct NoopCompositor;
    impl crate::compose::Compositor<CounterState> for NoopCompositor {
        fn render(&mut self, f: &mut crate::compose::Frame<'_, CounterState>) {
            f.draw_ui();
        }
    }

    // 1. Compositor + App::web_island -> startup check fails and populates mount_error().
    let mut comp_initial = App::new(AppSpec::new("CompInit", (200.0, 80.0), CounterState::default, list_view))
        .compositor(NoopCompositor);
    let h_comp_initial = comp_initial.web_island("side-a", board_view);
    assert!(!super::app_uses_shared_islands(&comp_initial));
    assert_eq!(super::unsupported_islands_reason(&comp_initial), "custom compositor");
    let err = super::check_pending_web_app(&mut comp_initial).unwrap_err();
    assert_eq!(err, super::SHARED_ISLANDS_UNSUPPORTED_ERR);
    assert!(!h_comp_initial.is_mounted());
    assert_eq!(h_comp_initial.mount_error().as_deref(), Some(super::SHARED_ISLANDS_UNSUPPORTED_ERR));

    // 2. Compositor + pre-startup AppHandle::mount_web_island -> startup check fails too.
    let mut comp_pre = App::new(AppSpec::new("CompPre", (200.0, 80.0), CounterState::default, list_view))
        .compositor(NoopCompositor);
    let h_comp_pre = comp_pre.handle().mount_web_island(WebIsland::new("side-b", board_view));
    assert!(comp_pre.shared.has_web_islands());
    let err = super::check_pending_web_app(&mut comp_pre).unwrap_err();
    assert_eq!(err, super::SHARED_ISLANDS_UNSUPPORTED_ERR);
    assert!(!h_comp_pre.is_mounted());
    assert_eq!(h_comp_pre.mount_error().as_deref(), Some(super::SHARED_ISLANDS_UNSUPPORTED_ERR));
    assert!(!comp_pre.shared.has_web_islands());

    // 3. Playground + App::web_island and pre-startup AppHandle::mount_web_island -> rejected.
    let mut pg_app = App::new(AppSpec::new("PgInit", (200.0, 80.0), CounterState::default, list_view))
        .playground(crate::Playground::new());
    let h_pg_a = pg_app.web_island("pg-a", board_view);
    let h_pg_b = pg_app.handle().mount_web_island(WebIsland::new("pg-b", board_view));
    assert!(!super::app_uses_shared_islands(&pg_app));
    assert_eq!(super::unsupported_islands_reason(&pg_app), "playground");
    let err = super::check_pending_web_app(&mut pg_app).unwrap_err();
    assert_eq!(err, super::SHARED_ISLANDS_UNSUPPORTED_ERR);
    assert!(!h_pg_a.is_mounted());
    assert!(!h_pg_b.is_mounted());
    assert!(h_pg_a.mount_error().is_some());
    assert!(h_pg_b.mount_error().is_some());

    // 4. Runtime TypedWebApp rejection when mount_web_island is called after startup.
    let mut comp_runtime = App::new(AppSpec::new("CompRun", (200.0, 80.0), CounterState::default, list_view))
        .compositor(NoopCompositor);
    assert!(super::check_pending_web_app(&mut comp_runtime).is_ok());
    let reason = super::unsupported_islands_reason(&comp_runtime);
    let handle = comp_runtime.handle();
    let shared = Arc::clone(&comp_runtime.shared);
    let dynamic_island = handle.mount_web_island(WebIsland::new("late-canvas", board_view));
    assert!(shared.has_web_islands());
    let mut reported = Vec::new();
    let rejected = super::reject_queued_web_islands(&shared, reason, |id, msg| {
        reported.push((id.to_owned(), msg.to_owned()));
    });
    assert_eq!(rejected, 1);
    assert!(!shared.has_web_islands());
    assert!(!dynamic_island.is_mounted());
    let mount_err = dynamic_island.mount_error().expect("dynamic rejection must record mount_error");
    assert!(mount_err.contains("#late-canvas"));
    assert!(mount_err.contains("custom compositor"));
    assert_eq!(reported, vec![("late-canvas".into(), mount_err)]);

    // 5. Same runtime rejection path for playground.
    let mut pg_runtime = App::new(AppSpec::new("PgRun", (200.0, 80.0), CounterState::default, list_view))
        .playground(crate::Playground::new());
    assert!(super::check_pending_web_app(&mut pg_runtime).is_ok());
    let pg_reason = super::unsupported_islands_reason(&pg_runtime);
    let pg_island = pg_runtime.handle().mount_web_island(WebIsland::new("pg-late", board_view));
    let mut pg_reported = Vec::new();
    assert_eq!(
        super::reject_queued_web_islands(&pg_runtime.shared, pg_reason, |id, msg| {
            pg_reported.push((id.to_owned(), msg.to_owned()));
        }),
        1,
    );
    assert!(!pg_island.is_mounted());
    let pg_err = pg_island.mount_error().expect("playground rejection must record mount_error");
    assert!(pg_err.contains("#pg-late"));
    assert!(pg_err.contains("playground"));
    assert_eq!(pg_reported, vec![("pg-late".into(), pg_err)]);
}

#[test]
fn web_island_cpu_first_inherits_parent_default_and_supports_per_island_override() {
    use crate::platform::web_math::cpu_canvas::{resolve_island_cpu_first, resolve_web_start};
    use crate::window::WebStart;
    use crate::{CpuFirst, GpuLossPolicy};

    // Unconfigured WebIsland inherits the owning App's CpuFirst default.
    let inherited = WebIsland::new("panel-a", board_view);
    assert_eq!(inherited.cpu_first, None);
    assert_eq!(resolve_island_cpu_first(inherited.cpu_first, CpuFirst::Only), CpuFirst::Only);
    assert_eq!(resolve_island_cpu_first(inherited.cpu_first, CpuFirst::Auto), CpuFirst::Auto);

    // Explicit WebIsland::cpu_first overrides the parent App's setting per island.
    let cpu_only = WebIsland::new("panel-b", board_view).cpu_first(CpuFirst::Only);
    assert_eq!(cpu_only.cpu_first, Some(CpuFirst::Only));
    let resolved_cpu = resolve_island_cpu_first(cpu_only.cpu_first, CpuFirst::Auto);
    assert_eq!(resolved_cpu, CpuFirst::Only);
    assert_eq!(
        resolve_web_start(resolved_cpu, None, false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );

    let gpu_override = WebIsland::new("panel-c", board_view).cpu_first(CpuFirst::Off);
    let resolved_gpu = resolve_island_cpu_first(gpu_override.cpu_first, CpuFirst::Only);
    assert_eq!(resolved_gpu, CpuFirst::Off);
    assert_eq!(
        resolve_web_start(resolved_gpu, None, false, true, GpuLossPolicy::Recover, false),
        WebStart::GpuFirst,
    );
    // globalThis.RUNE_CPU_FIRST="only" still overrides per-island settings without a rebuild.
    assert_eq!(
        resolve_web_start(resolved_gpu, Some("only"), false, true, GpuLossPolicy::Recover, false),
        WebStart::CpuOnly,
    );
}

#[test]
fn sibling_island_unmount_keeps_shared_core_visible_until_last_owner_closes() {
    use super::should_mark_shared_invisible_on_close;

    // Shared-state sibling unmounting while primary or another sibling remains stays visible.
    assert!(!should_mark_shared_invisible_on_close(true, true, true));
    assert!(!should_mark_shared_invisible_on_close(false, true, true));
    assert!(!should_mark_shared_invisible_on_close(true, false, false));
    assert!(!should_mark_shared_invisible_on_close(true, false, true));

    // Only the last mounted owner of a SharedCore marks it invisible.
    assert!(should_mark_shared_invisible_on_close(false, false, true));
    assert!(should_mark_shared_invisible_on_close(false, false, false));
    assert!(should_mark_shared_invisible_on_close(false, true, false));

    // Verify against a real SharedCore shared by a primary canvas and two sibling islands.
    let shared = Arc::new(crate::app::SharedCore::default());
    shared.set_visible(true);
    let mut reg = IslandRegistry::new(Some("main".into()), true, true);
    reg.register(1, "island-a").unwrap();
    reg.register(2, "island-b").unwrap();

    // Unmount island-a while primary and island-b remain mounted: SharedCore stays visible.
    assert!(reg.unregister(1));
    if should_mark_shared_invisible_on_close(true, true, reg.primary_alive()) {
        shared.set_visible(false);
    }
    assert!(shared.is_visible(), "remaining sibling island and primary must stay visible");

    // Unmount island-b while primary remains mounted: SharedCore still stays visible.
    assert!(reg.unregister(2));
    if should_mark_shared_invisible_on_close(false, true, reg.primary_alive()) {
        shared.set_visible(false);
    }
    assert!(shared.is_visible(), "primary sharing SharedCore must stay visible");

    // Retire primary (last owner): SharedCore transitions to invisible.
    reg.retire_primary();
    if should_mark_shared_invisible_on_close(false, true, reg.primary_alive()) {
        shared.set_visible(false);
    }
    assert!(!shared.is_visible());
}
