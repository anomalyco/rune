//! Layout reads find their element whether a few reads scan the tree or many index it.

use super::*;
use crate::el::row;

struct Cells { width: f32, reads: usize, seen: std::rc::Rc<std::cell::RefCell<Vec<Option<[f32; 2]>>>> }

fn view(s: &Cells, cx: &mut Cx<Cells>) -> El {
    let mut seen: Vec<Option<[f32; 2]>> = (0..s.reads).map(|i| cx.layout_size(&format!("cell{i}"))).collect();
    seen.push(cx.layout_size("panel/cell3"));
    seen.push(cx.layout_size("missing"));
    *s.seen.borrow_mut() = seen;
    let cells = |w: f32| (0..12).map(move |i| el().key(format!("cell{i}")).w(w + i as f32).h(10.0));
    col()
        .child(row().key("other").children(cells(1.0)))
        .child(row().key("panel").children(cells(s.width)))
}

#[test]
fn few_and_many_reads_see_the_same_rects() {
    for reads in [2, 12] {
        let seen = std::rc::Rc::default();
        let mut rt = Runtime::new(Cells { width: 20.0, reads, seen: std::rc::Rc::clone(&seen) }, view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.width = 30.0);
        for _ in 0..3 { rt.frame(1.0 / 60.0); }
        let seen = seen.borrow();
        assert_eq!(seen.len(), reads + 2);
        for (i, size) in seen[..reads].iter().enumerate() {
            assert_eq!(*size, Some([1.0 + i as f32, 10.0]), "{reads} reads: cell{i} is the first one keyed so");
        }
        assert_eq!(seen[reads], Some([33.0, 10.0]), "{reads} reads: a scoped selector finds the panel's cell");
        assert_eq!(seen[reads + 1], None, "{reads} reads");
    }
}

type Seen = std::rc::Rc<std::cell::RefCell<[Option<[f32; 4]>; 2]>>;

/// A 200-point viewport over a hundred 40-point virtual rows, each with a keyed label 5 points
/// down, reading where row 27 and its label lie.
fn virtual_view(seen: &Seen, cx: &mut Cx<Seen>) -> El {
    *seen.borrow_mut() = [cx.window_layout("r27"), cx.window_layout("r27/label")];
    let rows = col().key("rows").w_full().growth(crate::GrowthSpec::default())
        .virtual_rows(100, 40.0, |_: &Seen, i| format!("r{i}").into(), |_: &Seen, _| {
            col().w_full().h(40.0).pt(5.0).child(el().key("label").w(10.0).h(10.0))
        });
    col().w_full().h_full().child(col().key("list").w_full().h(200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
}

#[test]
fn a_virtual_row_reads_where_it_draws_with_rows_culled_above() {
    let seen = Seen::default();
    let mut rt = Runtime::new(std::rc::Rc::clone(&seen), virtual_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 1000.0));
    for _ in 0..4 { rt.frame(1.0 / 60.0); }
    assert!(rt.commit.virtuals.values().next().unwrap().before > 0.0, "rows above the window are culled");
    let drawn = |key: &str| rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).map(|e| e.rect);
    let [row, label] = *seen.borrow();
    assert_eq!(drawn("r27").map(|r| r[1]), Some(80.0), "row 27 draws 1080 points down, scrolled 1000");
    assert_eq!(row, drawn("r27"), "the row reads where it draws");
    let label_drawn = rt.elements().into_iter().find(|e| e.path.contains("/r27/") && e.key.as_deref() == Some("label")).map(|e| e.rect);
    assert_eq!(label, label_drawn, "so does an element inside it");
}

