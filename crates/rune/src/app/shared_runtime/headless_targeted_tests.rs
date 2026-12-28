//! Headless multi-window tests for [`AppHandle::update_window`], [`AppHandle::update_window_if`],
//! and [`Tx::in_window`] (#13231).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::runtime::Env;
use crate::{
    App, AppSpec, Cx, El, LiveRegion, ScrollSpec, SharedWindowSpec, Tx, WindowHandle, WindowSpec,
    col, el, text,
};

#[derive(Default)]
struct State {
    count: usize,
    log: Vec<String>,
    observed_window: Option<String>,
    observed_focused: Option<String>,
    last_handle: Option<WindowHandle>,
}

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn focusable_item(key: &'static str, label: impl Into<String>) -> El {
    el().key(key)
        .w(140.0)
        .h(28.0)
        .focusable(true)
        .child(text(label.into()))
}

fn main_view(s: &State, _: &mut Cx<State>) -> El {
    let rows = (0..12).map(|i| {
        el().key(format!("main-row-{i}"))
            .w(180.0)
            .h(30.0)
            .child(text(format!("M{i}: {}", s.count)))
    });
    col().key(format!("main-root-{}", s.count))
        .w(240.0)
        .h(220.0)
        .child(focusable_item("main-input", format!("Main: {}", s.count)))
        .child(focusable_item("main-other", "Other"))
        .child(
            col().key("scroll-main")
                .w(200.0)
                .h(90.0)
                .scroll(ScrollSpec::default())
                .child(col().w(200.0).children(rows)),
        )
}

fn inspector_view(s: &State, _: &mut Cx<State>) -> El {
    let rows = (0..12).map(|i| {
        el().key(format!("insp-row-{i}"))
            .w(180.0)
            .h(30.0)
            .child(text(format!("I{i}: {}", s.count)))
    });
    col().key(format!("insp-root-{}", s.count))
        .w(240.0)
        .h(220.0)
        .child(focusable_item("inspector-name", format!("Name: {}", s.count)))
        .child(focusable_item("inspector-note", "Note"))
        .child(
            col().key("scroll-insp")
                .w(200.0)
                .h(90.0)
                .scroll(ScrollSpec::default())
                .child(col().w(200.0).children(rows)),
        )
}

fn new_pair() -> (crate::Runtime<State>, crate::AppHandle<State>, WindowHandle) {
    let mut app = App::new(AppSpec::new("Main", (240.0, 220.0), State::default, main_view));
    let handle = app.handle();
    let inspector = app.shared_window(SharedWindowSpec::new(
        "inspector",
        "Inspector",
        (240.0, 220.0),
        inspector_view,
    ));
    let mut rt = app.headless_runtime((240.0, 220.0), Env::default());
    rt.frame(0.0);
    rt.with_window("inspector", |w| {
        w.frame(0.0);
    });
    (rt, handle, inspector)
}

#[test]
fn update_window_focus_blur_scroll_and_announce_isolate_to_target() {
    let (mut rt, handle, inspector) = new_pair();

    // Focus main-input in the primary window first.
    rt.update(|_, tx| tx.focus("main-input", true));
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("main-input"));

    // Move focus into inspector without disturbing main.
    handle.update_window_if(&inspector, |s, tx| {
        s.observed_window = tx.window_key().map(str::to_owned);
        tx.focus("inspector-name", true);
        false
    });
    rt.with_window("inspector", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-name"));
    });
    assert_eq!(rt.state.observed_window.as_deref(), Some("inspector"));
    assert_eq!(rt.focused_key().as_deref(), Some("main-input"));

    // Blur inspector without blurring main.
    handle.update_window_if(&inspector, |s, tx| {
        s.observed_focused = tx.focused().map(str::to_owned);
        tx.blur();
        false
    });
    rt.with_window("inspector", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key(), None);
    });
    assert_eq!(rt.state.observed_focused.as_deref(), Some("inspector-name"));
    assert_eq!(rt.focused_key().as_deref(), Some("main-input"));

    // Scroll only inspector's viewport.
    assert_eq!(rt.core().scroll_offset_f64("scroll-main"), Some((0.0, 0.0)));
    handle.update_window_if(&inspector, |_, tx| {
        tx.instant();
        tx.scroll_into_view("insp-row-11");
        false
    });
    rt.with_window("inspector", |w| {
        w.frame(0.016);
        let (_, y) = w.core().scroll_offset_f64("scroll-insp").expect("scroll-insp");
        assert!(y > 0.0, "expected inspector scroll > 0, got {y}");
    });
    assert_eq!(rt.core().scroll_offset_f64("scroll-main"), Some((0.0, 0.0)));

    // Announce only in inspector.
    handle.update_window_if(&inspector, |_, tx| {
        tx.announce("Inspector loaded", LiveRegion::Polite);
        false
    });
    rt.with_window("inspector", |w| {
        let ann = w.take_announcements();
        assert_eq!(ann, vec![("Inspector loaded".to_owned(), LiveRegion::Polite)]);
    });
    assert!(rt.take_announcements().is_empty());
}

