//! Tests for driving shared secondary windows headless from a plain [`Runtime<S>`] returned by
//! [`App::headless_runtime`].

use std::cell::Cell;
use std::rc::Rc;

use crate::el::Shell;
use crate::{
    App, AppSpec, CloseResponse, Cx, DragPayload, El, Env, FontSmoothing, PayloadDragOutcome,
    Runtime, SharedWindowSpec, Tx, WindowHandle, WindowOptions, col, el, text,
};

#[test]
fn startup_shared_window_materializes_inherits_defaults_and_sets_window_keys() {
    #[derive(Default)]
    struct State {
        primary_seen: Option<String>,
        insp_seen: Option<String>,
    }

    fn main_view(_: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("none").to_owned();
        col().size(400.0, 300.0).child(el().key(format!("primary-{key}")).size(100.0, 40.0))
    }

    fn insp_view(_: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("none").to_owned();
        col().size(240.0, 160.0).child(el().key(format!("insp-{key}")).size(80.0, 30.0))
    }

    let spec = AppSpec::new("Main", (400.0, 300.0), State::default, main_view);
    let mut app = App::new(spec)
        .srgb_blend(false)
        .font_smoothing(FontSmoothing::Off)
        .wheel_glide(false)
        .tab_visits_controls(true);
    let _insp = app.shared_window(
        SharedWindowSpec::new("inspector", "Inspector", (240.0, 160.0), insp_view)
            .options({ let mut __o: crate::WindowOptions = Default::default(); __o.position = Some((450, 80)); __o }),
    );
    let _override_win = app.shared_window(
        SharedWindowSpec::new("preview", "Preview", (180.0, 120.0), insp_view)
            .srgb_blend(true),
    );

    let mut rt = app.headless_runtime((400.0, 300.0), Env::new(true, 2.0));
    assert_eq!(rt.window_key(), Some("main"));
    assert_eq!(rt.shared_window_keys(), ["inspector", "preview"]);
    assert!(rt.with_window("missing", |_| ()).is_none());

    rt.frame(0.0);
    assert!(rt.find("primary-main").is_some());
    rt.update(|s, tx| s.primary_seen = tx.window_key().map(str::to_owned));
    assert_eq!(rt.state.primary_seen.as_deref(), Some("main"));

    let found = rt.with_window("inspector", |w| {
        assert_eq!(w.window_key(), Some("inspector"));
        assert_eq!(w.viewport, (240.0, 160.0));
        assert_eq!(w.env.scale, 2.0);
        assert!(!w.srgb_blend(), "inherits App::srgb_blend(false)");
        assert_eq!(w.font_smoothing(), FontSmoothing::Off);
        assert!(!w.wheel_glide(), "inherits App::wheel_glide(false)");
        w.frame(0.0);
        w.update(|s, tx| s.insp_seen = tx.window_key().map(str::to_owned));
        w.find("insp-inspector").is_some()
    });
    assert_eq!(found, Some(true));
    assert_eq!(rt.state.insp_seen.as_deref(), Some("inspector"));

    let preview_srgb = rt.with_window("preview", |w| w.srgb_blend());
    assert_eq!(preview_srgb, Some(true), "per-window srgb_blend override wins over App default");

    // Standalone Runtime::new stays empty and unaffected.
    let mut standalone = Runtime::new(State::default(), main_view, (200.0, 100.0), Env::default());
    assert!(standalone.shared_window_keys().is_empty());
    assert!(standalone.with_window("inspector", |_| ()).is_none());
    assert!(!standalone.request_close_window("inspector"));
}

