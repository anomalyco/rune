//! Headless multi-island tests for targeted `AppHandle::update_island` /
//! `AppHandle::update_island_if` updates (#7478): focus isolation across sibling islands,
//! full `Tx` parity (`focus*`, `blur`, `scroll_into_view`, `announce`), shared-state fan-out,
//! pre-mount FIFO queueing, and unmount / mount-failure / foreign-app queue purging.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Weak, atomic::{AtomicUsize, Ordering}};

use crate::runtime::web_a11y::A11yMirror;
use crate::{App, AppHandle, AppSpec, Cx, El, Env, IslandHandle, LiveRegion, ScrollSpec, Tx, WebIsland, col, el, text};

use super::{SharedIslandDefaults, SharedIslandRuntime, drain_runtime_island_updates_checked};

#[derive(Default)]
struct MultiState {
    count: i32,
    local_only_hits: i32,
    show_delayed: bool,
    fifo_log: Vec<u32>,
    focus_log: Vec<(String, bool)>,
    observed_window_key: Option<String>,
    observed_focused: Option<String>,
}

fn focusable_btn(key: &'static str, label: impl Into<String>) -> El {
    el().key(key)
        .w(120.0)
        .h(32.0)
        .focusable(true)
        .on_focus_change(move |s: &mut MultiState, focused: bool, tx: &mut Tx| {
            s.focus_log.push((key.to_owned(), focused));
            tx.local_only();
        })
        .child(text(label.into()))
}

fn view_island_a(s: &MultiState, _cx: &mut Cx<MultiState>) -> El {
    let rows = (0..12).map(|i| {
        el().key(format!("a-row-{i}"))
            .w(180.0)
            .h(30.0)
            .child(text(format!("A row {i}: {}", s.count)))
    });
    col().key("root-a")
        .w(220.0)
        .h(200.0)
        .child(focusable_btn("btn-a1", format!("A1: {}", s.count)))
        .child(focusable_btn("btn-a2", "A2"))
        .child(
            col().key("scroll-a")
                .w(200.0)
                .h(90.0)
                .scroll(ScrollSpec::default())
                .child(col().w(200.0).children(rows)),
        )
}

fn view_island_b(s: &MultiState, _cx: &mut Cx<MultiState>) -> El {
    let rows = (0..12).map(|i| {
        el().key(format!("b-row-{i}"))
            .w(180.0)
            .h(30.0)
            .child(text(format!("B row {i}: {}", s.count)))
    });
    let mut root = col()
        .key("root-b")
        .w(220.0)
        .h(240.0)
        .child(focusable_btn("btn-b1", format!("B1: {}", s.count)))
        .child(focusable_btn("btn-b2", "B2"))
        .child(
            col().key("scope-b")
                .w(200.0)
                .h(70.0)
                .child(focusable_btn("scoped-item", "Scoped 1"))
                .child(focusable_btn("scoped-next", "Scoped 2")),
        )
        .child(
            col().key("scroll-b")
                .w(200.0)
                .h(90.0)
                .scroll(ScrollSpec::default())
                .child(col().w(200.0).children(rows)),
        );
    if s.show_delayed {
        root = root.child(focusable_btn("delayed-b", "Delayed"));
    }
    root
}

fn view_island_c(s: &MultiState, _cx: &mut Cx<MultiState>) -> El {
    col().key("root-c")
        .w(220.0)
        .h(120.0)
        .child(focusable_btn("btn-c1", format!("C1: {}", s.count)))
}

struct MultiHarness {
    primary: SharedIslandRuntime<MultiState>,
    island_b: SharedIslandRuntime<MultiState>,
    island_b_handle: IslandHandle,
    handle: AppHandle<MultiState>,
    notifies: Rc<Cell<u32>>,
}

fn build_harness() -> MultiHarness {
    let spec = AppSpec::new("MultiIsland", (220.0, 200.0), MultiState::default, view_island_a);
    let mut app = App::new(spec).canvas_id("island-a");
    let handle = app.handle();
    let island_b_handle = app.web_island_with(
        WebIsland::new("island-b", view_island_b).size((220.0, 240.0)),
    );
    let mut initial = std::mem::take(&mut app.web_islands);
    let (island_b_spec, _) = initial.remove(0);

    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (220.0, 200.0),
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
    let notifies = Rc::new(Cell::new(0u32));
    let notifies_cb = Rc::clone(&notifies);
    primary.set_on_mutate(move |_group_id| {
        notifies_cb.set(notifies_cb.get() + 1);
    });
    let island_b = primary.spawn_sibling(&island_b_spec, (220.0, 240.0), Env::new(false, 1.0), wake);

    MultiHarness {
        primary,
        island_b,
        island_b_handle,
        handle,
        notifies,
    }
}