#[test]
fn update_window_fans_out_state_mutations_and_respects_false_and_local_only() {
    let (mut rt, handle, inspector) = new_pair();
    assert!(!rt.core().needs_commit());

    // update_window_if returning false does not dirty main.
    handle.update_window_if(&inspector, |_, tx| {
        tx.focus("inspector-name", true);
        false
    });
    rt.with_window("inspector", |w| {
        w.frame(0.0);
    });
    assert!(!rt.core().needs_commit(), "returning false must not dirty sibling window");

    // update_window with tx.local_only() does not dirty main.
    handle.update_window(&inspector, |_, tx| {
        tx.local_only();
    });
    rt.with_window("inspector", |w| {
        w.frame(0.0);
    });
    assert!(!rt.core().needs_commit(), "local_only must not dirty sibling window");

    // update_window mutating S dirties main and updates its view.
    handle.update_window(&inspector, |s, _| {
        s.count = 7;
    });
    rt.with_window("inspector", |w| {
        w.frame(0.0);
    });
    assert!(rt.core().needs_commit(), "update_window must dirty sibling window");
    rt.frame(0.0);
    assert_eq!(rt.state.count, 7);
}

#[test]
fn update_window_queues_fifo_before_open_for_startup_handle_and_tx_open() {
    // 1. Startup App::shared_window before headless_runtime starts.
    let mut app = App::new(AppSpec::new("Main", (240.0, 220.0), State::default, main_view));
    let handle = app.handle();
    let startup = app.shared_window(SharedWindowSpec::new(
        "inspector",
        "Inspector",
        (240.0, 220.0),
        inspector_view,
    ));
    handle.update_window(&startup, |s, tx| {
        s.log.push("startup-1".into());
        tx.focus("inspector-note", true);
    });
    handle.update_window(&startup, |s, tx| {
        s.log.push("startup-2".into());
        tx.focus("inspector-name", true);
    });
    assert_eq!(startup.pending_update_count(), 2);

    let mut rt = app.headless_runtime((240.0, 220.0), Env::default());
    rt.frame(0.0);
    rt.with_window("inspector", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-name"));
    });
    assert_eq!(startup.pending_update_count(), 0);
    assert_eq!(rt.state.log, vec!["startup-1", "startup-2"]);

    // 2. AppHandle::open_shared_window queued before drain.
    let via_handle = handle.open_shared_window(SharedWindowSpec::new(
        "aux",
        "Aux",
        (240.0, 220.0),
        inspector_view,
    ));
    handle.update_window(&via_handle, |s, tx| {
        s.log.push("handle-1".into());
        tx.focus("inspector-note", true);
    });
    rt.with_window("aux", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-note"));
    });
    assert_eq!(rt.state.log, vec!["startup-1", "startup-2", "handle-1"]);

    // 3. Tx::open_shared_window immediately followed by AppHandle::update_window in the same turn.
    let h_clone = handle.clone();
    rt.update(move |s, tx| {
        let win = tx.open_shared_window(SharedWindowSpec::new(
            "pop",
            "Pop",
            (240.0, 220.0),
            inspector_view,
        ));
        h_clone.update_window(&win, |s, tx| {
            s.log.push("tx-1".into());
            tx.focus("inspector-name", true);
        });
        s.last_handle = Some(win);
    });
    rt.with_window("pop", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-name"));
    });
    assert_eq!(rt.state.log, vec!["startup-1", "startup-2", "handle-1", "tx-1"]);
}