#[test]
fn tx_open_shared_window_drains_from_primary_and_secondary_and_rejects_duplicates() {
    #[derive(Default)]
    struct State {
        step: usize,
    }

    fn panel_b(_: &State, cx: &mut Cx<State>) -> El {
        el().key(format!("panel-{}", cx.window_key().unwrap_or("none"))).size(120.0, 80.0)
    }

    fn panel_a(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).child(
            el().key("open-b").size(100.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.step += 1;
                tx.open_shared_window(SharedWindowSpec::new("panel-b", "Panel B", (120.0, 80.0), panel_b));
            }),
        )
    }

    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        col().size(300.0, 200.0).child(
            el().key("open-a").size(100.0, 40.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.step += 1;
                // Invalid empty key and primary duplicate key are ignored; panel-a opens once.
                tx.open_shared_window(SharedWindowSpec::new("", "Empty", (100.0, 80.0), panel_a));
                tx.open_shared_window(SharedWindowSpec::new("main", "Dup Main", (100.0, 80.0), panel_a));
                tx.open_shared_window(SharedWindowSpec::new("panel-a", "Panel A", (200.0, 120.0), panel_a));
                tx.open_shared_window(SharedWindowSpec::new("panel-a", "Dup A", (200.0, 120.0), panel_a));
            }),
        )
    }

    let mut rt = App::new(AppSpec::new("Main", (300.0, 200.0), State::default, main_view))
        .headless_runtime((300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.shared_window_keys().is_empty());

    // Primary handler opens panel-a on frame().
    let (x, y) = rt.find("open-a").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.shared_window_keys(), ["panel-a"]);

    // Secondary handler inside with_window opens panel-b automatically when with_window returns.
    rt.with_window("panel-a", |w| {
        w.frame(0.0);
        let (bx, by) = w.find("open-b").unwrap();
        w.pointer_down(bx, by);
        w.pointer_up(bx, by);
        w.frame(1.0 / 60.0);
    })
    .expect("panel-a open");
    assert_eq!(rt.shared_window_keys(), ["panel-a", "panel-b"]);

    // Direct rt.update opening a third window drains immediately without needing a frame.
    rt.update(|_, tx| {
        tx.open_shared_window(SharedWindowSpec::new("panel-c", "Panel C", (120.0, 80.0), panel_b));
    });
    assert_eq!(rt.shared_window_keys(), ["panel-a", "panel-b", "panel-c"]);

    let has_b = rt.with_window("panel-b", |w| {
        w.frame(0.0);
        w.find("panel-panel-b").is_some()
    });
    assert_eq!(has_b, Some(true));
    assert_eq!(rt.state.step, 2);
}

#[test]
fn with_window_syncs_shared_mutations_across_primary_and_peers() {
    #[derive(Default)]
    struct State {
        count: usize,
        poll_hits: usize,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 120.0).children([
            el().key("main-inc").size(80.0, 30.0).on_press(|s: &mut State| s.count += 1),
            el().key(format!("main-{}", s.count)).size(80.0, 20.0),
        ])
    }

    fn peer_view(s: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("peer").to_owned();
        col().size(200.0, 120.0).children([
            el().key(format!("{key}-inc")).size(80.0, 30.0).on_press(|s: &mut State| s.count += 10),
            el().key(format!("{key}-{}", s.count)).size(80.0, 20.0),
        ])
    }

    fn peer_poll(s: &mut State, _clock: f64, _tx: &mut Tx) -> bool {
        if s.poll_hits == 0 {
            s.poll_hits += 1;
            s.count += 100;
            true
        } else {
            false
        }
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 120.0), State::default, main_view));
    let _a = app.shared_window(SharedWindowSpec::new("peer-a", "A", (200.0, 120.0), peer_view));
    let _b = app.shared_window(
        SharedWindowSpec::new("peer-b", "B", (200.0, 120.0), peer_view).poll(peer_poll),
    );
    let mut rt = app.headless_runtime((200.0, 120.0), Env::new(true, 1.0));

    rt.frame(0.0);
    rt.with_window("peer-a", |w| { w.frame(0.0); }).unwrap();
    assert!(rt.find("main-0").is_some());
    assert_eq!(rt.with_window("peer-a", |w| w.find("peer-a-0").is_some()), Some(true));

    // 1. Primary press mutates count -> peer-a syncs and rebuilds.
    let (mx, my) = rt.find("main-inc").unwrap();
    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("main-1").is_some());
    assert_eq!(
        rt.with_window("peer-a", |w| { w.frame(1.0 / 60.0); w.find("peer-a-1").is_some() }),
        Some(true)
    );

    // 2. peer-a press mutates count -> primary and peer-b both sync.
    rt.with_window("peer-a", |w| {
        let (ax, ay) = w.find("peer-a-inc").unwrap();
        w.pointer_down(ax, ay);
        w.pointer_up(ax, ay);
        w.frame(2.0 / 60.0);
        assert!(w.find("peer-a-11").is_some());
    })
    .unwrap();
    rt.frame(2.0 / 60.0);
    assert!(rt.find("main-11").is_some());

    // 3. peer-b's poll mutates count (+100) -> primary and peer-a both see 111.
    rt.with_window("peer-b", |w| {
        w.frame(0.0);
        assert!(w.find("peer-b-111").is_some());
    })
    .unwrap();
    rt.frame(3.0 / 60.0);
    assert!(rt.find("main-111").is_some());
    assert_eq!(
        rt.with_window("peer-a", |w| { w.frame(3.0 / 60.0); w.find("peer-a-111").is_some() }),
        Some(true)
    );

    // 4. Direct state edit + invalidate() on primary syncs peer-a.
    rt.state.count = 200;
    rt.invalidate();
    assert_eq!(
        rt.with_window("peer-a", |w| { w.frame(4.0 / 60.0); w.find("peer-a-200").is_some() }),
        Some(true)
    );
}