fn frame_island(island: &mut SharedIslandRuntime<MultiState>, dt: f64) -> bool {
    let mut animating = false;
    island.with_driver(&mut |core, app| {
        animating = core.frame(app, dt);
    });
    animating
}

fn drain_targeted(
    island: &mut SharedIslandRuntime<MultiState>,
    handle: &IslandHandle,
) -> (bool, bool) {
    let is_alive = || !handle.inner.is_closed();
    island.drain_island_updates_checked(handle.inner.id(), &is_alive)
}

#[test]
fn targeted_focus_into_island_b_does_not_disturb_island_a() {
    let mut h = build_harness();
    frame_island(&mut h.primary, 0.0);
    frame_island(&mut h.island_b, 0.0);

    // Focus a control in Island A through the primary AppHandle::update_if.
    h.handle.update_if(|_, tx| {
        tx.focus("btn-a1", true);
        false
    });
    let (had_a, stale_a) = h.primary.drain_updates_checked();
    assert!(had_a && stale_a);
    frame_island(&mut h.primary, 0.016);
    assert!(h.primary.rt().has_focus(), "Island A should hold focus on btn-a1");
    assert!(!h.island_b.rt().has_focus(), "Island B starts unfocused");

    let a_commits_before = h.primary.rt().stats.commits;
    let notifies_before = h.notifies.get();

    // Target keyboard focus into Island B without mutating shared state S.
    h.handle.update_island_if(&h.island_b_handle, |s, tx| {
        s.observed_window_key = tx.window_key().map(str::to_owned);
        tx.focus("btn-b1", true);
        false
    });

    // Primary drain must NOT consume Island B's targeted queue.
    assert_eq!(h.primary.drain_updates_checked(), (false, false));

    // Island B drains its targeted queue and latches focus without notifying Island A.
    let (had_b, stale_b) = drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert!(had_b, "Island B must receive its targeted update");
    assert!(stale_b, "Tx::focus must mark Island B stale so it commits");
    assert_eq!(
        h.notifies.get(),
        notifies_before,
        "update_island_if returning false must not dirty sibling islands",
    );
    assert!(!h.primary.sync_from_shared(), "Island A must stay in sync");
    assert_eq!(h.primary.rt().stats.commits, a_commits_before);

    // Commit Island B and verify focus & a11y focus mirror updated on B while A is untouched.
    frame_island(&mut h.island_b, 0.016);
    assert!(h.island_b.rt().has_focus(), "Island B must now hold focus on btn-b1");
    assert!(h.primary.rt().has_focus(), "Island A must retain its focus undisturbed");
    assert_eq!(h.notifies.get(), notifies_before, "local focus commit on B must not dirty A");
    assert!(!h.primary.sync_from_shared(), "Island A must remain in sync after B focuses");
    assert_eq!(h.primary.rt().stats.commits, a_commits_before);
    assert_eq!(
        h.island_b.state.borrow().focus_log,
        vec![("btn-a1".to_owned(), true), ("btn-b1".to_owned(), true)],
        "focusing btn-b1 on Island B must fire its focus handler without blurring btn-a1 on Island A",
    );
    assert_eq!(
        h.island_b.state.borrow().observed_window_key.as_deref(),
        Some("island-b"),
    );

    let mut mirror_b = A11yMirror::default();
    let focus_json = h
        .island_b
        .rt()
        .web_a11y_focus(&mut mirror_b)
        .expect("Island B must emit web_a11y_focus payload for aria-activedescendant");
    assert!(!focus_json.is_empty(), "a11y focus payload must be non-empty");

    // Verify Tx::focused() inside a follow-up targeted update reports "btn-b1" on B and "btn-a1" on A.
    h.handle.update_island_if(&h.island_b_handle, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        false
    });
    assert!(drain_targeted(&mut h.island_b, &h.island_b_handle).0);
    assert_eq!(h.island_b.state.borrow().observed_focused.as_deref(), Some("btn-b1"));

    h.handle.update_if(|s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        false
    });
    assert!(h.primary.drain_updates_checked().0);
    assert_eq!(h.primary.state.borrow().observed_focused.as_deref(), Some("btn-a1"));
}

