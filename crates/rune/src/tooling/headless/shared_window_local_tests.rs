//! Focused tests for window-local updates in shared-state windows (`Tx::local_only`,
//! `El::local_only`, and pure-local focus/hover/blur without waking peer windows).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::app::shared_runtime::{HostRuntime, SharedWindowDefaults, shared_runtime_for_spec};
use crate::runtime::{Env, Runtime, SharedState};
use crate::{
    Color, Cx, El, Key, KeyEvent, Mods, SharedWindowSpec, TextEdit, TextStyle, Tx, col, el, text,
    text_input,
};

fn make_pair<S: 'static>(
    state: S,
    view_a: fn(&S, &mut Cx<S>) -> El,
    view_b: fn(&S, &mut Cx<S>) -> El,
    poll_a: Option<fn(&mut S, f64, &mut Tx) -> bool>,
) -> (HostRuntime<S>, HostRuntime<S>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let wakes_a = Arc::new(AtomicUsize::new(0));
    let wakes_b = Arc::new(AtomicUsize::new(0));
    let waker_a = {
        let w = Arc::clone(&wakes_a);
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    };
    let waker_b = {
        let w = Arc::clone(&wakes_b);
        Arc::new(move || { w.fetch_add(1, Ordering::Relaxed); })
    };

    let shared = SharedState::empty();
    let mut rt_a = Runtime::new(state, view_a, (320.0, 240.0), Env::new(true, 1.0));
    rt_a.poll = poll_a;
    let host_a = HostRuntime::from_owned_with_shared(
        Box::new(rt_a),
        Rc::clone(&shared),
        waker_a,
        SharedWindowDefaults::default(),
    );

    let spec_b = SharedWindowSpec::new("peer", "Peer", (320.0, 240.0), view_b);
    let host_b = HostRuntime::Shared(shared_runtime_for_spec(
        &spec_b,
        Rc::clone(&shared),
        (320.0, 240.0),
        Env::new(true, 1.0),
        waker_b,
        None,
        false,
    ));

    (host_a, host_b, wakes_a, wakes_b)
}

#[test]
fn tx_local_only_commits_active_window_without_waking_or_rebuilding_peer() {
    struct State {
        menu_open: bool,
        shared_count: usize,
        views_a: Rc<Cell<usize>>,
        views_b: Rc<Cell<usize>>,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        s.views_a.set(s.views_a.get() + 1);
        col().size(320.0, 240.0).children([
            el().key("local-btn").size(100.0, 30.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.menu_open = !s.menu_open;
                tx.local_only();
            }),
            el().key("shared-btn").size(100.0, 30.0).on_press(|s: &mut State, _: &mut Tx| {
                s.shared_count += 1;
            }),
            el().key(if s.menu_open { "menu-open" } else { "menu-closed" }).size(80.0, 20.0),
        ])
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        s.views_b.set(s.views_b.get() + 1);
        col().size(320.0, 240.0).child(text(format!("Shared: {}", s.shared_count)).key("peer-count"))
    }

    let views_a = Rc::new(Cell::new(0));
    let views_b = Rc::new(Cell::new(0));
    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State { menu_open: false, shared_count: 0, views_a: Rc::clone(&views_a), views_b: Rc::clone(&views_b) },
        view_a,
        view_b,
        None,
    );

    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    let views_a_0 = views_a.get();
    let views_b_0 = views_b.get();
    assert!(host_a.core().find("menu-closed").is_some());
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0);

    // 1. Pressing local-btn calls tx.local_only(): Window A commits and updates, Window B stays untouched.
    let (lx, ly) = host_a.core().find("local-btn").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, lx, ly);
        core.pointer_up(app, lx, ly);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_a.core().find("menu-open").is_some(), "active window rebuilt with new local UI state");
    assert_eq!(views_a.get(), views_a_0 + 1, "active window ran its view once");
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "tx.local_only() must not wake peer window");
    assert!(!host_b.is_shared_stale(), "peer window must not be marked stale on tx.local_only()");
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_0, "peer window must not rebuild its view");

    // 2. Pressing both local-btn AND shared-btn in the SAME frame still wakes Window B.
    let (sx, sy) = host_a.core().find("shared-btn").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, lx, ly);
        core.pointer_up(app, lx, ly);
        core.pointer_down(app, sx, sy);
        core.pointer_up(app, sx, sy);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_a.core().find("menu-closed").is_some());
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "non-local action in same frame must wake peer");
    assert!(host_b.is_shared_stale(), "peer must be stale when a shared action also ran");
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_0 + 1, "peer rebuilds once for the shared mutation");
    assert_eq!(host_b.with_state_ref(|s| s.shared_count), 1);
}