#[test]
fn local_only_never_rebuilds_peers_in_either_direction() {
    struct State {
        primary_local: bool,
        secondary_local: bool,
        shared_count: usize,
        views_primary: Rc<Cell<usize>>,
        views_a: Rc<Cell<usize>>,
        views_b: Rc<Cell<usize>>,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        s.views_primary.set(s.views_primary.get() + 1);
        col().size(240.0, 180.0).children([
            el().key("p-local-tx").size(100.0, 30.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.primary_local = !s.primary_local;
                tx.local_only();
            }),
            el().key("p-local-el").size(100.0, 30.0).local_only(true).on_press(|s: &mut State| {
                s.primary_local = !s.primary_local;
            }),
            el().key("p-focusable").focusable(true).size(100.0, 30.0),
            el().key("p-shared").size(100.0, 30.0).on_press(|s: &mut State| {
                s.shared_count += 1;
            }),
            el().key(if s.primary_local { "p-on" } else { "p-off" }).size(60.0, 20.0),
            text(format!("P:{}", s.shared_count)).key("p-count"),
        ])
    }

    fn peer_a_view(s: &State, _: &mut Cx<State>) -> El {
        s.views_a.set(s.views_a.get() + 1);
        col().size(240.0, 180.0).children([
            el().key("a-local-tx").size(100.0, 30.0).on_press(|s: &mut State, tx: &mut Tx| {
                s.secondary_local = !s.secondary_local;
                tx.local_only();
            }),
            el().key("a-local-el").size(100.0, 30.0).local_only(true).on_press(|s: &mut State| {
                s.secondary_local = !s.secondary_local;
            }),
            el().key("a-focusable").focusable(true).size(100.0, 30.0),
            el().key("a-shared").size(100.0, 30.0).on_press(|s: &mut State| {
                s.shared_count += 10;
            }),
            el().key(if s.secondary_local { "a-on" } else { "a-off" }).size(60.0, 20.0),
            text(format!("A:{}", s.shared_count)).key("a-count"),
        ])
    }

    fn peer_b_view(s: &State, _: &mut Cx<State>) -> El {
        s.views_b.set(s.views_b.get() + 1);
        el().size(200.0, 100.0).child(text(format!("B:{}", s.shared_count)))
    }

    let views_primary = Rc::new(Cell::new(0));
    let views_a = Rc::new(Cell::new(0));
    let views_b = Rc::new(Cell::new(0));
    let (vp, va, vb) = (Rc::clone(&views_primary), Rc::clone(&views_a), Rc::clone(&views_b));

    let spec = AppSpec::new("Main", (240.0, 180.0), || unreachable!(), main_view);
    let mut app = App::new(spec).init(move || State {
        primary_local: false,
        secondary_local: false,
        shared_count: 0,
        views_primary: vp,
        views_a: va,
        views_b: vb,
    });
    let _a = app.shared_window(SharedWindowSpec::new("a", "A", (240.0, 180.0), peer_a_view));
    let _b = app.shared_window(SharedWindowSpec::new("b", "B", (200.0, 100.0), peer_b_view));
    let mut rt = app.headless_runtime((240.0, 180.0), Env::new(true, 1.0));

    rt.frame(0.0);
    rt.with_window("a", |w| w.frame(0.0)).unwrap();
    rt.with_window("b", |w| w.frame(0.0)).unwrap();
    let (p0, a0, b0) = (views_primary.get(), views_a.get(), views_b.get());

    // 1. Primary tx.local_only() + El::local_only(true) + pure-local focus + local update:
    //    primary rebuilds, peers A and B do NOT rebuild.
    let (x, y) = rt.find("p-local-tx").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("p-on").is_some());

    let (x, y) = rt.find("p-local-el").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("p-off").is_some());

    let (x, y) = rt.find("p-focusable").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(3.0 / 60.0);

    rt.update(|s, tx| {
        s.primary_local = true;
        tx.local_only();
    });
    rt.frame(4.0 / 60.0);
    assert!(views_primary.get() > p0);

    rt.with_window("a", |w| w.frame(4.0 / 60.0)).unwrap();
    rt.with_window("b", |w| w.frame(4.0 / 60.0)).unwrap();
    assert_eq!(views_a.get(), a0, "primary local_only must not rebuild peer A");
    assert_eq!(views_b.get(), b0, "primary local_only must not rebuild peer B");

    // 2. Secondary tx.local_only() + El::local_only(true) + pure-local focus + local update:
    //    peer A rebuilds, primary and peer B do NOT rebuild.
    let p_before = views_primary.get();
    rt.with_window("a", |w| {
        let (x, y) = w.find("a-local-tx").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(5.0 / 60.0);
        assert!(w.find("a-on").is_some());

        let (x, y) = w.find("a-local-el").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(6.0 / 60.0);
        assert!(w.find("a-off").is_some());

        let (x, y) = w.find("a-focusable").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(7.0 / 60.0);

        w.update(|s, tx| {
            s.secondary_local = true;
            tx.local_only();
        });
        w.frame(8.0 / 60.0);
    })
    .unwrap();
    assert!(views_a.get() > a0);

    rt.frame(8.0 / 60.0);
    rt.with_window("b", |w| w.frame(8.0 / 60.0)).unwrap();
    assert_eq!(views_primary.get(), p_before, "secondary local_only must not rebuild primary");
    assert_eq!(views_b.get(), b0, "secondary local_only must not rebuild peer B");

    // 3. Shared mutation on secondary DOES rebuild both primary and peer B.
    let a_before = views_a.get();
    rt.with_window("a", |w| {
        let (x, y) = w.find("a-shared").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(9.0 / 60.0);
    })
    .unwrap();
    assert_eq!(views_a.get(), a_before + 1);
    rt.frame(9.0 / 60.0);
    rt.with_window("b", |w| w.frame(9.0 / 60.0)).unwrap();
    assert_eq!(views_primary.get(), p_before + 1, "shared mutation on secondary rebuilds primary");
    assert_eq!(views_b.get(), b0 + 1, "shared mutation on secondary rebuilds peer B");
    assert_eq!(rt.state.shared_count, 10);
}

