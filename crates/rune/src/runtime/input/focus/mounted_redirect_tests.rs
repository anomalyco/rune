//! Tests for immediate same-frame focus redirects to already-mounted elements (#13194).

use std::cell::Cell;

use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, ScrollSpec, col, el};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.core()
        .focused_index()
        .and_then(|i| rt.core().tree.node(i).key.as_deref().map(str::to_owned))
}

fn btn(key: &'static str) -> El {
    el().key(key)
        .role("button")
        .label(key)
        .size(96.0, 28.0)
        .focusable(true)
}

fn tab<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn mounted_focus_redirect_skips_view_rebuild() {
    #[derive(Clone, Copy, Default)]
    enum Kind {
        #[default]
        WhenShown,
        WhenShownIn,
        Focus,
    }

    #[derive(Default)]
    struct S {
        kind: Kind,
        builds: Cell<usize>,
        log: Vec<(&'static str, bool)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        col().key("root").size(240.0, 200.0)
            .child(btn("before"))
            .child(
                col().key("row")
                    .on_focus_within_change(|s: &mut S, w, tx| {
                        tx.live_only();
                        s.log.push(("row-within", w));
                    })
                    .child(btn("first").on_focus_change(|s: &mut S, f, tx| {
                        tx.live_only();
                        s.log.push(("first", f));
                        if f {
                            match s.kind {
                                Kind::WhenShown => tx.focus_when_shown("remembered", true),
                                Kind::WhenShownIn => tx.focus_when_shown_in("row", "remembered", true),
                                Kind::Focus => tx.focus("remembered", true),
                            }
                        }
                    }))
                    .child(btn("remembered").on_focus_change(|s: &mut S, f, tx| {
                        tx.live_only();
                        s.log.push(("remembered", f));
                    })),
            )
    }

    for kind in [Kind::WhenShown, Kind::WhenShownIn, Kind::Focus] {
        let mut rt = Runtime::new(S { kind, ..S::default() }, view, (240.0, 200.0), Env::new(true, 1.0));
        rt.check_live_only(false);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("before", true));
        rt.frame(1.0 / 60.0);
        assert_eq!(focused_key(&rt).as_deref(), Some("before"));

        let builds0 = rt.state.builds.get();
        let commits0 = rt.stats.commits;
        rt.state.log.clear();

        tab(&mut rt);

        assert_eq!(focused_key(&rt).as_deref(), Some("remembered"));
        assert_eq!(rt.state.builds.get(), builds0, "mounted live_only redirect must not rebuild view");
        assert_eq!(rt.stats.commits, commits0, "mounted live_only redirect must not commit");
        assert_eq!(
            rt.state.log,
            vec![("first", true), ("row-within", true), ("first", false), ("remembered", true)],
        );
    }
}

#[test]
fn mounted_focus_redirect_preserves_reveal_contract() {
    #[derive(Default)]
    struct S {
        reveal: bool,
        builds: Cell<usize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        col().key("root").size(240.0, 160.0)
            .child(btn("before"))
            .child(
                col().key("vp").size(200.0, 80.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(btn("first").on_focus_change(|s: &mut S, f, tx| {
                        tx.live_only();
                        if f {
                            if s.reveal {
                                tx.focus_when_shown_and_reveal("far", true);
                            } else {
                                tx.focus_when_shown("far", true);
                            }
                        }
                    }))
                    .child(el().size(100.0, 220.0))
                    .child(btn("far")),
            )
    }

    for reveal in [false, true] {
        let mut rt = Runtime::new(S { reveal, ..S::default() }, view, (240.0, 160.0), Env::new(true, 1.0));
        rt.check_live_only(false);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("before", true));
        rt.frame(1.0 / 60.0);

        let builds0 = rt.state.builds.get();
        let commits0 = rt.stats.commits;
        tab(&mut rt);
        for _ in 0..30 {
            rt.frame(1.0 / 60.0);
        }

        assert_eq!(focused_key(&rt).as_deref(), Some("far"));
        assert_eq!(rt.state.builds.get(), builds0, "reveal={reveal}: must not rebuild view");
        assert_eq!(rt.stats.commits, commits0, "reveal={reveal}: must not commit");
        let y = rt.scroll_offset_f64("vp").unwrap().1;
        if reveal {
            assert!(y > 100.0, "focus_when_shown_and_reveal should scroll far into view, got {y}");
        } else {
            assert_eq!(y, 0.0, "plain focus_when_shown must keep non-scrolling behavior, got {y}");
        }
    }
}

