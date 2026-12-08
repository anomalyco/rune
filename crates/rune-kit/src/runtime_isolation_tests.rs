//! Deterministic multi-runtime isolation, per-runtime rest, and drop-cleanup tests (#4058).

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use rune::{Cursor, Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, col, el};

use crate::budget::Budget;
use crate::chart::{PlotWidths, plot_widths_slot};
use crate::{Dialog, FindBar, Kit, root};

fn key_ev(key: Key) -> KeyEvent {
    KeyEvent { key, mods: Mods::default() }
}

#[test]
fn find_bar_release_gate_is_isolated_across_runtimes_on_same_thread() {
    struct App {
        query: TextEdit,
        accept_enter: bool,
        steps: usize,
        pane_ups: Vec<Key>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let bar = if s.accept_enter {
            FindBar::new(&s.query)
                .matches(Some(0), 3)
                .on_edit(|s: &mut App| &mut s.query)
                .on_step(|s: &mut App, _, _| s.steps += 1)
                .build(&k)
        } else {
            FindBar::new(&s.query)
                .matches(Some(0), 3)
                .on_edit(|s: &mut App| &mut s.query)
                .on_enter(|_: &mut App, _, _| false)
                .build(&k)
        };
        col()
            .key("pane")
            .on_key_up(|s: &mut App, ev, _| {
                s.pane_ups.push(ev.key.clone());
                true
            })
            .child(bar.key("find"))
    }

    let mut rt_swallow = Runtime::new(
        App { query: TextEdit::new("a"), accept_enter: true, steps: 0, pane_ups: Vec::new() },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut rt_decline = Runtime::new(
        App { query: TextEdit::new("b"), accept_enter: false, steps: 0, pane_ups: Vec::new() },
        view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );

    rt_swallow.frame(0.0);
    rt_swallow.update(|_, tx| tx.focus("find", false));
    rt_swallow.frame(0.0);

    rt_decline.frame(0.0);
    rt_decline.update(|_, tx| tx.focus("find", false));
    rt_decline.frame(0.0);

    // Enter down in rt_swallow arms swallow=true; Enter down in rt_decline arms swallow=false.
    // Previously an unkeyed thread-local RELEASE_GATE let rt_decline overwrite rt_swallow's gate.
    rt_swallow.key(key_ev(Key::Enter));
    rt_swallow.frame(0.0);
    assert_eq!(rt_swallow.state.steps, 1);

    rt_decline.key(key_ev(Key::Enter));
    rt_decline.frame(0.0);

    let _queued = rt_swallow.key_up(key_ev(Key::Enter));
    rt_swallow.frame(0.0);
    assert!(
        rt_swallow.state.pane_ups.is_empty(),
        "rt_swallow must still swallow its matching Enter key-up despite rt_decline declining Enter"
    );

    let _ = rt_decline.key_up(key_ev(Key::Enter));
    rt_decline.frame(0.0);
    assert_eq!(
        rt_decline.state.pane_ups,
        vec![Key::Enter],
        "rt_decline must still propagate its declined Enter key-up"
    );
}

#[test]
fn dialog_active_drag_cursor_is_isolated_across_runtimes_with_same_key() {
    #[derive(Default)]
    struct App {
        at: [f32; 2],
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        Dialog::new("shared-dialog", "Title")
            .open(true)
            .modal(false)
            .width(200.0)
            .fit()
            .movable(s.at, |s: &mut App, at| s.at = at)
            .child(col().w(160.0).h(40.0))
            .build(&k, &mut layer);
        root(col().w_full().h_full(), layer)
    }

    let mut rt_a = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    let mut rt_b = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    rt_a.frame(0.0);
    rt_a.settle_all();
    rt_a.frame(0.0);
    rt_b.frame(0.0);
    rt_b.settle_all();
    rt_b.frame(0.0);

    let header_a = rt_a
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("header"))
        .expect("rt_a header")
        .rect;
    let header_b = rt_b
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("header"))
        .expect("rt_b header")
        .rect;

    rt_a.pointer_down(header_a[0] + 24.0, header_a[1] + header_a[3] * 0.5);
    rt_a.frame(0.016);
    assert_eq!(rt_a.cursor(), Cursor::Grabbing);

    rt_b.pointer_move(header_b[0] + 24.0, header_b[1] + header_b[3] * 0.5);
    rt_b.frame(0.016);
    assert_eq!(rt_b.cursor(), Cursor::Grab, "dragging same-keyed dialog in rt_a must not leak cursor into rt_b");
}

