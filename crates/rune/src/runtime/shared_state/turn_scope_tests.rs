//! Tests for [`App::turn_scope_with_key`], [`App::turn_scope`], shared-window inheritance,
//! headless [`Runtime`] / [`Runtime::with_window`] per-call scoping, cross-window payload drags,
//! and panic/unwind symmetry.

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use crate::app_drag::{DragPayload, PayloadDragOutcome, PayloadHoverPhase, reset_global_for_test};
use crate::app::shared_runtime::shared_runtime_for_spec;
use crate::runtime::{Env, HostRuntime, SharedWindowDefaults};
use crate::{
    App, AppSpec, CloseResponse, Cx, El, Key, KeyEvent, Mods, SharedWindowSpec, Tx, WindowSpec,
    col, el,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WindowUi {
    label: String,
    presses: u32,
    polls: u32,
    keys: u32,
    close_requests: u32,
    closes: u32,
    focus_events: Vec<bool>,
    vis_events: Vec<bool>,
    drag_starts: Vec<u32>,
    drag_hovers: Vec<PayloadHoverPhase>,
    drag_drops: Vec<u32>,
    drag_ends: Vec<PayloadDragOutcome>,
    accept_drops: bool,
    panics: u32,
}

#[derive(Default)]
struct SwapState {
    active_key: Option<String>,
    active: Option<WindowUi>,
    windows: HashMap<String, WindowUi>,
    depth: usize,
    max_depth: usize,
    trace: Vec<(char, Option<String>)>,
    defer_close: bool,
    panic_in_view: bool,
    panic_in_poll: bool,
    panic_in_handler: bool,
    open_aux_next_poll: bool,
}

impl SwapState {
    fn with_windows(entries: &[(&str, bool)]) -> Self {
        let mut windows = HashMap::new();
        for &(k, accept_drops) in entries {
            windows.insert(
                k.to_owned(),
                WindowUi { label: k.to_owned(), accept_drops, ..Default::default() },
            );
        }
        Self { windows, ..Default::default() }
    }

    fn ui(&self) -> &WindowUi {
        self.active.as_ref().expect("window UI must be swapped in during turn_scope")
    }

    fn ui_mut(&mut self) -> &mut WindowUi {
        self.active.as_mut().expect("window UI must be swapped in during turn_scope")
    }

    fn assert_at_rest(&self) {
        assert_eq!(self.depth, 0, "turn_scope depth must return to 0 between calls");
        assert!(self.active.is_none(), "active window UI must be swapped back between calls");
        assert!(self.active_key.is_none(), "active_key must be cleared between calls");
    }
}

fn swap_enter(s: &mut SwapState, key: Option<&str>) {
    assert_eq!(s.depth, 0, "turn_scope must never nest (already open for {:?}, entering {:?})", s.active_key, key);
    s.depth += 1;
    s.max_depth = s.max_depth.max(s.depth);
    s.trace.push(('E', key.map(str::to_owned)));
    s.active_key = key.map(str::to_owned);
    if let Some(k) = key {
        let entry = s.windows.remove(k).unwrap_or_else(|| WindowUi { label: k.to_owned(), ..Default::default() });
        s.active = Some(entry);
    } else {
        s.active = Some(WindowUi { label: "<none>".into(), ..Default::default() });
    }
}

fn swap_leave(s: &mut SwapState, key: Option<&str>) {
    assert_eq!(s.depth, 1, "turn_scope leave must match an open enter");
    assert_eq!(s.active_key.as_deref(), key, "turn_scope leave key must match enter key");
    s.depth -= 1;
    s.trace.push(('L', key.map(str::to_owned)));
    s.active_key = None;
    let ui = s.active.take().expect("active UI present on leave");
    if let Some(k) = key {
        s.windows.insert(k.to_owned(), ui);
    }
}

fn swap_view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
    let ui = s.ui();
    if s.panic_in_view {
        panic!("boom in view for {}", ui.label);
    }
    let tag = format!("view-{}-p{}", ui.label, ui.presses);
    col()
        .size(200.0, 120.0)
        .child(
            el()
                .key(tag)
                .size(120.0, 40.0)
                .on_press(|s: &mut SwapState| {
                    // Plain `&mut S` handler without a `Tx`!
                    if s.panic_in_handler {
                        panic!("boom in handler");
                    }
                    s.ui_mut().presses += 1;
                }),
        )
}