#[test]
fn declined_local_only_handler_does_not_suppress_outer_shared_handler() {
    struct State {
        outer_local: bool,
        shared_hits: usize,
        local_hits: usize,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        let outer_local = s.outer_local;
        col()
            .key("outer")
            .size(200.0, 100.0)
            .on_key(move |s: &mut State, ev, tx| {
                if ev.key == Key::Text("k".into()) {
                    if outer_local {
                        s.local_hits += 1;
                        tx.local_only();
                    } else {
                        s.shared_hits += 1;
                    }
                    true
                } else {
                    false
                }
            })
            .child(
                el().key("inner")
                    .focusable(true)
                    .size(100.0, 40.0)
                    .on_key(|_: &mut State, _, tx| {
                        // Declines the event after calling local_only(): Tx::took must clear it.
                        tx.local_only();
                        false
                    }),
            )
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 100.0).child(text(format!("Hits: {}", s.shared_hits)))
    }

    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State { outer_local: false, shared_hits: 0, local_hits: 0 },
        view_a,
        view_b,
        None,
    );
    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_a.update(|_, tx| { tx.focus("inner", false); tx.local_only(); });
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0);

    // Inner calls local_only() then declines; outer handles without local_only() -> peer wakes!
    host_a.with_driver(&mut |core, app| {
        core.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.shared_hits), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "declined inner local_only must not suppress outer shared wake");
    assert!(host_b.is_shared_stale());
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });

    // Now outer takes with local_only() -> peer does NOT wake.
    host_a.update(|s, tx| { s.outer_local = true; tx.local_only(); });
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    let wakes_before = wakes_b.load(Ordering::Relaxed);
    host_a.with_driver(&mut |core, app| {
        core.key(KeyEvent { key: Key::Text("k".into()), mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.local_hits), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), wakes_before, "outer local_only must not wake peer");
    assert!(!host_b.is_shared_stale());
}

#[test]
fn pure_local_focus_hover_focus_and_blur_do_not_wake_peers() {
    struct State {
        focus_events_shared: usize,
        focus_events_local: usize,
        views_b: Rc<Cell<usize>>,
    }

    fn view_a(_: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0).children([
            // Pure focusable control without on_press or on_focus_change (Action::FocusControl).
            el().key("ctrl-1").focusable(true).size(100.0, 30.0),
            // Hover-focus row (Action::HoverFocus).
            el().key("hover-row").focusable(true).focus_highlight(Color { r: 0.2, g: 0.4, b: 0.8, a: 0.3 }).size(100.0, 30.0),
            // Control with a local_only on_focus_change callback.
            el().key("ctrl-local-cb").focusable(true).size(100.0, 30.0).on_focus_change(|s: &mut State, _, tx| {
                s.focus_events_local += 1;
                tx.local_only();
            }),
            // Control with a shared on_focus_change callback (no local_only).
            el().key("ctrl-shared-cb").focusable(true).size(100.0, 30.0).on_focus_change(|s: &mut State, _, _| {
                s.focus_events_shared += 1;
            }),
            // Empty space at bottom for blur (Action::Blur).
            el().key("empty").size(100.0, 60.0),
        ])
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        s.views_b.set(s.views_b.get() + 1);
        el().size(320.0, 240.0).child(text(format!("Focus shared: {}", s.focus_events_shared)))
    }

    let views_b = Rc::new(Cell::new(0));
    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State { focus_events_shared: 0, focus_events_local: 0, views_b: Rc::clone(&views_b) },
        view_a,
        view_b,
        None,
    );
    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    let views_b_0 = views_b.get();

    // 1. Clicking ctrl-1 (Action::FocusControl): focuses in A, zero wakes on B.
    let (c1x, c1y) = host_a.core().find("ctrl-1").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, c1x, c1y);
        core.pointer_up(app, c1x, c1y);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_a.core().semantic_view().focus_path().is_some_and(|p| p.ends_with("ctrl-1")));
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "FocusControl must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 2. Hovering hover-row and leaving it (Action::HoverFocus(Some) & Action::HoverFocus(None)): zero wakes on B.
    let (hx, hy) = host_a.core().find("hover-row").unwrap();
    let (ex, ey) = host_a.core().find("empty").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_move(app, hx, hy);
        core.frame(app, 1.0 / 60.0);
        core.pointer_move(app, ex, ey);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "HoverFocus enter/leave must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 3. Clicking empty space (Action::Blur): blurs in A, zero wakes on B.
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, ex, ey);
        core.pointer_up(app, ex, ey);
        core.frame(app, 1.0 / 60.0);
    });
    assert!(host_a.core().semantic_view().focus_path().is_none());
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "Blur must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 4. Focusing ctrl-local-cb (on_focus_change calls tx.local_only()): zero wakes on B.
    let (clx, cly) = host_a.core().find("ctrl-local-cb").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, clx, cly);
        core.pointer_up(app, clx, cly);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.focus_events_local), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local_only on_focus_change must not wake peer");
    assert!(!host_b.is_shared_stale());

    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_0, "peer rebuilt zero times across all local focus/hover/blur actions");

    // 5. Focusing ctrl-shared-cb (on_focus_change mutates S without local_only): DOES wake B!
    let (csx, csy) = host_a.core().find("ctrl-shared-cb").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, csx, csy);
        core.pointer_up(app, csx, csy);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.focus_events_shared), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "shared on_focus_change must still wake peer");
    assert!(host_b.is_shared_stale());
}