#[test]
fn scoped_window_layout_reads_target_matching_subtree_scan_and_indexed() {
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct ScopedOut {
        unscoped: Option<[f32; 4]>,
        win_in: Option<[f32; 4]>,
        win_in_with: Option<[f32; 4]>,
        layout_in: Option<[f32; 4]>,
        layout_in_w: Option<f32>,
        size_in: Option<[f32; 2]>,
        memo_win_x: Option<f32>,
        missing_scope: Option<[f32; 4]>,
        missing_key: Option<[f32; 4]>,
        wrong_scope: Option<[f32; 4]>,
    }

    struct State {
        extra_reads: usize,
        out: Rc<RefCell<ScopedOut>>,
    }

    fn scoped_view(s: &State, cx: &mut Cx<State>) -> El {
        for i in 0..s.extra_reads {
            let _ = cx.layout_size(&format!("pad-{i}"));
        }
        *s.out.borrow_mut() = ScopedOut {
            unscoped: cx.window_layout("close"),
            win_in: cx.window_layout_in("panel-b", "close"),
            win_in_with: cx.window_layout_in_with("panel-b", "close", |r| r),
            layout_in: cx.layout_in("panel-b", "close"),
            layout_in_w: cx.layout_in_with("panel-b", "close", |r| r[2]),
            size_in: cx.layout_size_in("panel-b", "close"),
            memo_win_x: crate::memo::window_layout_in_with("panel-b", "close", |r| r[0]),
            missing_scope: cx.window_layout_in_with("missing-panel", "close", |r| r),
            missing_key: cx.window_layout_in_with("panel-b", "missing-key", |r| r),
            wrong_scope: cx.window_layout_in_with("panel-b", "only-a", |r| r),
        };
        // Intermediate keyed `header` sits between `panel-*` and `close`, so subtree scoping
        // must match ancestors above the immediate keyed parent too.
        row()
            .child(
                col().key("panel-a").w(100.0).h(100.0).child(
                    col().key("header").w_full().h(40.0)
                        .child(el().key("close").w(20.0).h(12.0))
                        .child(el().key("only-a").w(10.0).h(10.0)),
                ),
            )
            .child(
                col().key("panel-b").w(150.0).h(100.0).pl(15.0).pt(10.0).child(
                    col().key("header").w_full().h(50.0)
                        .child(el().key("close").w(34.0).h(18.0)),
                ),
            )
            .children((0..s.extra_reads).map(|i| el().key(format!("pad-{i}")).w(1.0).h(1.0)))
    }

    for extra_reads in [0, 12] {
        let out = Rc::new(RefCell::new(ScopedOut::default()));
        let mut rt = Runtime::new(
            State { extra_reads, out: Rc::clone(&out) },
            scoped_view,
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let got = out.borrow();
        let rect_a = [0.0, 0.0, 20.0, 12.0];
        let rect_b = [115.0, 10.0, 34.0, 18.0];
        assert_eq!(got.unscoped, Some(rect_a), "extra_reads={extra_reads}: unscoped reads panel-a");
        assert_eq!(got.win_in, Some(rect_b), "extra_reads={extra_reads}: window_layout_in reads panel-b");
        assert_eq!(got.win_in_with, Some(rect_b), "extra_reads={extra_reads}: window_layout_in_with reads panel-b");
        assert_eq!(got.layout_in, Some(rect_b), "extra_reads={extra_reads}: layout_in reads panel-b");
        assert_eq!(got.layout_in_w, Some(34.0), "extra_reads={extra_reads}: layout_in_with reads panel-b");
        assert_eq!(got.size_in, Some([34.0, 18.0]), "extra_reads={extra_reads}: layout_size_in reads panel-b");
        assert_eq!(got.memo_win_x, Some(115.0), "extra_reads={extra_reads}: memo::window_layout_in_with reads panel-b");
        assert_eq!(got.missing_scope, None, "extra_reads={extra_reads}: missing scope returns None");
        assert_eq!(got.missing_key, None, "extra_reads={extra_reads}: missing key returns None");
        assert_eq!(got.wrong_scope, None, "extra_reads={extra_reads}: key in sibling subtree returns None");
    }
}

#[test]
fn scoped_layout_read_does_not_match_root_node_for_missing_scope() {
    use std::cell::RefCell;

    type RootSeen = RefCell<(Option<[f32; 4]>, Option<[f32; 4]>)>;
    fn root_view(seen: &RootSeen, cx: &mut Cx<RootSeen>) -> El {
        *seen.borrow_mut() = (
            cx.window_layout("close"),
            cx.window_layout_in_with("panel-b", "close", |r| r),
        );
        el().key("close").w(40.0).h(20.0)
    }

    let mut rt = Runtime::new(RootSeen::default(), root_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let (unscoped, scoped) = *rt.state.borrow();
    assert_eq!(unscoped, Some([0.0, 0.0, 200.0, 100.0]));
    assert_eq!(scoped, None, "root node is not inside a missing scope");
}

#[test]
fn scoped_window_layout_in_with_invalidates_only_when_scoped_target_moves() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct State {
        runs: Rc<Cell<usize>>,
        past: Rc<RefCell<Option<bool>>>,
    }

    fn panel(scope: &str, scroll_key: &str) -> El {
        col().key(scope.to_owned()).w(120.0).h(100.0).child(
            col().key(scroll_key.to_owned()).w_full().h_full()
                .scroll(crate::ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(40.0))
                .child(col().key("header").w_full().h(20.0).child(el().key("close").w(20.0).h(20.0)))
                .child(el().w_full().h(300.0)),
        )
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        *s.past.borrow_mut() = cx.window_layout_in_with("panel-b", "close", |r| r[1] < 20.0);
        row().child(panel("panel-a", "scroll-a")).child(panel("panel-b", "scroll-b"))
    }

    let runs = Rc::new(Cell::new(0));
    let past = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        State { runs: Rc::clone(&runs), past: Rc::clone(&past) },
        view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(*past.borrow(), Some(false), "panel-b close starts at y=40");
    let settled_runs = runs.get();

    // Moving panel-a's close past y=20 must not invalidate panel-b's reader.
    rt.update_if(|_, tx| { tx.scroll_to_y("scroll-a", 60.0); false });
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert_eq!(runs.get(), settled_runs, "scrolling panel-a must not re-run panel-b reader");
    assert_eq!(*past.borrow(), Some(false));

    // Moving panel-b's close without crossing the predicate threshold must not re-run either.
    rt.update_if(|_, tx| { tx.scroll_to_y("scroll-b", 10.0); false });
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert_eq!(runs.get(), settled_runs, "unchanged projected value must not re-run");
    assert_eq!(*past.borrow(), Some(false));

    // Crossing the threshold in panel-b invalidates and updates the read.
    rt.update_if(|_, tx| { tx.scroll_to_y("scroll-b", 30.0); false });
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert!(runs.get() > settled_runs, "crossing predicate in panel-b must invalidate");
    assert_eq!(*past.borrow(), Some(true), "panel-b close is now at y=10 < 20");
}

#[test]
fn scoped_layout_memo_invalidation_is_isolated_per_subtree() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    struct State {
        b_pad: f32,
        builds_a: Rc<Cell<usize>>,
        builds_b: Rc<Cell<usize>>,
        seen_a: Rc<RefCell<Option<f32>>>,
        seen_b: Rc<RefCell<Option<f32>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        let a_el = crate::memo::memo("read-a", 0, || {
            s.builds_a.set(s.builds_a.get() + 1);
            *s.seen_a.borrow_mut() = cx.window_layout_in_with("panel-a", "close", |r| r[0]);
            el().w(10.0).h(10.0)
        });
        let b_el = crate::memo::memo("read-b", 0, || {
            s.builds_b.set(s.builds_b.get() + 1);
            *s.seen_b.borrow_mut() = cx.window_layout_in_with("panel-b", "close", |r| r[0]);
            el().w(10.0).h(10.0)
        });
        col()
            .child(row().child(a_el).child(b_el))
            .child(
                row()
                    .child(col().key("panel-a").w(100.0).h(40.0).pl(5.0).child(el().key("close").w(20.0).h(20.0)))
                    .child(col().key("panel-b").w(150.0).h(40.0).pl(s.b_pad).child(el().key("close").w(20.0).h(20.0))),
            )
    }

    let builds_a = Rc::new(Cell::new(0));
    let builds_b = Rc::new(Cell::new(0));
    let seen_a = Rc::new(RefCell::new(None));
    let seen_b = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        State {
            b_pad: 10.0,
            builds_a: Rc::clone(&builds_a),
            builds_b: Rc::clone(&builds_b),
            seen_a: Rc::clone(&seen_a),
            seen_b: Rc::clone(&seen_b),
        },
        view,
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(*seen_a.borrow(), Some(5.0));
    assert_eq!(*seen_b.borrow(), Some(110.0));
    let (a0, b0) = (builds_a.get(), builds_b.get());

    rt.update(|s, _| s.b_pad = 35.0);
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    assert_eq!(builds_a.get(), a0, "panel-a memo must stay cached when only panel-b moves");
    assert!(builds_b.get() > b0, "panel-b memo must rebuild when panel-b close moves");
    assert_eq!(*seen_a.borrow(), Some(5.0));
    assert_eq!(*seen_b.borrow(), Some(135.0));
}