fn swap_poll(s: &mut SwapState, _: f64, tx: &mut Tx) -> bool {
    if s.panic_in_poll {
        panic!("boom in poll");
    }
    s.ui_mut().polls += 1;
    if s.open_aux_next_poll {
        s.open_aux_next_poll = false;
        tx.open_shared_window(SharedWindowSpec::new("aux", "Aux", (160.0, 100.0), swap_view));
        return true;
    }
    false
}

fn swap_on_key(s: &mut SwapState, ev: &KeyEvent, _: &mut Tx) -> bool {
    if ev.key == Key::Enter {
        s.ui_mut().keys += 1;
        return true;
    }
    false
}

#[test]
fn turn_scope_with_key_swaps_state_per_call_on_primary_none_and_shared_windows() {
    let mut spec = AppSpec::new("Main", (200.0, 120.0), || SwapState::with_windows(&[("main", false), ("insp", false)]), swap_view);
    spec.poll = Some(swap_poll);
    spec.on_key = Some(swap_on_key);
    let mut app = App::new(spec)
        .turn_scope_with_key(swap_enter, swap_leave)
        .on_focus(|s, f, _| s.ui_mut().focus_events.push(f))
        .on_visibility(|s, v, _| s.ui_mut().vis_events.push(v));

    app.shared_window(
        SharedWindowSpec::new("insp", "Inspector", (200.0, 120.0), swap_view)
            .poll(swap_poll)
            .on_key(swap_on_key)
            .on_close_request(|s, _| {
                s.ui_mut().close_requests += 1;
                if s.defer_close { CloseResponse::Defer } else { CloseResponse::Close }
            })
            .on_close(|s, _| {
                s.ui_mut().closes += 1;
            }),
    );

    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.state.assert_at_rest();

    // Primary frame builds view & runs poll inside Some("main"), then leaves before returning.
    rt.frame(0.0);
    rt.state.assert_at_rest();
    assert!(rt.find("view-main-p0").is_some());
    assert_eq!(rt.state.windows["main"].polls, 1);

    // Plain `&mut S` press handler + on_key + update + focus + visibility + content_height.
    let (bx, by) = rt.find("view-main-p0").unwrap();
    rt.pointer_down(bx, by);
    rt.state.assert_at_rest();
    rt.pointer_up(bx, by);
    rt.state.assert_at_rest();
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();
    assert_eq!(rt.state.windows["main"].presses, 1);
    assert_eq!(rt.state.windows["main"].keys, 1);
    assert!(rt.find("view-main-p1").is_some());

    rt.window_focus(true);
    rt.set_live_visible(false);
    let _ = rt.content_height();
    rt.update(|s, _| s.ui_mut().presses += 10);
    rt.state.assert_at_rest();
    assert_eq!(rt.state.windows["main"].focus_events, [true]);
    assert_eq!(rt.state.windows["main"].vis_events, [false]);
    assert_eq!(rt.state.windows["main"].presses, 11);

    // Secondary window via `with_window`: per-call scoping keeps `w.state` at rest between calls.
    rt.with_window("insp", |w| {
        w.state.assert_at_rest();
        w.frame(0.0);
        w.state.assert_at_rest();
        assert!(w.find("view-insp-p0").is_some());
        let (ix, iy) = w.find("view-insp-p0").unwrap();
        w.pointer_down(ix, iy);
        w.state.assert_at_rest();
        w.pointer_up(ix, iy);
        w.state.assert_at_rest();
        w.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
        assert!(w.find("view-insp-p1").is_some());
        assert_eq!(w.state.windows["insp"].presses, 1);
        assert_eq!(w.state.windows["insp"].keys, 1);
    })
    .expect("insp window open");
    rt.state.assert_at_rest();

    // Dynamic `Tx::open_shared_window` from poll drains AFTER primary's `leave`, never nesting.
    rt.state.open_aux_next_poll = true;
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();
    assert_eq!(rt.shared_window_keys(), ["insp", "aux"]);
    rt.with_window("aux", |w| {
        w.frame(0.0);
        w.state.assert_at_rest();
        assert!(w.find("view-aux-p0").is_some());
    })
    .expect("aux window open");

    // `on_close_request` (Defer then Close) and `on_close` run inside "insp"'s scope, non-nested.
    rt.state.defer_close = true;
    assert!(!rt.request_close_window("insp"));
    rt.state.assert_at_rest();
    assert_eq!(rt.state.windows["insp"].close_requests, 1);
    assert_eq!(rt.state.windows["insp"].closes, 0);

    rt.state.defer_close = false;
    assert!(rt.request_close_window("insp"));
    rt.state.assert_at_rest();
    assert_eq!(rt.state.windows["insp"].close_requests, 2);
    assert_eq!(rt.state.windows["insp"].closes, 1);

    // Programmatic `tx.close_window()` inside `with_window` drains `on_close` AFTER `leave`.
    rt.with_window("aux", |w| {
        w.update(|_, tx| tx.close_window());
        w.state.assert_at_rest();
    })
    .expect("aux window open");
    rt.state.assert_at_rest();
    assert!(rt.shared_window_keys().is_empty());

    // Headless runtime with no window key (`None`) passes `None` to both `enter` and `leave`.
    rt.set_window_key(None);
    rt.state.trace.clear();
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();
    assert_eq!(rt.state.trace, [('E', None), ('L', None)]);
    assert_eq!(rt.state.max_depth, 1, "turn scopes must never nest across any path");
}