#[test]
fn el_local_only_keeps_on_edit_on_press_on_hover_and_subtrees_local_with_override() {
    struct State {
        local_filter: TextEdit,
        wrapped_filter: TextEdit,
        shared_note: TextEdit,
        local_clicks: usize,
        local_hovers: usize,
        shared_clicks: usize,
        views_b: Rc<Cell<usize>>,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col().size(320.0, 240.0).children([
            text_input(&s.local_filter, style)
                .on_edit(|s: &mut State| &mut s.local_filter)
                .local_only(true)
                .key("local-input")
                .size(200.0, 30.0),
            el().key("local-press")
                .size(100.0, 30.0)
                .on_press(|s: &mut State| { s.local_clicks += 1; })
                .local_only(true),
            el().key("local-hover")
                .size(100.0, 30.0)
                .on_hover(|s: &mut State| { s.local_hovers += 1; })
                .local_only(true),
            // Local-only subtree wrapping a child text_input (like a rune-kit component)
            // plus a child button explicitly opting back into shared invalidation.
            col().key("local-panel").local_only(true).size(200.0, 70.0).children([
                text_input(&s.wrapped_filter, style)
                    .on_edit(|s: &mut State| &mut s.wrapped_filter)
                    .key("wrapped-input")
                    .size(200.0, 30.0),
                el().key("override-shared-btn")
                    .size(100.0, 30.0)
                    .on_press(|s: &mut State| { s.shared_clicks += 1; })
                    .local_only(false),
            ]),
            text_input(&s.shared_note, style)
                .on_edit(|s: &mut State| &mut s.shared_note)
                .key("shared-input")
                .size(200.0, 30.0),
        ])
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        s.views_b.set(s.views_b.get() + 1);
        col().size(320.0, 240.0).children([
            text(format!("SharedClicks: {}", s.shared_clicks)),
            text(format!("SharedNote: {}", s.shared_note.text)),
        ])
    }

    let views_b = Rc::new(Cell::new(0));
    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State {
            local_filter: TextEdit::new(""),
            wrapped_filter: TextEdit::new(""),
            shared_note: TextEdit::new(""),
            local_clicks: 0,
            local_hovers: 0,
            shared_clicks: 0,
            views_b: Rc::clone(&views_b),
        },
        view_a,
        view_b,
        None,
    );

    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    let views_b_0 = views_b.get();

    // 1. Focus and type into local-input (El::local_only(true) + on_edit): active commits, peer stays clean.
    let (ix, iy) = host_a.core().find("local-input").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, ix, iy);
        core.pointer_up(app, ix, iy);
        core.frame(app, 1.0 / 60.0);
        for ch in ["a", "b", "c"] {
            core.key(KeyEvent { key: Key::Text(ch.into()), mods: Mods::default() });
            core.frame(app, 1.0 / 60.0);
        }
        core.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
        core.key(KeyEvent { key: Key::Left, mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.local_filter.text.clone()), "ab");
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "typing/editing in local_only text_input must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 2. Tx-less on_press and on_hover on local_only(true) elements stay local.
    let (px, py) = host_a.core().find("local-press").unwrap();
    let (hx, hy) = host_a.core().find("local-hover").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, px, py);
        core.pointer_up(app, px, py);
        core.frame(app, 1.0 / 60.0);
        core.pointer_move(app, hx, hy);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| (s.local_clicks, s.local_hovers)), (1, 1));
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local_only on_press and on_hover must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 3. Wrapped text_input inside a local_only(true) container inherits local-only typing.
    let (wx, wy) = host_a.core().find("wrapped-input").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, wx, wy);
        core.pointer_up(app, wx, wy);
        core.frame(app, 1.0 / 60.0);
        core.key(KeyEvent { key: Key::Text("z".into()), mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.wrapped_filter.text.clone()), "z");
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "ancestor local_only(true) keeps wrapped on_edit local");
    assert!(!host_b.is_shared_stale());

    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_0, "peer rebuilt zero times across all El::local_only interactions");

    // 4. Child button with local_only(false) inside local-panel DOES wake peer.
    let (ox, oy) = host_a.core().find("override-shared-btn").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, ox, oy);
        core.pointer_up(app, ox, oy);
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.shared_clicks), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "local_only(false) child override must wake peer");
    assert!(host_b.is_shared_stale());
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });

    // 5. Normal text_input (without local_only) still wakes peer on typing.
    let (sx, sy) = host_a.core().find("shared-input").unwrap();
    host_a.with_driver(&mut |core, app| {
        core.pointer_down(app, sx, sy);
        core.pointer_up(app, sx, sy);
        core.frame(app, 1.0 / 60.0);
        core.key(KeyEvent { key: Key::Text("!".into()), mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(host_a.with_state_ref(|s| s.shared_note.text.clone()), "!");
    assert!(wakes_b.load(Ordering::Relaxed) >= 2, "normal shared text_input still wakes peer");
    assert!(host_b.is_shared_stale());
}

#[test]
fn poll_update_and_on_mount_respect_tx_local_only() {
    struct State {
        poll_mode: u8, // 0 = idle, 1 = local_only change, 2 = shared change
        local_ticks: usize,
        shared_ticks: usize,
        show_mount: bool,
        mount_hits: usize,
    }

    fn poll_a(s: &mut State, _clock: f64, tx: &mut Tx) -> bool {
        match s.poll_mode {
            1 => {
                s.poll_mode = 0;
                s.local_ticks += 1;
                tx.local_only();
                true
            }
            2 => {
                s.poll_mode = 0;
                s.shared_ticks += 1;
                true
            }
            _ => false,
        }
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 120.0)
            .child(el().key(format!("ticks-{}-{}", s.local_ticks, s.shared_ticks)).size(80.0, 20.0));
        if s.show_mount {
            root = root.child(
                el().key("mounted").size(50.0, 20.0).on_mount(|s: &mut State, tx| {
                    s.mount_hits += 1;
                    tx.local_only();
                }),
            );
        }
        root
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 120.0).child(text(format!("SharedTicks: {}", s.shared_ticks)))
    }

    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State { poll_mode: 0, local_ticks: 0, shared_ticks: 0, show_mount: false, mount_hits: 0 },
        view_a,
        view_b,
        Some(poll_a),
    );
    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });

    // 1. update + on_mount with tx.local_only() commits A without waking B.
    host_a.update(|s, tx| {
        s.show_mount = true;
        tx.local_only();
    });
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local_only update must not wake peer");
    assert!(!host_b.is_shared_stale());
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(host_a.with_state_ref(|s| s.mount_hits), 1);
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local_only on_mount must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 2. poll returning true with tx.local_only() commits A without waking B.
    host_a.update(|s, tx| { s.poll_mode = 1; tx.local_only(); });
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(host_a.core().find("ticks-1-0").is_some());
    assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local_only poll must not wake peer");
    assert!(!host_b.is_shared_stale());

    // 3. poll returning true WITHOUT tx.local_only() DOES wake B.
    host_a.update(|s, tx| { s.poll_mode = 2; tx.local_only(); });
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(host_a.core().find("ticks-1-1").is_some());
    assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "shared poll must wake peer");
    assert!(host_b.is_shared_stale());
}