#[test]
fn request_close_window_handles_veto_allow_on_close_and_keep_running() {
    #[derive(Default)]
    struct State {
        unsaved: bool,
        close_requests: Vec<Option<String>>,
        closes: Vec<Option<String>>,
        confirm_shown: bool,
    }

    fn main_view(s: &State, _: &mut Cx<State>) -> El {
        el().key(if s.confirm_shown { "confirm-shown" } else { "confirm-hidden" }).size(200.0, 100.0)
    }

    fn doc_view(_: &State, cx: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).child(
            el().key(format!("doc-{}", cx.window_key().unwrap_or("none"))).focusable(true).size(100.0, 40.0),
        )
    }

    fn on_close_req(s: &mut State, tx: &mut Tx) -> CloseResponse {
        s.close_requests.push(tx.window_key().map(str::to_owned));
        if s.unsaved {
            s.confirm_shown = true;
            CloseResponse::Defer
        } else {
            CloseResponse::Close
        }
    }

    fn on_close(s: &mut State, tx: &mut Tx) {
        s.closes.push(tx.window_key().map(str::to_owned));
        s.confirm_shown = false;
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 100.0), || State { unsaved: true, ..Default::default() }, main_view));
    let _ephemeral = app.shared_window(
        SharedWindowSpec::new("doc", "Doc", (200.0, 100.0), doc_view)
            .on_close_request(on_close_req)
            .on_close(on_close),
    );
    let kept_handle: WindowHandle = app.shared_window(
        SharedWindowSpec::new("palette", "Palette", (200.0, 100.0), doc_view)
            .keep_running()
            .on_close(on_close),
    );

    let mut rt = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.find("confirm-hidden").is_some());
    assert_eq!(rt.shared_window_keys(), ["doc", "palette"]);

    // 1. Vetoed close request: returns false, stays open, skips on_close, syncs state to primary.
    assert!(!rt.request_close_window("doc"));
    assert_eq!(rt.shared_window_keys(), ["doc", "palette"]);
    assert_eq!(rt.state.close_requests, [Some("doc".into())]);
    assert!(rt.state.closes.is_empty());
    rt.frame(1.0 / 60.0);
    assert!(rt.find("confirm-shown").is_some(), "on_close_request mutation synced to primary");

    // 2. Allowed close request: returns true, runs on_close with window_key, drops !keep_running.
    rt.state.unsaved = false;
    assert!(rt.request_close_window("doc"));
    assert_eq!(rt.shared_window_keys(), ["palette"]);
    assert!(rt.with_window("doc", |_| ()).is_none());
    assert!(!rt.request_close_window("doc"), "closing already-closed window returns false");
    assert_eq!(rt.state.close_requests, [Some("doc".into()), Some("doc".into())]);
    assert_eq!(rt.state.closes, [Some("doc".into())]);
    rt.frame(2.0 / 60.0);
    assert!(rt.find("confirm-hidden").is_some(), "on_close mutation synced to primary");

    // Dropping !keep_running lets the same key reopen cleanly.
    rt.update(|_, tx| {
        tx.open_shared_window(SharedWindowSpec::new("doc", "Doc Reopened", (200.0, 100.0), doc_view));
    });
    assert_eq!(rt.shared_window_keys(), ["palette", "doc"]);

    // 3. keep_running window: hides on close, retains tree, re-shows via WindowHandle::open().
    rt.with_window("palette", |w| {
        w.frame(0.0);
        assert!(w.find("doc-palette").is_some());
    })
    .unwrap();
    assert!(rt.request_close_window("palette"));
    assert_eq!(rt.shared_window_keys(), ["doc"]);
    assert!(rt.with_window("palette", |_| ()).is_none());
    assert!(!rt.request_close_window("palette"), "hidden keep_running window does not close twice");
    assert_eq!(rt.state.closes, [Some("doc".into()), Some("palette".into())]);

    kept_handle.open();
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.shared_window_keys(), ["palette", "doc"]);
    // Retained tree is already populated before even calling frame() again.
    let retained = rt.with_window("palette", |w| w.find("doc-palette").is_some());
    assert_eq!(retained, Some(true));
}