#[test]
fn turn_scope_with_key_covers_cross_window_payload_drag_handlers() {
    reset_global_for_test();
    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) { reset_global_for_test(); }
    }
    let _reset = ResetGuard;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Item(u32);

    fn source_view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
        let _ = s.ui();
        col().size(200.0, 120.0).child(
            el()
                .key("card")
                .size(80.0, 40.0)
                .on_drag_payload(|s: &SwapState| {
                    // Reads swapped-in window UI during pointer_move!
                    (s.ui().label == "main").then(|| DragPayload::new(Item(42)))
                })
                .drag_threshold(4.0)
                .on_payload_drag_start(|s: &mut SwapState, p, _| {
                    if let Some(item) = p.downcast_ref::<Item>() {
                        s.ui_mut().drag_starts.push(item.0);
                    }
                })
                .on_payload_drag_end(|s: &mut SwapState, outcome, _| {
                    s.ui_mut().drag_ends.push(outcome);
                }),
        )
    }

    fn target_view(s: &SwapState, _: &mut Cx<SwapState>) -> El {
        let _ = s.ui();
        col().size(200.0, 120.0).child(
            el()
                .key("drop-zone")
                .size(160.0, 100.0)
                .accepts_payload(|s: &SwapState, p| s.ui().accept_drops && p.is::<Item>())
                .on_payload_hover(|s: &mut SwapState, h, _| {
                    s.ui_mut().drag_hovers.push(h.phase());
                })
                .on_payload_drop_as(|s: &mut SwapState, item: &Item, _, _| {
                    s.ui_mut().drag_drops.push(item.0);
                }),
        )
    }

    let mut app = App::new(AppSpec::new(
        "Main",
        (200.0, 120.0),
        || SwapState::with_windows(&[("main", false), ("insp", true)]),
        source_view,
    ))
    .turn_scope_with_key(swap_enter, swap_leave);
    app.shared_window(SharedWindowSpec::new("insp", "Inspector", (200.0, 120.0), target_view));

    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);
    rt.with_window("insp", |w| {
        w.frame(0.0);
    })
    .unwrap();

    // Start dragging from primary ("main", which holds focus).
    let (cx, cy) = rt.find("card").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_move(cx + 20.0, cy);
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();
    assert!(rt.is_app_dragging());
    assert_eq!(rt.state.windows["main"].drag_starts, [42]);

    // Hover and drop on secondary ("insp") while "main" keeps focus.
    rt.with_window("insp", |w| {
        let (dx, dy) = w.find("drop-zone").unwrap();
        w.pointer_move(dx, dy);
        w.state.assert_at_rest();
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
        w.pointer_up(dx, dy);
        w.state.assert_at_rest();
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
    })
    .unwrap();

    // Drain `on_payload_drag_end` on source ("main").
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();

    assert_eq!(rt.state.windows["insp"].drag_hovers, [PayloadHoverPhase::Enter, PayloadHoverPhase::Leave]);
    assert_eq!(rt.state.windows["insp"].drag_drops, [42]);
    assert_eq!(rt.state.windows["main"].drag_ends, [PayloadDragOutcome::Dropped]);
    assert!(rt.state.windows["main"].drag_drops.is_empty());
    assert_eq!(rt.state.max_depth, 1);
}