#[test]
fn pick_callback_scopes_local_only_independently_from_outer_update() {
    struct State {
        local_hits: usize,
        shared_hits: usize,
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0).child(
            text(format!("hits-{}-{}", s.local_hits, s.shared_hits)).key("target").size(100.0, 30.0),
        )
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        col().size(320.0, 240.0).child(text(format!("peer-{}", s.shared_hits)))
    }

    for recover in [false, true] {
        let (mut host_a, mut host_b, _wakes_a, wakes_b) =
            make_pair(State { local_hits: 0, shared_hits: 0 }, view_a, view_b, None);
        if recover {
            host_a.core_mut().set_panic_recovery_enabled(true);
        }
        host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
        host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });

        // 1. Local update + local pick callback: peer stays asleep.
        host_a.update(|_, tx| {
            tx.local_only();
            tx.element_at::<State>(10.0, 10.0, |s, _, tx| {
                s.local_hits += 1;
                tx.local_only();
            });
        });
        assert_eq!(host_a.with_state_ref(|s| s.local_hits), 1);
        assert_eq!(wakes_b.load(Ordering::Relaxed), 0, "local pick callback must not wake peer (recover={recover})");
        assert!(!host_b.is_shared_stale());

        // 2. Local update + shared pick callback: peer wakes even though outer update was local_only.
        host_a.update(|_, tx| {
            tx.local_only();
            tx.element_at::<State>(10.0, 10.0, |s, _, _| {
                s.shared_hits += 1;
            });
        });
        assert_eq!(host_a.with_state_ref(|s| s.shared_hits), 1);
        assert_eq!(wakes_b.load(Ordering::Relaxed), 1, "shared pick callback must wake peer (recover={recover})");
        assert!(host_b.is_shared_stale());

        host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
        let wakes_before = wakes_b.load(Ordering::Relaxed);

        // 3. Shared update + local pick callback: outer shared update still wakes peer.
        host_a.update(|s, tx| {
            s.shared_hits += 1;
            tx.element_at::<State>(10.0, 10.0, |s, _, tx| {
                s.local_hits += 1;
                tx.local_only();
            });
        });
        assert_eq!(host_a.with_state_ref(|s| (s.local_hits, s.shared_hits)), (2, 2));
        assert_eq!(
            wakes_b.load(Ordering::Relaxed),
            wakes_before + 1,
            "local pick callback must not suppress outer shared wake (recover={recover})",
        );
        assert!(host_b.is_shared_stale());
    }

    // 4. With panic recovery enabled, a panicking pick callback on a local_only update rolls back
    //    its partial Tx mutations (preserving outer Tx state), stops subsequent queued pick
    //    callbacks from running, and wakes the peer window.
    let (mut host_a, mut host_b, _wakes_a, wakes_b) =
        make_pair(State { local_hits: 0, shared_hits: 0 }, view_a, view_b, None);
    host_a.core_mut().set_panic_recovery_enabled(true);
    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });

    host_a.update(|_, tx| {
        tx.local_only();
        tx.set_title("outer-title");
        tx.element_at::<State>(10.0, 10.0, |_, _, tx| {
            tx.local_only();
            tx.set_title("panicked-title");
            panic!("pick callback boom");
        });
        tx.element_at::<State>(10.0, 10.0, |s, _, tx| {
            s.local_hits += 1;
            tx.local_only();
        });
    });
    assert!(host_a.core().is_panicked(), "panic recovery must catch pick callback unwind");
    assert_eq!(host_a.core().host.window_title.current(), Some("outer-title"), "panicking pick callback must roll back partial Tx edits");
    assert_eq!(host_a.with_state_ref(|s| s.local_hits), 0, "subsequent queued pick callbacks must not run after panic");
    assert!(wakes_b.load(Ordering::Relaxed) >= 1, "panicking pick callback must wake peer window");
    assert!(host_b.is_shared_stale(), "panicking pick callback must mark peer window stale");
}

