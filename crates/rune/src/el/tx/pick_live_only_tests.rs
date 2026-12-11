//! Deterministic headless tests for [`Tx::live_only`] inside [`Tx::element_at`] and sibling
//! presented-frame read callbacks.

use std::cell::Cell;
use std::rc::Rc;

use crate::{
    Color, Cx, El, Env, Live, Pick, Runtime, ScrollSpec, Spring, TextEdit, TextStyle, Tx, col, el,
    text, text_input,
};

fn scroll_y<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let Some(i) = core.live_named(None, key) else { panic!("missing live scroll viewport {key:?}") };
    let id = core.tree.nodes[i].id;
    core.semantic_view().scroll_state(id).map_or(0.0, |st| st.offset)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused && !e.exiting).and_then(|e| e.key)
}

#[test]
fn element_at_live_only_skips_view_rebuild_while_default_and_mutating_commit() {
    #[derive(Default)]
    struct App {
        mode: u8,
        should_commit: bool,
        label: String,
        views: Cell<u32>,
        answers: u32,
        found: bool,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        col().children([el().key("box").size(40.0, 20.0), text(s.label.clone()).key("lbl")])
    }
    fn poll(s: &mut App, _: f64, tx: &mut Tx) -> bool {
        match s.mode {
            0 => {}
            1 => tx.element_at(10.0, 10.0, |s: &mut App, picked, _| {
                s.answers += 1;
                s.found = picked.is_some_and(|p| p.path().contains("box"));
            }),
            2 => tx.element_at(10.0, 10.0, |s: &mut App, picked, tx| {
                s.answers += 1;
                s.found = picked.is_some_and(|p| p.path().contains("box"));
                tx.live_only();
            }),
            _ => tx.element_at(10.0, 10.0, |s: &mut App, picked, tx| {
                s.answers += 1;
                s.found = picked.is_some_and(|p| p.path().contains("box"));
                if s.should_commit {
                    s.should_commit = false;
                    s.label = format!("hit-{}", s.answers);
                } else {
                    tx.live_only();
                }
            }),
        }
        false
    }

    for &(mode, frames, want_answers, want_views) in &[(0, 10, 0, 0), (1, 10, 10, 10), (2, 20, 20, 0)] {
        let mut rt = Runtime::new(App { mode, ..App::default() }, view, (200.0, 50.0), Env::new(false, 2.0));
        rt.poll = Some(poll);
        for _ in 0..3 { rt.frame(1.0 / 60.0); }
        let (v0, a0) = (rt.state.views.get(), rt.state.answers);
        for _ in 0..frames { rt.frame(1.0 / 60.0); }
        assert_eq!(rt.state.answers - a0, want_answers, "mode {mode} answers");
        assert_eq!(rt.state.views.get() - v0, want_views, "mode {mode} view builds");
        if mode != 0 { assert!(rt.state.found, "mode {mode} must hit box"); }
        if mode == 2 { assert!(!rt.core().commit.dirty); }
    }

    // Mode 3: conditional commit inside element_at skips rebuilds until it omits live_only().
    let mut rt = Runtime::new(App { mode: 3, ..App::default() }, view, (200.0, 50.0), Env::new(false, 2.0));
    rt.poll = Some(poll);
    for _ in 0..2 { rt.frame(1.0 / 60.0); }
    let v0 = rt.state.views.get();
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.views.get(), v0, "no-change frames must skip view");
    rt.state.should_commit = true;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), v0 + 1, "mutating callback without live_only must rebuild view");
    assert!(rt.state.label.starts_with("hit-"));
    for _ in 0..5 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.state.views.get(), v0 + 1, "subsequent no-change frames stay clean");
}