#[test]
fn targeted_tx_parity_focus_variants_blur_scroll_and_announce() {
    let mut h = build_harness();
    frame_island(&mut h.primary, 0.0);
    frame_island(&mut h.island_b, 0.0);

    // Focus Island A so we can prove Island B's blur / focus / scroll / announce never disturb A.
    h.handle.update_if(|_, tx| {
        tx.focus("btn-a1", true);
        false
    });
    h.primary.drain_updates_checked();
    frame_island(&mut h.primary, 0.016);
    assert!(h.primary.rt().has_focus());

    // 1. Tx::focus_in + Tx::focus_next_in inside Island B.
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.focus_in("scope-b", "scoped-item", true);
        false
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    frame_island(&mut h.island_b, 0.016);
    h.handle.update_island_if(&h.island_b_handle, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        tx.focus_next_in("scope-b", true);
        false
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    assert_eq!(h.island_b.state.borrow().observed_focused.as_deref(), Some("scoped-item"));
    frame_island(&mut h.island_b, 0.016);
    h.handle.update_island_if(&h.island_b_handle, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        false
    });
    drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert_eq!(h.island_b.state.borrow().observed_focused.as_deref(), Some("scoped-next"));

    // 2. Tx::blur clears focus ONLY in Island B while Island A keeps focus.
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.blur();
        false
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    frame_island(&mut h.island_b, 0.016);
    assert!(!h.island_b.rt().has_focus(), "Island B must blur");
    assert!(h.primary.rt().has_focus(), "Island A must stay focused when Island B blurs");

    // 3. Tx::focus_when_shown waits until the delayed element renders in Island B.
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.focus_when_shown("delayed-b", true);
        false
    });
    drain_targeted(&mut h.island_b, &h.island_b_handle);
    frame_island(&mut h.island_b, 0.016);
    assert!(!h.island_b.rt().has_focus(), "delayed-b is not shown yet");

    h.handle.update_island(&h.island_b_handle, |s, _| {
        s.show_delayed = true;
    });
    drain_targeted(&mut h.island_b, &h.island_b_handle);
    frame_island(&mut h.island_b, 0.016);
    assert!(h.island_b.rt().has_focus(), "delayed-b must take focus once shown");

    // 4. Tx::scroll_into_view scrolls ONLY Island B's scroll viewport.
    assert_eq!(h.primary.rt().scroll_offset_f64("scroll-a"), Some((0.0, 0.0)));
    assert_eq!(h.island_b.rt().scroll_offset_f64("scroll-b"), Some((0.0, 0.0)));
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.instant();
        tx.scroll_into_view("b-row-11");
        false
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    frame_island(&mut h.island_b, 0.016);
    let (_, scroll_b_y) = h
        .island_b
        .rt()
        .scroll_offset_f64("scroll-b")
        .expect("scroll-b viewport");
    assert!(scroll_b_y > 0.0, "Island B must scroll to reveal b-row-11 (got y={scroll_b_y})");
    assert_eq!(
        h.primary.rt().scroll_offset_f64("scroll-a"),
        Some((0.0, 0.0)),
        "Island A's scroll viewport must remain untouched",
    );

    // 5. Tx::announce delivers live-region announcements ONLY to Island B (even when returning false).
    let mut cursor_a = 0u32;
    let mut cursor_b = 0u32;
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.announce("Focused island B", LiveRegion::Polite);
        false
    });
    let (had_ann, stale_ann) = drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert!(had_ann, "announce-only update_island_if must drain");
    assert!(!stale_ann, "announce-only update_island_if returning false stays quiet");

    let ann_b = h
        .island_b
        .rt_mut()
        .host
        .announcement
        .drain_pending_for_cursor(&mut cursor_b);
    let ann_a = h
        .primary
        .rt_mut()
        .host
        .announcement
        .drain_pending_for_cursor(&mut cursor_a);
    assert_eq!(ann_b, vec![("Focused island B".to_owned(), LiveRegion::Polite)]);
    assert!(ann_a.is_empty(), "Island A must not receive Island B's live-region announcement");
}