#[test]
fn tab_between_shared_and_local_only_inputs_commits_focus_ui_and_shared_blur() {
    struct State {
        shared_input: TextEdit,
        local_a: TextEdit,
        local_b: TextEdit,
        views_a: Rc<Cell<usize>>,
        views_b: Rc<Cell<usize>>,
    }

    fn shell(key: &'static str, focused: bool, child: El) -> El {
        let base = col().key(key).size(220.0, 36.0).child(child);
        if focused {
            base.outline(2.0, 0.0, Color::WHITE)
        } else {
            base
        }
    }

    fn view_a(s: &State, _: &mut Cx<State>) -> El {
        s.views_a.set(s.views_a.get() + 1);
        let style = TextStyle::new(14.0, 400.0);
        col().size(320.0, 240.0).children([
            shell(
                "shared-shell",
                s.shared_input.focused,
                text_input(&s.shared_input, style)
                    .key("shared-input")
                    .size(200.0, 30.0)
                    .on_edit(|st: &mut State| &mut st.shared_input),
            ),
            shell(
                "local-a-shell",
                s.local_a.focused,
                text_input(&s.local_a, style)
                    .key("local-a")
                    .size(200.0, 30.0)
                    .local_only(true)
                    .on_edit(|st: &mut State| &mut st.local_a),
            ),
            shell(
                "local-b-shell",
                s.local_b.focused,
                text_input(&s.local_b, style)
                    .key("local-b")
                    .size(200.0, 30.0)
                    .local_only(true)
                    .on_edit(|st: &mut State| &mut st.local_b),
            ),
        ])
    }

    fn view_b(s: &State, _: &mut Cx<State>) -> El {
        s.views_b.set(s.views_b.get() + 1);
        col().size(320.0, 240.0).child(
            el().key(if s.shared_input.focused {
                "peer-shared-focused"
            } else {
                "peer-shared-blurred"
            })
            .size(80.0, 20.0),
        )
    }

    fn has_outline(host: &HostRuntime<State>, key: &str) -> bool {
        host.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some(key))
            .is_some_and(|n| n.vis.outline.is_some())
    }

    let views_a = Rc::new(Cell::new(0));
    let views_b = Rc::new(Cell::new(0));
    let (mut host_a, mut host_b, _wakes_a, wakes_b) = make_pair(
        State {
            shared_input: TextEdit::new(""),
            local_a: TextEdit::new(""),
            local_b: TextEdit::new(""),
            views_a: Rc::clone(&views_a),
            views_b: Rc::clone(&views_b),
        },
        view_a,
        view_b,
        None,
    );

    host_a.with_driver(&mut |core, app| { core.frame(app, 0.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 0.0); });

    // Start with shared-input focused and both windows synchronized.
    host_a.update(|s, _| { s.shared_input.focused = true; });
    host_a.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert!(has_outline(&host_a, "shared-shell"));
    assert!(!has_outline(&host_a, "local-a-shell"));
    assert!(host_b.core().find("peer-shared-focused").is_some());
    assert!(!host_b.is_shared_stale());

    // 1. Tab from shared-input -> local-a: active window commits focus outlines AND peer wakes
    //    because blurring the shared input mutated shared state.
    let wakes_before = wakes_b.load(Ordering::Relaxed);
    let views_a_before = views_a.get();
    let views_b_before = views_b.get();
    host_a.with_driver(&mut |core, app| {
        core.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(views_a.get(), views_a_before + 1, "Tab into local_only input must commit active window");
    assert!(!has_outline(&host_a, "shared-shell"), "shared input focus outline must clear on Tab blur");
    assert!(has_outline(&host_a, "local-a-shell"), "local_only input focus outline must appear on Tab");
    assert_eq!(
        wakes_b.load(Ordering::Relaxed),
        wakes_before + 1,
        "Tab blurring a shared input into a local_only input must wake peer window"
    );
    assert!(host_b.is_shared_stale(), "peer must see shared input blur");
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_before + 1);
    assert!(host_b.core().find("peer-shared-blurred").is_some());

    // 2. Tab from local-a -> local-b: active window still commits focus-dependent outlines, while
    //    peer window stays clean and unwoken because both inputs are local_only(true).
    let wakes_before_local = wakes_b.load(Ordering::Relaxed);
    let views_a_before_local = views_a.get();
    let views_b_before_local = views_b.get();
    host_a.with_driver(&mut |core, app| {
        core.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        core.frame(app, 1.0 / 60.0);
    });
    assert_eq!(
        views_a.get(),
        views_a_before_local + 1,
        "Tab between local_only inputs must commit active window for edit.focused UI"
    );
    assert!(!has_outline(&host_a, "local-a-shell"), "blurred local_only input outline must clear");
    assert!(has_outline(&host_a, "local-b-shell"), "focused local_only input outline must appear");
    assert_eq!(
        wakes_b.load(Ordering::Relaxed),
        wakes_before_local,
        "Tab between local_only inputs must not wake peer window"
    );
    assert!(!host_b.is_shared_stale(), "peer must stay clean on local_only Tab");
    host_b.with_driver(&mut |core, app| { core.frame(app, 1.0 / 60.0); });
    assert_eq!(views_b.get(), views_b_before_local, "peer must not rebuild on local_only Tab");
}