#[test]
fn scoped_layout_read_finds_text_highlight_inside_scope() {
    use std::cell::RefCell;

    type HlSeen = RefCell<(Option<f32>, Option<f32>, Option<f32>)>;
    fn hl_view(seen: &HlSeen, cx: &mut Cx<HlSeen>) -> El {
        *seen.borrow_mut() = (
            cx.window_layout_in_with("panel-a", "mark", |r| r[0]),
            cx.window_layout_in_with("panel-b", "mark", |r| r[0]),
            cx.window_layout_in_with("missing", "mark", |r| r[0]),
        );
        let hl = |text_str: &str| {
            crate::el::text(text_str)
                .font(crate::TextStyle::new(14.0, 400.0).lh(20.0))
                .text_highlight(crate::TextHighlight::new(0..4, crate::Color::WHITE).key("mark"))
        };
        row()
            .child(col().key("panel-a").w(120.0).h(40.0).child(hl("alpha")))
            .child(col().key("panel-b").w(120.0).h(40.0).child(hl("beta")))
    }

    let mut rt = Runtime::new(HlSeen::default(), hl_view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let (a, b, missing) = *rt.state.borrow();
    assert!(a.is_some_and(|x| x < 20.0), "panel-a highlight at left: {a:?}");
    assert!(b.is_some_and(|x| x >= 120.0), "panel-b highlight starts in panel-b: {b:?}");
    assert_eq!(missing, None, "missing scope returns None for text highlights");
}

#[test]
fn first_time_read_on_mounted_unmoved_key_settles_in_one_pass() {
    use std::cell::{Cell, RefCell};

    struct State {
        open: bool,
        runs: Cell<usize>,
        seen: RefCell<Vec<(Option<f32>, Option<f32>, Option<f32>)>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.open {
            s.seen.borrow_mut().push((
                cx.layout_with("model", |r| r[1]),
                cx.window_layout_with("model", |r| r[1]),
                cx.layout_with("dup", |r| r[2]),
            ));
        }
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("scroller")
                    .w(200.0)
                    .h(100.0)
                    .scroll(crate::ScrollSpec { stick_bottom: false })
                    .child(el().w_full().h(40.0))
                    .child(el().key("model").size(80.0, 24.0))
                    .child(el().w_full().h(200.0)),
            )
            .child(col().key("a").child(el().key("dup").size(30.0, 10.0)))
            .child(col().key("b").child(el().key("dup").size(90.0, 10.0)))
    }

    let mut rt = Runtime::new(
        State { open: false, runs: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 25.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.built);
    assert!(!rt.commit.layout_seen.rects.contains_key("model"));

    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.open = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 1, "already-mounted unmoved keys settle in 1 pass");
    assert_eq!(*rt.state.seen.borrow(), vec![(Some(40.0), Some(15.0), Some(30.0))]);
}