#[test]
fn mounted_focus_redirect_bounds_hops_and_keeps_required_rebuilds() {
    // 1. Two bouncing live_only handlers terminate (at most one immediate hop, then commit path).
    #[derive(Default)]
    struct Bounce {
        a_hits: usize,
        b_hits: usize,
    }
    fn bounce_view(_: &Bounce, _: &mut Cx<Bounce>) -> El {
        col().size(240.0, 160.0)
            .child(btn("a").on_focus_change(|s: &mut Bounce, f, tx| {
                tx.live_only();
                if f {
                    s.a_hits += 1;
                    tx.focus_when_shown("b", true);
                }
            }))
            .child(btn("b").on_focus_change(|s: &mut Bounce, f, tx| {
                tx.live_only();
                if f {
                    s.b_hits += 1;
                    tx.focus_when_shown("a", true);
                }
            }))
    }
    let mut brt = Runtime::new(Bounce::default(), bounce_view, (240.0, 160.0), Env::new(true, 1.0));
    brt.check_live_only(false);
    brt.frame(0.0);
    tab(&mut brt);
    // 1 initial + 1 immediate hop, plus at most 3 commit rounds of 4 settle passes (14 total).
    assert!(
        brt.state.a_hits >= 1 && brt.state.b_hits >= 1 && brt.state.a_hits + brt.state.b_hits <= 14,
        "unexpected bounce counts: a={}, b={}",
        brt.state.a_hits,
        brt.state.b_hits,
    );

    // 2. Unmounted target, dirty destination callback, and key-context observer still commit.
    #[derive(Default)]
    struct Cases {
        show_late: bool,
        ask_late: bool,
        dirty_dest: bool,
        watch_ctx: bool,
        dest_seen: bool,
        saw_ctx: Cell<bool>,
        builds: Cell<usize>,
    }
    fn cases_view(s: &Cases, cx: &mut Cx<Cases>) -> El {
        s.builds.set(s.builds.get() + 1);
        if s.watch_ctx {
            s.saw_ctx.set(cx.has_key_context("Card"));
        }
        let mut root = col().size(240.0, 180.0)
            .child(btn("a").on_focus_change(|s: &mut Cases, f, tx| {
                tx.live_only();
                if f {
                    tx.focus_when_shown(if s.ask_late { "late" } else { "b" }, true);
                }
            }))
            .child(btn("b").key_context("Card").on_focus_change(|s: &mut Cases, f, tx| {
                if !s.dirty_dest {
                    tx.live_only();
                }
                if f {
                    s.dest_seen = true;
                }
            }));
        if s.show_late {
            root = root.child(btn("late"));
        }
        root
    }

    // 2a. Unmounted target stays owed until mounted.
    let mut urt = Runtime::new(Cases { ask_late: true, ..Cases::default() }, cases_view, (240.0, 180.0), Env::new(true, 1.0));
    urt.check_live_only(false);
    urt.frame(0.0);
    tab(&mut urt);
    assert_eq!(focused_key(&urt).as_deref(), Some("a"));
    urt.update(|s, _| s.show_late = true);
    urt.frame(1.0 / 60.0);
    assert_eq!(focused_key(&urt).as_deref(), Some("late"));

    // 2b. Non-live_only destination callback still rebuilds.
    let mut drt = Runtime::new(Cases { dirty_dest: true, ..Cases::default() }, cases_view, (240.0, 180.0), Env::new(true, 1.0));
    drt.check_live_only(false);
    drt.frame(0.0);
    let builds0 = drt.state.builds.get();
    tab(&mut drt);
    assert_eq!(focused_key(&drt).as_deref(), Some("b"));
    assert!(drt.state.dest_seen);
    assert!(drt.state.builds.get() > builds0, "dirty destination callback must rebuild");

    // 2c. View reading Cx::has_key_context still rebuilds when focus moves into a new context.
    let mut crt = Runtime::new(Cases { watch_ctx: true, ..Cases::default() }, cases_view, (240.0, 180.0), Env::new(true, 1.0));
    crt.check_live_only(false);
    crt.frame(0.0);
    assert!(!crt.state.saw_ctx.get());
    let builds0 = crt.state.builds.get();
    tab(&mut crt);
    assert_eq!(focused_key(&crt).as_deref(), Some("b"));
    assert!(crt.state.builds.get() > builds0, "key-context observer must rebuild");
    assert!(crt.state.saw_ctx.get());
}

#[test]
fn mounted_focus_redirect_does_not_bypass_active_modal() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(240.0, 180.0)
            .child(btn("behind"))
            .child(
                col().key("dialog").size(200.0, 100.0).modal(true, |_: &mut ()| {})
                    .child(btn("inside-a").autofocus())
                    .child(btn("inside-b").on_focus_change(|_: &mut (), f, tx| {
                        tx.live_only();
                        if f {
                            tx.focus_when_shown("behind", true);
                        }
                    })),
            )
    }
    let mut rt = Runtime::new((), view, (240.0, 180.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("inside-a"));
    tab(&mut rt);
    assert_ne!(focused_key(&rt).as_deref(), Some("behind"));
}

#[test]
fn live_only_key_handler_focus_on_mounted_element_skips_rebuild() {
    #[derive(Default)]
    struct S {
        builds: Cell<usize>,
        dirty_dest: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        col().size(240.0, 160.0)
            .child(btn("a").on_key(|_: &mut S, ev, tx| {
                if ev.key == Key::Text("g".into()) {
                    tx.live_only();
                    tx.focus_when_shown("b", true);
                    return true;
                }
                false
            }))
            .child(btn("b").on_focus_change(|s: &mut S, _, tx| {
                if !s.dirty_dest {
                    tx.live_only();
                }
            }))
    }

    for dirty_dest in [false, true] {
        let mut rt = Runtime::new(S { dirty_dest, ..S::default() }, view, (240.0, 160.0), Env::new(true, 1.0));
        rt.check_live_only(false);
        rt.frame(0.0);
        rt.update(|_, tx| tx.focus("a", true));
        rt.frame(1.0 / 60.0);

        let builds0 = rt.state.builds.get();
        let commits0 = rt.stats.commits;
        rt.key(KeyEvent { key: Key::Text("g".into()), mods: Mods::default() });
        rt.frame(1.0 / 60.0);

        assert_eq!(focused_key(&rt).as_deref(), Some("b"));
        if dirty_dest {
            assert!(rt.state.builds.get() > builds0, "dirty destination callback must rebuild");
        } else {
            assert_eq!(rt.state.builds.get(), builds0, "live_only key focus must not rebuild");
            assert_eq!(rt.stats.commits, commits0, "live_only key focus must not commit");
        }
    }
}