#[test]
fn update_window_targets_primary_handle_and_rejects_foreign_or_closed() {
    let primary_slot: Arc<std::sync::Mutex<Option<WindowHandle>>> = Arc::default();
    let slot_clone = Arc::clone(&primary_slot);
    let mut app = App::new(AppSpec::new("Main", (240.0, 220.0), State::default, main_view))
        .on_ready(move |h| {
            *slot_clone.lock().unwrap() = Some(h.clone());
        });
    let handle = app.handle();
    let inspector = app.shared_window(SharedWindowSpec::new(
        "inspector",
        "Inspector",
        (240.0, 220.0),
        inspector_view,
    ));
    let (_indep_app, indep_win) = app.window(WindowSpec::new(
        "indep",
        AppSpec::new("Indep", (120.0, 80.0), State::default, main_view),
    ));

    let foreign_app = App::new(AppSpec::new("Other", (120.0, 80.0), State::default, main_view));
    let foreign_handle = foreign_app.handle();

    // Foreign app and independent App::window drop immediately before start.
    let drops = Arc::new(AtomicUsize::new(0));
    let d1 = DropCounter(Arc::clone(&drops));
    foreign_handle.update_window(&inspector, move |_, _| drop(d1));
    assert_eq!(drops.load(Ordering::SeqCst), 1);

    let d2 = DropCounter(Arc::clone(&drops));
    handle.update_window(&indep_win, move |_, _| drop(d2));
    assert_eq!(drops.load(Ordering::SeqCst), 2);

    // Primary handle from on_ready accepts update_window.
    let mut rt = app.headless_runtime_with_on_ready((240.0, 220.0), Env::default());
    rt.frame(0.0);
    let primary = primary_slot.lock().unwrap().clone().expect("primary handle from on_ready");
    handle.update_window_if(&primary, |_, tx| {
        tx.focus("main-other", true);
        false
    });
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("main-other"));

    // Duplicate-key open is rejected and purges its buffered closure.
    let dup = handle.open_shared_window(SharedWindowSpec::new(
        "inspector",
        "Dup",
        (240.0, 220.0),
        inspector_view,
    ));
    let d3 = DropCounter(Arc::clone(&drops));
    handle.update_window(&dup, move |s, _| {
        s.count = 999;
        drop(d3);
    });
    rt.frame(0.0);
    assert!(dup.is_closed());
    assert_eq!(drops.load(Ordering::SeqCst), 3);
    assert_eq!(rt.state.count, 0);

    // Closing a non-keep_running shared window marks its handle closed and drops later updates.
    assert!(rt.request_close_window("inspector"));
    assert!(inspector.is_closed());
    let d4 = DropCounter(Arc::clone(&drops));
    handle.update_window(&inspector, move |s, _| {
        s.count = 888;
        drop(d4);
    });
    assert_eq!(drops.load(Ordering::SeqCst), 4);
    assert_eq!(rt.state.count, 0);

    // close_host() purges buffered pre-bind updates even while the WindowHandle stays alive.
    let mut unstarted = App::new(AppSpec::new("Unstarted", (120.0, 80.0), State::default, main_view));
    let unstarted_handle = unstarted.handle();
    let pending_win = unstarted.shared_window(SharedWindowSpec::new(
        "later",
        "Later",
        (120.0, 80.0),
        inspector_view,
    ));
    let d5 = DropCounter(Arc::clone(&drops));
    unstarted_handle.update_window(&pending_win, move |_, _| drop(d5));
    assert_eq!(drops.load(Ordering::SeqCst), 4);
    unstarted.shared.close_host();
    assert_eq!(drops.load(Ordering::SeqCst), 5);
}

#[test]
fn tx_in_window_routes_between_windows_self_and_same_turn_open() {
    let (mut rt, handle, _inspector) = new_pair();

    // Main -> inspector and main -> main (self-key).
    rt.update(|_, tx| {
        tx.in_window("inspector", |tx| {
            tx.focus("inspector-name", true);
            tx.announce("Focused from main", LiveRegion::Polite);
        });
        tx.in_window("main", |tx| {
            tx.focus("main-input", true);
        });
        // Empty and unknown keys are safe no-ops.
        tx.in_window("", |tx| tx.focus("main-other", true));
        tx.in_window("missing", |tx| tx.focus("main-other", true));
    });
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("main-input"));
    rt.with_window("inspector", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-name"));
        assert_eq!(
            w.take_announcements(),
            vec![("Focused from main".to_owned(), LiveRegion::Polite)],
        );
    });

    // AppHandle::update -> tx.in_window("inspector", ...).
    handle.update(|_, tx| {
        tx.in_window("inspector", |tx| tx.focus("inspector-note", true));
    });
    rt.frame(0.0);
    rt.with_window("inspector", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-note"));
    });

    // Same-turn open_shared_window + in_window.
    rt.update(|_, tx| {
        let _ = tx.open_shared_window(SharedWindowSpec::new(
            "fresh",
            "Fresh",
            (240.0, 220.0),
            inspector_view,
        ));
        tx.in_window("fresh", |tx| tx.focus("inspector-name", true));
    });
    rt.with_window("fresh", |w| {
        w.frame(0.0);
        assert_eq!(w.focused_key().as_deref(), Some("inspector-name"));
    });

    // Inspector -> main while closing inspector in the same handler.
    rt.with_window("inspector", |w| {
        w.update(|_, tx| {
            tx.in_window("main", |tx| tx.focus("main-other", true));
            tx.close_window();
        });
    });
    rt.frame(0.0);
    assert_eq!(rt.focused_key().as_deref(), Some("main-other"));
    assert!(!rt.shared_window_keys().contains(&"inspector"));
}

#[test]
fn tx_in_window_bounds_ping_pong_loops() {
    let (mut rt, _handle, _inspector) = new_pair();
    let hops = Arc::new(AtomicUsize::new(0));
    fn bounce(tx: &mut Tx, next: &'static str, back: &'static str, hops: Arc<AtomicUsize>) {
        if hops.fetch_add(1, Ordering::SeqCst) < 64 {
            tx.in_window(next, move |tx| bounce(tx, back, next, hops));
        }
    }
    let h = Arc::clone(&hops);
    rt.update(move |_, tx| {
        tx.in_window("inspector", move |tx| bounce(tx, "main", "inspector", h));
    });
    let count = hops.load(Ordering::SeqCst);
    assert!(count > 0 && count <= super::MAX_DRAIN_PASSES, "expected bounded hops, got {count}");
}