#[test]
fn first_time_read_on_newly_mounted_key_settles_on_pass_two() {
    use std::cell::{Cell, RefCell};

    struct State {
        open: bool,
        runs: Cell<usize>,
        seen: RefCell<Vec<Option<[f32; 4]>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        let mut root = col().w_full().h_full();
        if s.open {
            s.seen.borrow_mut().push(cx.window_layout_with("late", |r| r));
            root = root.child(el().key("late").size(80.0, 24.0));
        }
        root
    }

    let mut rt = Runtime::new(
        State { open: false, runs: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.open = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 2, "newly mounted key must settle on Pass 2");
    assert_eq!(*rt.state.seen.borrow(), vec![None, Some([0.0, 0.0, 80.0, 24.0])]);
}

#[test]
fn first_time_read_on_moving_mounted_key_triggers_pass_two() {
    use std::cell::{Cell, RefCell};

    struct State {
        open: bool,
        width: f32,
        runs: Cell<usize>,
        seen: RefCell<Vec<Option<f32>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.open {
            s.seen.borrow_mut().push(cx.layout_with("target", |r| r[2]));
        }
        col().w_full().h_full().child(el().key("target").size(s.width, 24.0))
    }

    let mut rt = Runtime::new(
        State { open: false, width: 100.0, runs: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.open = true;
        s.width = 180.0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 2, "moved key must trigger Pass 2");
    assert_eq!(*rt.state.seen.borrow(), vec![Some(100.0), Some(180.0)]);
}

#[test]
fn first_time_read_inside_memo_seeds_and_replays_same_rect() {
    use std::cell::Cell;

    struct State {
        open: bool,
        tick: u32,
        width: f32,
        runs: Cell<usize>,
        memo_builds: Cell<usize>,
        seen: Cell<Option<[f32; 4]>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        let mut root = col().w_full().h_full().pl(15.0).pt(25.0).child(el().key("anchor").size(s.width, 20.0));
        if s.open {
            let popup = crate::memo::memo("picker", 0u8, || {
                s.memo_builds.set(s.memo_builds.get() + 1);
                s.seen.set(crate::memo::window_layout_with("anchor", |r| r));
                el().size(40.0, 40.0)
            });
            root = root.child(popup);
        }
        let _ = s.tick;
        root
    }

    let mut rt = Runtime::new(
        State { open: false, tick: 0, width: 90.0, runs: Cell::new(0), memo_builds: Cell::new(0), seen: Cell::new(None) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.open = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 1);
    assert_eq!(rt.state.memo_builds.get(), 1);
    assert_eq!(rt.state.seen.get(), Some([15.0, 25.0, 90.0, 20.0]));

    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.tick += 1;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 1);
    assert_eq!(rt.state.memo_builds.get(), 1, "memo must replay on identical seeded rect");

    rt.update(|s, tx| {
        tx.instant();
        s.width = 130.0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.memo_builds.get(), 2, "replayed memo must stay subscribed when anchor moves");
    assert_eq!(rt.state.seen.get(), Some([15.0, 25.0, 130.0, 20.0]));
}

#[test]
fn first_time_read_on_exiting_key_returns_none() {
    use std::cell::{Cell, RefCell};

    struct State {
        show: bool,
        read: bool,
        runs: Cell<usize>,
        seen: RefCell<Vec<Option<[f32; 4]>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.read {
            s.seen.borrow_mut().push(cx.window_layout_with("ghost", |r| r));
        }
        let parent = col().key("parent").w_full().h_full();
        if s.show {
            parent.child(
                el().key("ghost")
                    .size(60.0, 24.0)
                    .fill(crate::color::Color::WHITE)
                    .transition(crate::Transition::offset(24.0, 0.0))
                    .transition_motion(crate::Anim::INSTANT, crate::Curve::tween(0.2, crate::Easing::EASE_OUT)),
            )
        } else {
            parent.child_exit(crate::Transition::offset(-24.0, 0.0))
        }
    }

    let mut rt = Runtime::new(
        State { show: true, read: false, runs: Cell::new(0), seen: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0);
    rt.update(|s, tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(0.0);
    assert!(rt.tree.nodes.len() > rt.commit.memo.present_len, "ghost stays in exiting tail");
    assert!(rt.elements().into_iter().any(|e| e.key.as_deref() == Some("ghost") && e.exiting));

    let runs_before = rt.state.runs.get();
    rt.update(|s, _| s.read = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 1);
    assert_eq!(*rt.state.seen.borrow(), vec![None], "exiting key must not be returned by fallback");
}

#[test]
fn first_time_read_skips_fallback_after_release_hidden_and_indexes_past_scan_limit() {
    use std::cell::{Cell, RefCell};

    struct State {
        read_all: bool,
        runs: Cell<usize>,
        first_seen: RefCell<Option<Option<f32>>>,
        widths: RefCell<Vec<Option<f32>>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.runs.set(s.runs.get() + 1);
        if s.read_all {
            let widths: Vec<_> = (0..12).map(|i| cx.layout_with(&format!("k{i}"), |r| r[2])).collect();
            let mut first = s.first_seen.borrow_mut();
            if first.is_none() {
                *first = Some(widths[0]);
            }
            *s.widths.borrow_mut() = widths;
        }
        col().w_full().h_full().children((0..12).map(|i| el().key(format!("k{i}")).size(10.0 + i as f32, 8.0)))
    }

    let mut rt = Runtime::new(
        State { read_all: false, runs: Cell::new(0), first_seen: RefCell::new(None), widths: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 12 first-time reads exceed `SCAN_READS` (8) and still settle in 1 pass via lazy `KeyIndex`.
    let runs_before = rt.state.runs.get();
    rt.update(|s, tx| {
        tx.instant();
        s.read_all = true;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.runs.get() - runs_before, 1);
    let expected: Vec<_> = (0..12).map(|i| Some(10.0 + i as f32)).collect();
    assert_eq!(*rt.state.widths.borrow(), expected);

    // After `release_hidden`, `tree.built` is false so a fresh runtime's first-time read skips fallback.
    let mut rt2 = Runtime::new(
        State { read_all: false, runs: Cell::new(0), first_seen: RefCell::new(None), widths: RefCell::new(Vec::new()) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt2.frame(0.0);
    rt2.core_mut().release_hidden();
    assert!(!rt2.tree.built);
    let runs_before = rt2.state.runs.get();
    rt2.update(|s, tx| {
        tx.instant();
        s.read_all = true;
    });
    rt2.frame(1.0 / 60.0);
    assert_eq!(*rt2.state.first_seen.borrow(), Some(None), "release_hidden disables Pass-1 fallback");
    assert_eq!(rt2.state.runs.get() - runs_before, 2);
}