#[test]
fn shared_state_mutations_in_targeted_updates_fan_out_to_siblings() {
    let mut h = build_harness();
    frame_island(&mut h.primary, 0.0);
    frame_island(&mut h.island_b, 0.0);

    let a_commits_0 = h.primary.rt().stats.commits;

    // 1. `update_island` mutating S notifies sibling Island A.
    h.handle.update_island(&h.island_b_handle, |s, tx| {
        s.count += 10;
        tx.focus("btn-b1", true);
    });
    let (had, stale) = drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert!(had && stale);
    assert!(h.notifies.get() >= 1, "update_island must notify sibling state group");
    assert!(h.primary.sync_from_shared(), "Island A must become dirty when Island B mutates S");
    assert!(!h.island_b.sync_from_shared(), "Island B already sees its own bumped version");

    let notifies_before_a_frame = h.notifies.get();
    frame_island(&mut h.primary, 0.016);
    assert_eq!(h.primary.rt().stats.commits, a_commits_0 + 1);
    assert_eq!(h.primary.state.borrow().count, 10);
    assert_eq!(
        h.notifies.get(),
        notifies_before_a_frame,
        "Island A rebuild must not ping-pong back to Island B",
    );

    // 2. `update_island_if` returning `true` also fans out to Island A.
    let notifies_before_true = h.notifies.get();
    h.handle.update_island_if(&h.island_b_handle, |s, _| {
        s.count += 5;
        true
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    assert!(h.notifies.get() > notifies_before_true);
    assert!(h.primary.sync_from_shared());
    frame_island(&mut h.primary, 0.016);
    assert_eq!(h.primary.state.borrow().count, 15);

    // 3. `update_island_if` returning `false` does NOT fan out to Island A.
    let notifies_before_false = h.notifies.get();
    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.focus("btn-b2", true);
        false
    });
    assert_eq!(
        drain_targeted(&mut h.island_b, &h.island_b_handle),
        (true, true),
    );
    assert_eq!(h.notifies.get(), notifies_before_false);
    assert!(!h.primary.sync_from_shared());

    // 4. `tx.local_only()` suppresses sibling fan-out even from `update_island`.
    let notifies_before_local = h.notifies.get();
    h.handle.update_island(&h.island_b_handle, |s, tx| {
        s.local_only_hits += 1;
        tx.local_only();
    });
    assert!(drain_targeted(&mut h.island_b, &h.island_b_handle).0);
    assert_eq!(h.island_b.state.borrow().local_only_hits, 1);
    assert_eq!(h.notifies.get(), notifies_before_local);
    assert!(!h.primary.sync_from_shared());
}

#[test]
fn pre_mount_fifo_queue_drains_in_order_on_mount() {
    let spec = AppSpec::new("PreMount", (220.0, 200.0), MultiState::default, view_island_a);
    let mut app = App::new(spec).canvas_id("island-a");
    let handle = app.handle();
    let island_b_handle = app.web_island_with(
        WebIsland::new("island-b", view_island_b).size((220.0, 240.0)),
    );

    // Queue 3 targeted updates BEFORE the app starts or Island B mounts.
    handle.update_island(&island_b_handle, |s, _| {
        s.fifo_log.push(1);
    });
    handle.update_island(&island_b_handle, |s, tx| {
        s.fifo_log.push(2);
        tx.focus("btn-b1", true);
    });
    handle.update_island(&island_b_handle, |s, tx| {
        s.fifo_log.push(3);
        tx.focus("btn-b2", true);
    });
    assert_eq!(app.shared.island_update_count(island_b_handle.inner.id()), 3);

    // Start primary runtime and mount Island B, draining pre-mount targeted updates before Frame 0.
    let mut initial = std::mem::take(&mut app.web_islands);
    let (island_b_spec, _) = initial.remove(0);
    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (220.0, 200.0),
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
    let mut primary = SharedIslandRuntime::from_primary(
        rt,
        Arc::clone(&shared),
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    // Primary startup update drain must NOT touch Island B's pre-mount targeted queue.
    assert_eq!(primary.drain_updates_checked(), (false, false));
    assert_eq!(shared.island_update_count(island_b_handle.inner.id()), 3);

    let mut island_b = primary.spawn_sibling(&island_b_spec, (220.0, 240.0), Env::new(false, 1.0), wake);
    let (had, stale) = drain_targeted(&mut island_b, &island_b_handle);
    assert!(had && stale);
    assert_eq!(shared.island_update_count(island_b_handle.inner.id()), 0);
    assert_eq!(shared.total_island_update_queues(), 0);
    assert_eq!(island_b.state.borrow().fifo_log, vec![1, 2, 3]);

    // Frame 0 commits on Island B with the final FIFO focus request ("btn-b2") applied.
    frame_island(&mut island_b, 0.0);
    assert!(island_b.rt().has_focus());
    handle.update_island_if(&island_b_handle, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        false
    });
    drain_targeted(&mut island_b, &island_b_handle);
    assert_eq!(island_b.state.borrow().observed_focused.as_deref(), Some("btn-b2"));
}