#[test]
fn element_at_live_only_runs_tx_side_effects_live_updates_and_preserves_outer_motion() {
    struct State {
        views: Cell<u32>,
        alpha: Live<f32>,
        hits: u32,
        shifted: bool,
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let pad = if s.shifted { 40.0 } else { 0.0 };
        col().size(200.0, 160.0)
            .child(
                el().key("box")
                    .mt(pad)
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .motion(Spring::new(0.4, 0.0))
                    .live_opacity(&s.alpha),
            )
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("field")
                    .size(120.0, 24.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
            .child(
                col().key("scroll").size(120.0, 60.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(200.0)),
            )
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0), alpha: Live::new(1.0), hits: 0, shifted: false, edit: TextEdit::default() },
        view,
        (200.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let v0 = rt.state.views.get();

    // 1. wake_after + scroll_to_instant + Live update + set_title inside a live_only element_at:
    //    all take effect without running view().
    let stale = rt.update_if(|_, tx| {
        tx.element_at(10.0, 10.0, |s: &mut State, picked, tx| {
            assert!(picked.is_some_and(|p| p.key() == Some("box")));
            s.hits += 1;
            s.alpha.set(0.25);
            tx.live_only();
            tx.wake_after(std::time::Duration::from_millis(50));
            tx.scroll_to_instant("scroll", 0.0, 40.0);
            tx.set_title("picked");
        });
        false
    });
    assert!(stale, "scroll request still marks frame stale");
    assert!(!rt.core().commit.dirty, "live_only callback must not dirty commit");
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hits, 1);
    assert_eq!(rt.state.views.get(), v0, "wake, scroll, title, and Live update run without view rebuild");
    assert!(rt.wake_deadline().is_some(), "wake_after scheduled");
    assert!((scroll_y(&rt, "scroll") - 40.0).abs() < 1e-3, "scroll_to_instant applied");
    let Some((_, alpha)) = rt.presented("box") else { panic!("box must be presented") };
    assert!((alpha - 0.25).abs() < 1e-3, "Live opacity repainted (got {alpha})");
    assert_eq!(rt.core().host.window_title.current(), Some("picked"));

    // 2. tx.focus inside a live_only element_at still commits so focus updates cleanly.
    let stale = rt.update_if(|_, tx| {
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            tx.live_only();
            tx.focus("field", true);
        });
        false
    });
    assert!(stale, "focus request must mark frame stale");
    assert!(rt.core().commit.dirty, "focus request must mark commit dirty");
    rt.frame(1.0 / 60.0);
    // Focusing a `text_input` with `.on_edit` runs `view()` once on commit and once more in
    // `settle_reads_and_focus` after `sync_input_focus` updates `edit.focused = true`.
    assert_eq!(rt.state.views.get(), v0 + 2, "focus request commits view and settles input focus");
    assert_eq!(focused_key(&rt).as_deref(), Some("field"));

    // 3. A live_only pick callback calling tx.instant() must not snap an outer animated commit.
    rt.update(|s, tx| {
        s.shifted = true;
        tx.animated();
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            tx.instant();
            tx.live_only();
        });
    });
    let animating = rt.frame(1.0 / 60.0);
    let Some((rect, _)) = rt.presented("box") else { panic!("box must be presented") };
    assert!(animating && rect[1] < 39.0, "live_only pick callback must not snap outer animated commit (y={})", rect[1]);
}