#[test]
fn turn_scope_with_key_runs_leave_on_recover_panics_and_on_unwind() {
    // 1. With recover_panics(true): panics in view, poll, handler, and update all run `leave`.
    let mut spec = AppSpec::new(
        "Main",
        (200.0, 120.0),
        || SwapState::with_windows(&[("main", false), ("insp", false)]),
        swap_view,
    );
    spec.poll = Some(swap_poll);
    let mut app = App::new(spec)
        .turn_scope_with_key(swap_enter, swap_leave)
        .recover_panics(true)
        .on_panic(|s, _, _| s.ui_mut().panics += 1);
    app.shared_window(SharedWindowSpec::new("insp", "Inspector", (200.0, 120.0), swap_view).poll(swap_poll));

    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.state.assert_at_rest();

    // Handler panic on primary:
    rt.state.panic_in_handler = true;
    let (bx, by) = rt.find("view-main-p0").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();
    assert!(rt.panic_report().is_some());
    assert_eq!(rt.state.windows["main"].panics, 1);
    rt.state.panic_in_handler = false;
    rt.recover_panic();
    rt.frame(1.0 / 60.0);
    rt.state.assert_at_rest();

    // Update panic on primary:
    rt.update(|_, _| panic!("boom in primary update"));
    rt.state.assert_at_rest();
    assert!(rt.panic_report().is_some());
    assert_eq!(rt.state.windows["main"].panics, 2);
    rt.recover_panic();

    // View panic and handler panic on shared secondary window:
    rt.with_window("insp", |w| {
        w.state.panic_in_view = true;
        w.frame(0.0);
        w.state.assert_at_rest();
        assert!(w.panic_report().is_some());
        w.state.panic_in_view = false;
        w.recover_panic();

        w.state.panic_in_poll = true;
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
        assert!(w.panic_report().is_some());
        w.state.panic_in_poll = false;
        w.recover_panic();
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
        assert!(w.find("view-insp-p0").is_some());
    })
    .unwrap();
    rt.state.assert_at_rest();
    assert_eq!(rt.state.max_depth, 1);

    // 2. Without recover_panics: unwinding out of update still runs `leave` via Drop guard.
    let mut unwind_app = App::new(AppSpec::new(
        "Unwind",
        (200.0, 120.0),
        || SwapState::with_windows(&[("main", false), ("insp", false)]),
        swap_view,
    ))
    .turn_scope_with_key(swap_enter, swap_leave);
    unwind_app.shared_window(SharedWindowSpec::new("insp", "Inspector", (200.0, 120.0), swap_view));
    let mut urt = unwind_app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));
    urt.frame(0.0);

    let res = catch_unwind(AssertUnwindSafe(|| {
        urt.update(|_, _| panic!("uncaught primary"));
    }));
    assert!(res.is_err());
    urt.state.assert_at_rest();

    let res = catch_unwind(AssertUnwindSafe(|| {
        urt.with_window("insp", |w| {
            w.update(|_, _| panic!("uncaught secondary"));
        });
    }));
    assert!(res.is_err());
    urt.state.assert_at_rest();

    // Subsequent turns continue cleanly after unwind recovery.
    urt.frame(1.0 / 60.0);
    urt.state.assert_at_rest();
    urt.with_window("insp", |w| {
        w.frame(1.0 / 60.0);
        w.state.assert_at_rest();
        assert!(w.find("view-insp-p0").is_some());
    })
    .unwrap();
    assert_eq!(urt.state.max_depth, 1);
}