#[test]
fn plot_widths_isolate_rest_and_drop_per_runtime() {
    struct PlotApp {
        width: f32,
        out: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>>,
    }

    fn plot_view(s: &PlotApp, _: &mut Cx<PlotApp>) -> El {
        let slot = plot_widths_slot();
        let _updated = slot.borrow_mut().update("shared-chart", s.width);
        *s.out.borrow_mut() = Some(Rc::downgrade(&slot));
        el()
    }

    std::thread::spawn(|| {
        let cap_a: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>> = Rc::new(RefCell::new(None));
        let cap_b: Rc<RefCell<Option<Weak<RefCell<PlotWidths>>>>> = Rc::new(RefCell::new(None));

        let mut rt_a = Runtime::new(
            PlotApp { width: 320.0, out: Rc::clone(&cap_a) },
            plot_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );
        let mut rt_b = Runtime::new(
            PlotApp { width: 640.0, out: Rc::clone(&cap_b) },
            plot_view,
            (100.0, 100.0),
            Env::new(true, 1.0),
        );

        rt_a.frame(0.0);
        rt_b.frame(0.0);
        let wa = cap_a.borrow().clone().unwrap();
        let wb = cap_b.borrow().clone().unwrap();
        assert_eq!(wa.upgrade().unwrap().borrow().get("shared-chart"), Some(320.0));
        assert_eq!(wb.upgrade().unwrap().borrow().get("shared-chart"), Some(640.0));

        // Resting rt_b clears only rt_b's plot widths.
        rt_b.rest();
        assert_eq!(wb.upgrade().unwrap().borrow().get("shared-chart"), None);
        assert_eq!(wa.upgrade().unwrap().borrow().get("shared-chart"), Some(320.0));

        // Dropping rt_a frees its PlotWidths slot immediately.
        drop(rt_a);
        assert!(wa.upgrade().is_none());
        drop(rt_b);
        assert!(wb.upgrade().is_none());
    })
    .join()
    .unwrap();
}

#[test]
fn shared_budget_preserves_both_live_windows_and_evicts_dropped_window() {
    std::thread::spawn(|| {
        let mut budget = Budget::new(1024);
        let mut rt_a = Runtime::new((), |_: &(), _| el(), (10.0, 10.0), Env::default());
        let mut rt_b = Runtime::new((), |_: &(), _| el(), (10.0, 10.0), Env::default());

        rt_a.frame(0.0);
        let _ev = budget.insert("doc_a", (), 64);

        rt_b.frame(0.0);
        let _ev = budget.insert("doc_b_stale", (), 64);

        rt_b.invalidate();
        rt_b.frame(0.01);
        let _ev = budget.insert("doc_b_live", (), 64);

        // Shared rest keeps both live runtimes' latest commits and evicts rt_b's stale commit.
        budget.rest();
        assert!(budget.peek("doc_a").is_some(), "live rt_a's latest commit stays cached");
        assert!(budget.peek("doc_b_live").is_some(), "live rt_b's latest commit stays cached");
        assert!(budget.peek("doc_b_stale").is_none(), "superseded commit is evicted");

        // Once rt_a drops, its commit stamp is released and evicted on the next rest.
        drop(rt_a);
        budget.rest();
        assert!(budget.peek("doc_a").is_none(), "dropped rt_a's entry is evicted at rest");
        assert!(budget.peek("doc_b_live").is_some(), "live rt_b's entry stays cached");
    })
    .join()
    .unwrap();
}