#[test]
fn pick_reads_live_only_covers_siblings_mixing_update_if_resting_wake_and_panic() {
    #[derive(Default)]
    struct State {
        views: Cell<u32>,
        count: u32,
        poll_live: bool,
        poll_ask: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col().key("root").size(200.0, 100.0)
            .child(el().key("box").size(40.0, 20.0).fill(Color::WHITE))
            .child(text(format!("c={}", s.count)).key("txt"))
    }
    fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
        if s.poll_ask {
            let live = s.poll_live;
            tx.element_at(10.0, 10.0, move |s: &mut State, picked, tx| {
                if picked.is_some() { s.count += 1; }
                if live { tx.live_only(); }
            });
        }
        false
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.frame(0.0);
    let v0 = rt.state.views.get();

    // 1. Read-only live_only across sibling PickRead arms leaves update_if non-stale and skips view.
    let stale = rt.update_if(|_, tx| {
        tx.element_at_with(10.0, 10.0, Pick::default(), |s: &mut State, p, tx| { assert!(p.is_some()); s.count += 1; tx.live_only(); });
        tx.element_at_in("root", 10.0, 10.0, |s: &mut State, p, tx| { assert!(p.is_some()); s.count += 1; tx.live_only(); });
        tx.element_at_erased(10.0, 10.0, |s, p, tx| {
            assert!(p.is_some());
            if let Some(st) = s.cast::<State>() { st.count += 1; }
            tx.live_only();
        });
        tx.elements_at(10.0, 10.0, |s: &mut State, stack, tx| { assert!(!stack.is_empty()); s.count += 1; tx.live_only(); });
        tx.read_layout("box", |s: &mut State, r, tx| { assert!(r.is_some()); s.count += 1; tx.live_only(); });
        tx.read_presented("box", |s: &mut State, r, tx| { assert!(r.is_some()); s.count += 1; tx.live_only(); });
        tx.read_elements(|s: &mut State, els, tx| { assert!(!els.is_empty()); s.count += 1; tx.live_only(); });
        tx.read_frame_damage(|s: &mut State, _, tx| { s.count += 1; tx.live_only(); });
        false
    });
    assert!(!stale, "pure live_only pick reads in update_if(false) must not mark stale");
    assert!(!rt.core().commit.dirty);
    assert_eq!(rt.state.count, 8);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), v0, "all live_only pick read arms skip view rebuild");

    // 2. Mixing live_only and mutating pick reads in either order still commits cleanly.
    for live_first in [true, false] {
        let before = rt.state.views.get();
        let stale = rt.update_if(move |_, tx| {
            if live_first {
                tx.element_at(10.0, 10.0, |_: &mut State, _, tx| tx.live_only());
                tx.element_at(10.0, 10.0, |s: &mut State, _, _| s.count += 1);
            } else {
                tx.element_at(10.0, 10.0, |s: &mut State, _, _| s.count += 1);
                tx.element_at(10.0, 10.0, |_: &mut State, _, tx| tx.live_only());
            }
            false
        });
        assert!(stale, "live_first={live_first}: mutating pick read must mark stale");
        assert!(rt.core().commit.dirty);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.views.get(), before + 1, "live_first={live_first}: mutating pick read rebuilds view");
    }

    // 3. Nested element_at queued from a live_only pick read marks update_if stale so next frame runs it.
    let stale = rt.update_if(|_, tx| {
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            tx.live_only();
            tx.element_at(10.0, 10.0, |s: &mut State, p, tx| {
                assert!(p.is_some());
                s.count += 10;
                tx.live_only();
            });
        });
        false
    });
    assert!(stale, "nested pick read must mark update_if stale");
    let before_nested = rt.state.views.get();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.count, 20);
    assert_eq!(rt.state.views.get(), before_nested, "nested live_only pick read also skips view rebuild");

    // 4. resting_wake (poll_alone): live_only stays asleep, mutating wakes to commit.
    rt.state.poll_ask = true;
    rt.state.poll_live = true;
    assert_eq!(rt.resting_wake(), Some(false));
    assert!(!rt.core().commit.dirty);
    rt.state.poll_live = false;
    assert_eq!(rt.resting_wake(), Some(true));
    assert!(rt.core().commit.dirty);
    rt.state.poll_ask = false;
    rt.frame(1.0 / 60.0);

    // 5. Panic after tx.live_only() under panic recovery still dirties commit and stops later reads.
    rt.core_mut().set_panic_recovery_enabled(true);
    let ran_second = Rc::new(Cell::new(false));
    let ran_second_c = ran_second.clone();
    let stale = rt.update_if(move |_, tx| {
        tx.element_at(10.0, 10.0, |_: &mut State, _, tx| {
            tx.live_only();
            panic!("live_only pick boom");
        });
        tx.element_at(10.0, 10.0, move |_: &mut State, _, tx| {
            ran_second_c.set(true);
            tx.live_only();
        });
        false
    });
    assert!(stale, "panicking pick read must mark stale");
    assert!(rt.core().is_panicked());
    assert!(rt.core().commit.dirty, "panicking live_only pick read must dirty commit");
    assert!(!ran_second.get(), "subsequent pick reads must not run after panic");
}