#[test]
fn existing_turn_scope_remains_compatible_across_primary_shared_and_host_runtime() {
    #[derive(Default)]
    struct Counter {
        enters: u32,
        leaves: u32,
        in_scope: bool,
        views: u32,
    }

    fn enter(s: &mut Counter) {
        assert!(!s.in_scope, "turn_scope must not nest");
        s.in_scope = true;
        s.enters += 1;
    }

    fn leave(s: &mut Counter) {
        assert!(s.in_scope, "turn_scope leave must match enter");
        s.in_scope = false;
        s.leaves += 1;
    }

    fn view(s: &Counter, _: &mut Cx<Counter>) -> El {
        assert!(s.in_scope, "view must run inside turn_scope");
        el().key(format!("v-{}", s.views)).size(40.0, 20.0)
    }

    // Backwards-compatible App::turn_scope on headless primary + shared secondary.
    let mut app = App::new(AppSpec::new("Compat", (120.0, 80.0), Counter::default, view))
        .turn_scope(enter, leave);
    app.shared_window(SharedWindowSpec::new("sub", "Sub", (120.0, 80.0), view));

    let mut rt = app.headless_runtime((120.0, 80.0), Env::new(true, 1.0));
    assert!(!rt.state.in_scope);
    rt.frame(0.0);
    assert!(!rt.state.in_scope);
    assert_eq!((rt.state.enters, rt.state.leaves), (1, 1));

    rt.with_window("sub", |w| {
        assert!(!w.state.in_scope);
        w.frame(0.0);
        assert!(!w.state.in_scope);
    })
    .unwrap();
    assert_eq!((rt.state.enters, rt.state.leaves), (2, 2));

    // WindowSpec::turn_scope_with_key forwards cleanly and SharedRuntime inherits it.
    let ws = WindowSpec::new(
        "win-a",
        AppSpec::new("A", (120.0, 80.0), || SwapState::with_windows(&[("win-a", false), ("peer", false)]), swap_view),
    )
    .turn_scope_with_key(swap_enter, swap_leave);
    let mut primary = ws.app.headless_runtime((120.0, 80.0), Env::new(true, 1.0));
    primary.set_window_key(Some("win-a"));
    let shared_state = crate::runtime::SharedState::empty();
    let mut primary_host = HostRuntime::from_owned_with_shared(
        Box::new(primary),
        Rc::clone(&shared_state),
        Arc::new(|| {}),
        SharedWindowDefaults::default(),
    );
    let peer_spec = SharedWindowSpec::new("peer", "Peer", (120.0, 80.0), swap_view);
    let mut peer_host = HostRuntime::Shared(shared_runtime_for_spec(
        &peer_spec,
        Rc::clone(&shared_state),
        (120.0, 80.0),
        Env::new(true, 1.0),
        Arc::new(|| {}),
        None,
        false,
    ));

    primary_host.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    peer_host.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    primary_host.with_state_ref(|s| {
        s.assert_at_rest();
        assert_eq!(s.trace, [
            ('E', Some("win-a".to_owned())),
            ('L', Some("win-a".to_owned())),
            ('E', Some("peer".to_owned())),
            ('L', Some("peer".to_owned())),
        ]);
        assert_eq!(s.max_depth, 1);
    });
}