#[test]
fn tx_close_window_runs_on_close_bypasses_close_request_and_supports_reopen_and_quit() {
    #[derive(Default)]
    struct State {
        close_requests: usize,
        closes: Vec<Option<String>>,
    }

    fn main_view(_: &State, _: &mut Cx<State>) -> El {
        el().size(200.0, 100.0)
    }

    fn secondary_view(_: &State, _: &mut Cx<State>) -> El {
        col().size(200.0, 100.0).children([
            el().key("self-close").size(100.0, 30.0).on_press(|_: &mut State, tx: &mut Tx| {
                tx.close_window();
            }),
            el().key("self-quit").size(100.0, 30.0).on_press(|_: &mut State, tx: &mut Tx| {
                tx.quit();
            }),
        ])
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 100.0), State::default, main_view));
    let _w1 = app.shared_window(
        SharedWindowSpec::new("ephemeral", "Ephemeral", (200.0, 100.0), secondary_view)
            .on_close_request(|s: &mut State, _| {
                s.close_requests += 1;
                CloseResponse::Defer
            })
            .on_close(|s: &mut State, tx: &mut Tx| {
                s.closes.push(tx.window_key().map(str::to_owned));
                // Opening a replacement window from on_close works even as this window drops.
                tx.open_shared_window(SharedWindowSpec::new("followup", "Followup", (200.0, 100.0), secondary_view));
            }),
    );
    let kept = app.shared_window(
        SharedWindowSpec::new("kept", "Kept", (200.0, 100.0), secondary_view)
            .keep_running()
            .on_close(|s: &mut State, tx: &mut Tx| {
                s.closes.push(tx.window_key().map(str::to_owned));
            }),
    );

    let mut rt = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Clicking tx.close_window() inside ephemeral bypasses on_close_request, runs on_close,
    // drops ephemeral, and materializes followup queued by on_close.
    rt.with_window("ephemeral", |w| {
        w.frame(0.0);
        let (x, y) = w.find("self-close").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(1.0 / 60.0);
    })
    .unwrap();
    assert_eq!(rt.state.close_requests, 0, "tx.close_window bypasses on_close_request");
    assert_eq!(rt.state.closes, [Some("ephemeral".into())]);
    assert_eq!(rt.shared_window_keys(), ["kept", "followup"]);

    // tx.close_window() on keep_running hides it and runs on_close; handle.open() restores it.
    rt.with_window("kept", |w| {
        w.update(|_, tx| tx.close_window());
    })
    .unwrap();
    assert_eq!(rt.shared_window_keys(), ["followup"]);
    assert_eq!(rt.state.closes, [Some("ephemeral".into()), Some("kept".into())]);
    kept.open();
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.shared_window_keys(), ["kept", "followup"]);

    // tx.quit() in a secondary window propagates to primary's shell_request.
    assert_eq!(rt.shell_request, None);
    rt.with_window("followup", |w| {
        w.frame(0.0);
        let (x, y) = w.find("self-quit").unwrap();
        w.pointer_down(x, y);
        w.pointer_up(x, y);
        w.frame(3.0 / 60.0);
    })
    .unwrap();
    assert_eq!(rt.shell_request, Some(Shell::Quit));

    // Primary's own tx.close_window() leaves rt.shell_request readable as before.
    rt.shell_request = None;
    rt.update(|_, tx| tx.close_window());
    assert_eq!(rt.shell_request, Some(Shell::Close));
}