#[test]
fn multiple_sibling_islands_isolate_targeted_queues() {
    let spec = AppSpec::new("ThreeIslands", (220.0, 200.0), MultiState::default, view_island_a);
    let mut app = App::new(spec).canvas_id("island-a");
    let handle = app.handle();
    let handle_b = app.web_island_with(WebIsland::new("island-b", view_island_b));
    let handle_c = handle.mount_web_island(WebIsland::new("island-c", view_island_c));

    let wake_b_hits = Arc::new(AtomicUsize::new(0));
    let wake_c_hits = Arc::new(AtomicUsize::new(0));
    let wb = Arc::clone(&wake_b_hits);
    let wc = Arc::clone(&wake_c_hits);
    handle_b.inner.connect(Arc::new(move || { wb.fetch_add(1, Ordering::Relaxed); }));
    handle_c.inner.connect(Arc::new(move || { wc.fetch_add(1, Ordering::Relaxed); }));

    let mut initial = std::mem::take(&mut app.web_islands);
    let (spec_b, _) = initial.remove(0);
    let mut dynamic = app.shared.take_web_islands();
    let (spec_c, _) = dynamic.remove(0);

    let wake: crate::Waker = Arc::new(|| {});
    let (rt, shared, _, _, spec_fonts) = crate::platform::web_math::start_web_runtime(
        app,
        (220.0, 200.0),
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
        Arc::clone(&shared),
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let mut island_b = primary.spawn_sibling(&spec_b, (220.0, 240.0), Env::new(false, 1.0), wake.clone());
    let mut island_c = primary.spawn_sibling(&spec_c, (220.0, 120.0), Env::new(false, 1.0), wake);

    // Settle Frame 0 on both siblings so focus-only updates mark each runtime newly stale.
    frame_island(&mut island_b, 0.0);
    frame_island(&mut island_c, 0.0);

    handle.update_island_if(&handle_b, |_, tx| {
        tx.focus("btn-b1", true);
        false
    });
    handle.update_island_if(&handle_c, |_, tx| {
        tx.focus("btn-c1", true);
        false
    });
    assert_eq!(wake_b_hits.load(Ordering::Relaxed), 1);
    assert_eq!(wake_c_hits.load(Ordering::Relaxed), 1);

    // Draining Island B drains ONLY Island B's queue; Island C's queue remains untouched.
    assert_eq!(drain_targeted(&mut island_b, &handle_b), (true, true));
    assert_eq!(shared.island_update_count(handle_b.inner.id()), 0);
    assert_eq!(shared.island_update_count(handle_c.inner.id()), 1);

    // Sibling runtimes must never steal primary `AppHandle::update` or `take_queued_islands`.
    handle.update(|s, _| s.count += 1);
    assert_eq!(island_b.drain_updates_checked(), (false, false));
    assert!(island_b.take_queued_islands().is_empty());

    assert_eq!(drain_targeted(&mut island_c, &handle_c), (true, true));
    assert_eq!(shared.total_island_update_queues(), 0);

    frame_island(&mut island_b, 0.016);
    frame_island(&mut island_c, 0.016);
    assert!(island_b.rt().has_focus());
    assert!(island_c.rt().has_focus());
}

#[test]
fn unmount_mount_failure_and_foreign_app_purge_without_leaks() {
    let spec1 = AppSpec::new("App1", (220.0, 200.0), MultiState::default, view_island_a);
    let mut app1 = App::new(spec1).canvas_id("app1-primary");
    let handle1 = app1.handle();
    let island1_unmount = app1.web_island_with(WebIsland::new("app1-b", view_island_b));
    let island1_fail = handle1.mount_web_island(WebIsland::new("app1-c", view_island_c));

    let spec2 = AppSpec::new("App2", (220.0, 200.0), MultiState::default, view_island_a);
    let app2 = App::new(spec2).canvas_id("app2-primary");
    let handle2 = app2.handle();

    // 1. Foreign AppHandle must drop closure immediately and create zero queue entries.
    let foreign_token = Arc::new(());
    let foreign_weak: Weak<()> = Arc::downgrade(&foreign_token);
    handle2.update_island(&island1_unmount, move |s, _| {
        let _keep = &foreign_token;
        s.count += 99;
    });
    assert!(
        foreign_weak.upgrade().is_none(),
        "foreign AppHandle::update_island must immediately drop closure",
    );
    assert_eq!(app2.shared.total_island_update_queues(), 0);
    assert_eq!(app1.shared.total_island_update_queues(), 0);

    // 2. IslandHandle::unmount() purges queued updates immediately and drops subsequent ones.
    let unmount_token = Arc::new(());
    let unmount_weak: Weak<()> = Arc::downgrade(&unmount_token);
    handle1.update_island(&island1_unmount, move |s, _| {
        let _keep = &unmount_token;
        s.count += 1;
    });
    assert!(unmount_weak.upgrade().is_some());
    assert_eq!(app1.shared.island_update_count(island1_unmount.inner.id()), 1);

    island1_unmount.unmount();
    assert!(
        unmount_weak.upgrade().is_none(),
        "unmount() must immediately drop queued targeted updates",
    );
    assert_eq!(app1.shared.island_update_count(island1_unmount.inner.id()), 0);

    let after_unmount = Arc::new(());
    let after_unmount_weak: Weak<()> = Arc::downgrade(&after_unmount);
    handle1.update_island(&island1_unmount, move |s, _| {
        let _keep = &after_unmount;
        s.count += 2;
    });
    assert!(after_unmount_weak.upgrade().is_none());
    assert_eq!(app1.shared.island_update_count(island1_unmount.inner.id()), 0);

    // 3. Mount failure (`IslandControl::fail`) purges queued updates immediately and drops later ones.
    let fail_token = Arc::new(());
    let fail_weak: Weak<()> = Arc::downgrade(&fail_token);
    handle1.update_island(&island1_fail, move |s, _| {
        let _keep = &fail_token;
        s.count += 3;
    });
    assert!(fail_weak.upgrade().is_some());
    assert_eq!(app1.shared.island_update_count(island1_fail.inner.id()), 1);

    island1_fail.inner.fail("canvas #app1-c not found in document");
    assert!(
        fail_weak.upgrade().is_none(),
        "mount failure must immediately drop queued targeted updates",
    );
    assert_eq!(app1.shared.total_island_update_queues(), 0);

    let after_fail = Arc::new(());
    let after_fail_weak: Weak<()> = Arc::downgrade(&after_fail);
    handle1.update_island(&island1_fail, move |s, _| {
        let _keep = &after_fail;
        s.count += 4;
    });
    assert!(after_fail_weak.upgrade().is_none());
    assert_eq!(app1.shared.total_island_update_queues(), 0);
}

#[test]
fn standalone_runtime_drains_targeted_island_updates() {
    let spec = AppSpec::new("Standalone", (220.0, 240.0), MultiState::default, view_island_b);
    let app = App::new(spec).canvas_id("solo-island");
    let handle = app.handle();
    let island_handle = IslandHandle::new("solo-island");
    app.shared.bind_web_island(&island_handle);

    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, ..) = crate::platform::web_math::start_web_runtime(
        app,
        (220.0, 240.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake,
    );
    // Settle Frame 0 first so a focus-only update marks the runtime newly stale.
    rt.frame(0.0);

    handle.update_island_if(&island_handle, |s, tx| {
        s.fifo_log.push(7);
        tx.focus("btn-b2", true);
        false
    });

    let is_alive = || !island_handle.inner.is_closed();
    let (had, changed) =
        drain_runtime_island_updates_checked(&mut rt, &shared, island_handle.inner.id(), &is_alive);
    assert!(had && changed);
    assert_eq!(rt.state.fifo_log, vec![7]);
    rt.frame(0.016);
    assert!(rt.core().has_focus());
}

#[test]
fn reentrant_unmount_cancels_and_drops_remaining_fifo_callbacks() {
    // 1. Shared-state sibling island: callback 1 unmounts reentrantly -> callbacks 2 & 3 never
    //    run and are immediately dropped.
    let mut h = build_harness();
    frame_island(&mut h.primary, 0.0);
    frame_island(&mut h.island_b, 0.0);

    let unmount_handle = h.island_b_handle.clone();
    let tok2 = Arc::new(());
    let weak2: Weak<()> = Arc::downgrade(&tok2);
    let tok3 = Arc::new(());
    let weak3: Weak<()> = Arc::downgrade(&tok3);

    h.handle.update_island(&h.island_b_handle, move |s, _| {
        s.fifo_log.push(1);
        unmount_handle.unmount();
    });
    h.handle.update_island(&h.island_b_handle, move |s, _| {
        let _keep = &tok2;
        s.fifo_log.push(2);
    });
    h.handle.update_island(&h.island_b_handle, move |s, _| {
        let _keep = &tok3;
        s.fifo_log.push(3);
    });

    let (had, _) = drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert!(had, "first callback ran before unmounting");
    assert_eq!(
        h.island_b.state.borrow().fifo_log,
        vec![1],
        "callbacks queued behind a reentrant unmount must not execute",
    );
    assert!(
        weak2.upgrade().is_none() && weak3.upgrade().is_none(),
        "cancelled callbacks must be dropped immediately on reentrant unmount",
    );
    assert_eq!(
        h.island_b.shared_handle().expect("shared").total_island_update_queues(),
        0,
    );

    // 2. Standalone `Runtime<S>` (`drain_runtime_island_updates_checked`) obeys the same rule.
    let spec = AppSpec::new("ReentrantSolo", (220.0, 240.0), MultiState::default, view_island_b);
    let app = App::new(spec).canvas_id("solo-reentrant");
    let handle = app.handle();
    let solo_handle = IslandHandle::new("solo-reentrant");
    app.shared.bind_web_island(&solo_handle);

    let wake: crate::Waker = Arc::new(|| {});
    let (mut rt, shared, ..) = crate::platform::web_math::start_web_runtime(
        app,
        (220.0, 240.0),
        Env::new(false, 1.0),
        wake.clone(),
        wake,
    );
    rt.frame(0.0);

    let solo_unmount = solo_handle.clone();
    let solo_tok = Arc::new(());
    let solo_weak: Weak<()> = Arc::downgrade(&solo_tok);
    handle.update_island(&solo_handle, move |s, _| {
        s.fifo_log.push(10);
        solo_unmount.unmount();
    });
    handle.update_island(&solo_handle, move |s, _| {
        let _keep = &solo_tok;
        s.fifo_log.push(20);
    });

    let is_alive = || !solo_handle.inner.is_closed();
    let (had_solo, _) =
        drain_runtime_island_updates_checked(&mut rt, &shared, solo_handle.inner.id(), &is_alive);
    assert!(had_solo);
    assert_eq!(rt.state.fifo_log, vec![10]);
    assert!(solo_weak.upgrade().is_none());
    assert_eq!(shared.total_island_update_queues(), 0);
}

#[test]
fn targeted_focus_on_already_dirty_island_latches_and_marks_stale() {
    let mut h = build_harness();
    frame_island(&mut h.primary, 0.0);
    // Island B has not framed yet, so its commit state is already dirty before the targeted update.
    let notifies_before = h.notifies.get();

    h.handle.update_island_if(&h.island_b_handle, |_, tx| {
        tx.focus("btn-b2", true);
        false
    });
    let (had, stale) = drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert!(had && stale, "Tx::focus must report stale even when dirty_before is already true");
    assert_eq!(h.notifies.get(), notifies_before, "returning false must not dirty sibling islands");

    frame_island(&mut h.island_b, 0.0);
    assert!(h.island_b.rt().has_focus(), "Island B must apply latched focus on its first frame");
    h.handle.update_island_if(&h.island_b_handle, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        false
    });
    drain_targeted(&mut h.island_b, &h.island_b_handle);
    assert_eq!(h.island_b.state.borrow().observed_focused.as_deref(), Some("btn-b2"));
}