#[test]
fn cross_window_in_app_drag_and_independent_window_pixels_work_between_primary_and_secondary() {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CardId(u32);

    #[derive(Default)]
    struct State {
        hovers: Vec<(Option<String>, crate::PayloadHoverPhase)>,
        drops: Vec<(Option<String>, u32)>,
        ends: Vec<(Option<String>, PayloadDragOutcome)>,
    }

    fn window_view(s: &State, cx: &mut Cx<State>) -> El {
        let key = cx.window_key().unwrap_or("none").to_owned();
        let card = if key == "main" { 7 } else { 42 };
        col().size(300.0, 200.0).children([
            el().key(format!("{key}-src"))
                .size(100.0, 60.0)
                .on_drag_payload(move |_: &State| Some(DragPayload::new(CardId(card))))
                .on_payload_drag_end(|s: &mut State, outcome, tx| {
                    s.ends.push((tx.window_key().map(str::to_owned), outcome));
                }),
            el().key(format!("{key}-dst"))
                .size(200.0, 100.0)
                .accepts_payload(|_: &State, p| p.is::<CardId>())
                .on_payload_hover(|s: &mut State, ev, tx| {
                    s.hovers.push((tx.window_key().map(str::to_owned), ev.phase()));
                })
                .on_payload_drop(|s: &mut State, p, _, tx| {
                    if let Some(id) = p.downcast_ref::<CardId>() {
                        s.drops.push((tx.window_key().map(str::to_owned), id.0));
                    }
                }),
            el().key(format!("{key}-drops-{}", s.drops.len())).size(40.0, 20.0),
        ])
    }

    let mut app = App::new(AppSpec::new("Main", (300.0, 200.0), State::default, window_view));
    let _b = app.shared_window(SharedWindowSpec::new("b", "Window B", (300.0, 200.0), window_view));
    let mut rt = app.headless_runtime((300.0, 200.0), Env::new(true, 1.0));

    rt.set_window_pixels(Some((0, 0)));
    rt.frame(0.0);
    rt.with_window("b", |w| {
        w.set_window_pixels(Some((400, 100)));
        w.frame(0.0);
    })
    .unwrap();

    // 1. Primary -> Secondary drag and drop.
    let (sx, sy) = rt.find("main-src").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_move(sx + 20.0, sy);
    rt.frame(1.0 / 60.0);
    assert!(rt.is_app_dragging());

    rt.with_window("b", |w| {
        assert!(w.is_app_dragging());
        let (dx, dy) = w.find("b-dst").unwrap();
        w.pointer_move(dx, dy);
        w.frame(2.0 / 60.0);
        assert_eq!(w.app_drag_hovered().as_deref(), Some("b-dst"));
        w.pointer_up(dx, dy);
        w.frame(3.0 / 60.0);
        assert!(!w.is_app_dragging());
        assert!(w.find("b-drops-1").is_some());
    })
    .unwrap();

    rt.frame(4.0 / 60.0);
    assert!(!rt.is_app_dragging());
    assert!(rt.find("main-drops-1").is_some(), "drop mutation in B synced to primary");
    assert_eq!(rt.state.drops, [(Some("b".into()), 7)]);
    assert_eq!(rt.state.ends, [(Some("main".into()), PayloadDragOutcome::Dropped)]);

    // 2. Secondary -> Primary drag and drop.
    rt.state.ends.clear();
    rt.with_window("b", |w| {
        let (sx, sy) = w.find("b-src").unwrap();
        w.pointer_down(sx, sy);
        w.pointer_move(sx + 20.0, sy);
        w.frame(5.0 / 60.0);
        assert!(w.is_app_dragging());
    })
    .unwrap();

    let (dx, dy) = rt.find("main-dst").unwrap();
    rt.pointer_move(dx, dy);
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.app_drag_hovered().as_deref(), Some("main-dst"));
    rt.pointer_up(dx, dy);
    rt.frame(7.0 / 60.0);
    assert!(!rt.is_app_dragging());

    rt.with_window("b", |w| {
        w.frame(8.0 / 60.0);
        assert!(w.find("b-drops-2").is_some());
    })
    .unwrap();
    assert_eq!(rt.state.drops, [(Some("b".into()), 7), (Some("main".into()), 42)]);
    assert_eq!(rt.state.ends, [(Some("b".into()), PayloadDragOutcome::Dropped)]);

    // 3. Secondary uses its own set_window_pixels((400, 100)) for ReleasedOutside.
    rt.state.ends.clear();
    rt.with_window("b", |w| {
        let (sx, sy) = w.find("b-src").unwrap();
        w.pointer_down(sx, sy);
        w.pointer_move(350.0, 250.0);
        w.frame(9.0 / 60.0);
        w.pointer_up(350.0, 250.0);
        w.frame(10.0 / 60.0);
    })
    .unwrap();
    assert_eq!(
        rt.state.ends,
        [(Some("b".into()), PayloadDragOutcome::ReleasedOutside { screen: Some((750, 350)) })]
    );
}

#[test]
fn with_window_restores_primary_and_secondary_state_on_panic_unwind() {
    #[derive(Default)]
    struct State {
        value: usize,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        el().key(format!("{}-{}", cx.window_key().unwrap_or("none"), s.value)).size(100.0, 60.0)
    }

    let mut app = App::new(AppSpec::new("Main", (200.0, 100.0), State::default, view));
    let _b = app.shared_window(SharedWindowSpec::new("b", "B", (200.0, 100.0), view));
    let mut rt = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.with_window("b", |w| {
            w.update(|s, _| s.value = 9);
            panic!("intentional test panic");
        });
    }));
    assert!(panicked.is_err());

    // Primary and secondary are cleanly restored after unwind, and the pre-panic mutation synced.
    assert_eq!(rt.window_key(), Some("main"));
    assert_eq!(rt.shared_window_keys(), ["b"]);
    assert_eq!(rt.state.value, 9);
    rt.frame(1.0 / 60.0);
    assert!(rt.find("main-9").is_some());
    assert_eq!(
        rt.with_window("b", |w| {
            assert_eq!(w.window_key(), Some("b"));
            w.frame(1.0 / 60.0);
            w.find("b-9").is_some()
        }),
        Some(true)
    );
}