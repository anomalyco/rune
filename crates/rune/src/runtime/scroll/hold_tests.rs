//! Headless tests for `Tx::hold_key_at`, `Tx::release_hold`, and `ScrollPos::held`.
use std::cell::RefCell;
use std::rc::Rc;

use super::*;
use crate::{Key, KeyEvent, Mods, ScrollPos, WheelEvent, col, el, row};

struct LogState {
    keys: Vec<String>,
    heights: Vec<f32>,
    stick_bottom: bool,
    scroll_anchor: bool,
    narrow_extra: f32,
    sync_held: Rc<RefCell<Vec<bool>>>,
    tx_held: Vec<bool>,
    last_read: Option<Option<ScrollPos>>,
}

impl LogState {
    fn new(count: usize) -> Self {
        let keys = (0..count).map(|i| format!("row-{i}")).collect();
        // Varying actual heights in 30..=200 pt against a 40 pt estimate.
        let heights = (0..count).map(|i| 30.0 + ((i * 37) % 171) as f32).collect();
        Self {
            keys,
            heights,
            stick_bottom: false,
            scroll_anchor: true,
            narrow_extra: 0.0,
            sync_held: Rc::new(RefCell::new(Vec::new())),
            tx_held: Vec::new(),
            last_read: None,
        }
    }

    fn prepend(&mut self, prefix: &str, count: usize, height: f32) {
        let mut new_keys: Vec<String> = (0..count).map(|i| format!("{prefix}-{i}")).collect();
        let mut new_heights = vec![height; count];
        new_keys.append(&mut self.keys);
        new_heights.append(&mut self.heights);
        self.keys = new_keys;
        self.heights = new_heights;
    }

    fn append(&mut self, prefix: &str, count: usize, height: f32) {
        for i in 0..count {
            self.keys.push(format!("{prefix}-{i}"));
            self.heights.push(height);
        }
    }
}

fn log_view(s: &LogState, cx: &mut Cx<LogState>) -> El {
    let (vw, vh) = cx.window_size();
    let sync_held = s.sync_held.clone();
    let list = col().key("rows").w_full().virtual_rows(
        s.keys.len(),
        40.0,
        |s: &LogState, i| s.keys[i].as_str().into(),
        |s: &LogState, i| {
            let h = s.heights[i] + s.narrow_extra;
            el().w_full().h(h)
        },
    );
    let mut vp = col()
        .key("list")
        .size(vw, vh)
        .scroll(ScrollSpec { stick_bottom: s.stick_bottom })
        .on_scroll_offset(move |pos: ScrollPos| {
            let mut log = sync_held.borrow_mut();
            if log.last().copied() != Some(pos.held) {
                log.push(pos.held);
            }
        })
        .on_scroll_offset_state(|s: &mut LogState, pos: ScrollPos, tx: &mut Tx| {
            if s.tx_held.last().copied() != Some(pos.held) {
                s.tx_held.push(pos.held);
            }
            tx.live_only();
        })
        .child(list);
    if s.scroll_anchor {
        vp = vp.scroll_anchor();
    }
    col().key("root").size(vw, vh).child(vp)
}

fn row_top<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<f32> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect[1])
}

fn vp_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap()
        .id;
    rt.scroll.scrolls[&id].offset
}

fn vp_pinned<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    let id = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap()
        .id;
    rt.scroll.scrolls[&id].pinned()
}

fn read_held(rt: &mut Runtime<LogState>, key: &str) -> bool {
    let key = key.to_owned();
    rt.state.last_read = None;
    rt.update(move |_, tx| {
        tx.read_scroll_offset(key, |s: &mut LogState, pos, _| s.last_read = Some(pos));
    });
    rt.state
        .last_read
        .take()
        .expect("read_scroll_offset callback ran")
        .expect("viewport exists")
        .held
}

#[test]
fn hold_key_at_survives_prepend_row_growth_and_resize_until_wheel() {
    assert!(std::mem::size_of::<Tx>() <= 400);
    let mut rt = Runtime::new(LogState::new(2000), log_view, (400.0, 300.0), Env::default());
    rt.frame(0.0);
    assert!(!read_held(&mut rt, "list"));

    // Jump deep into a 2,000-row virtual list with 40 pt estimate and 30..=200 pt rows.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-1500", 64.0);
    });
    rt.frame(1.0 / 120.0);
    let y = row_top(&rt, "row-1500").expect("row-1500 mounted");
    assert!((y - 64.0).abs() < 0.5, "initial hold landed at {y}, expected 64.0");
    assert!(read_held(&mut rt, "list"));

    // Let deferred overscan fill / settle across several frames; hold stays pinned at 64 pt.
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
        let y = row_top(&rt, "row-1500").expect("row-1500 stays mounted");
        assert!((y - 64.0).abs() < 0.5, "after settle frame row-1500 drifted to {y}");
    }

    // Prepend a page of 120 older rows at the top (far larger than the viewport).
    rt.update(|s, tx| {
        tx.instant();
        s.prepend("old", 120, 75.0);
    });
    rt.frame(1.0 / 120.0);
    let y = row_top(&rt, "row-1500").expect("row-1500 mounted after prepend");
    assert!((y - 64.0).abs() < 0.5, "after prepend row-1500 drifted to {y}");

    // Grow the mounted rows immediately above row-1500 (between the first row in view and target).
    rt.update(|s, tx| {
        tx.instant();
        let idx = s.keys.iter().position(|k| k == "row-1500").unwrap();
        s.heights[idx - 1] += 95.0;
        s.heights[idx - 2] += 130.0;
        s.heights[idx - 3] = 20.0;
    });
    rt.frame(1.0 / 120.0);
    let y = row_top(&rt, "row-1500").expect("row-1500 mounted after row growth");
    assert!((y - 64.0).abs() < 0.5, "after row growth row-1500 drifted to {y}");

    // Resize the window (both narrower with reflowed taller rows, and taller viewport).
    rt.set_viewport((260.0, 420.0), 1.0);
    rt.update(|s, tx| {
        tx.instant();
        s.narrow_extra = 28.0;
    });
    rt.frame(1.0 / 120.0);
    let y = row_top(&rt, "row-1500").expect("row-1500 mounted after resize");
    assert!((y - 64.0).abs() < 0.5, "after resize row-1500 drifted to {y}");
    assert!(read_held(&mut rt, "list"));

    // First wheel scroll ends the hold without being cancelled, even alongside a same-frame commit.
    let before_wheel = vp_offset(&rt, "list");
    rt.update(|s, tx| {
        tx.instant();
        s.append("tail", 5, 50.0);
    });
    rt.wheel(100.0, 100.0, -80.0);
    rt.frame(1.0 / 120.0);
    let after_wheel = vp_offset(&rt, "list");
    assert!(
        (after_wheel - (before_wheel + 80.0)).abs() < 1.0,
        "wheel scroll was cancelled or altered: before={before_wheel}, after={after_wheel}"
    );
    assert!(!read_held(&mut rt, "list"));

    // Both sync and stateful observers saw false -> true -> false.
    assert_eq!(&*rt.state.sync_held.borrow(), &[false, true, false]);
    assert_eq!(&rt.state.tx_held, &[false, true, false]);

    // Subsequent commits no longer pull row-1500 back to 64 pt.
    rt.update(|s, tx| {
        tx.instant();
        s.append("tail2", 3, 50.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(
        (vp_offset(&rt, "list") - after_wheel).abs() < 1.0,
        "released hold must not pull viewport back"
    );
}

#[test]
fn hold_key_at_detaches_stick_bottom_and_holds_at_top_and_end() {
    let mut state = LogState::new(40);
    state.stick_bottom = true;
    state.heights = vec![50.0; 40];
    let mut rt = Runtime::new(state, log_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    assert!(vp_pinned(&rt, "list"));

    // Hold the last row (clamped at the bottom initially): must detach stick_bottom.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-39", 40.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(!vp_pinned(&rt, "list"), "hold_key_at must detach stick_bottom");
    assert!(read_held(&mut rt, "list"));

    // Appending new rows lets row-39 settle at 40 pt instead of chasing the bottom.
    rt.update(|s, tx| {
        tx.instant();
        s.append("new", 20, 50.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(!vp_pinned(&rt, "list"));
    let y = row_top(&rt, "row-39").expect("row-39 mounted");
    assert!((y - 40.0).abs() < 0.5, "expected row-39 at 40.0, got {y}");

    // Hold the very first row at 64 pt: clamps to 0 initially, then lands at 64 pt after prepend.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-0", 64.0);
    });
    rt.frame(1.0 / 120.0);
    assert!((vp_offset(&rt, "list") - 0.0).abs() < 0.5);
    assert!((row_top(&rt, "row-0").unwrap() - 0.0).abs() < 0.5);

    rt.update(|s, tx| {
        tx.instant();
        s.prepend("earlier", 10, 50.0);
    });
    rt.frame(1.0 / 120.0);
    let y0 = row_top(&rt, "row-0").expect("row-0 mounted after prepend");
    assert!((y0 - 64.0).abs() < 0.5, "expected row-0 at 64.0 after prepend, got {y0}");

    // Programmatic scroll_to_bottom_instant cancels the hold and re-pins stick_bottom.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("list"));
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"));
    assert!(vp_pinned(&rt, "list"));
}

#[test]
fn hold_key_at_waits_for_missing_key_and_handles_release_and_noops() {
    let mut state = LogState::new(30);
    state.heights = vec![40.0; 30];
    let mut rt = Runtime::new(state, log_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    // Non-finite offset, empty key, and missing viewport are quiet no-ops.
    rt.update(|_, tx| {
        tx.hold_key_at("list", "row-5", f32::NAN);
        tx.hold_key_at("list", "row-5", f32::INFINITY);
        tx.hold_key_at("list", "", 20.0);
        tx.hold_key_at("missing-vp", "row-5", 20.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"));
    assert_eq!(vp_offset(&rt, "list"), 0.0);

    // Temporarily missing key stays armed and lands once the row loads.
    rt.update(|_, tx| tx.hold_key_at("list", "late-10", 32.0));
    rt.frame(1.0 / 120.0);
    assert!(read_held(&mut rt, "list"));
    assert_eq!(vp_offset(&rt, "list"), 0.0);

    rt.update(|s, tx| {
        tx.instant();
        s.append("late", 25, 40.0);
    });
    rt.frame(1.0 / 120.0);
    let y = row_top(&rt, "late-10").expect("late-10 mounted once loaded");
    assert!((y - 32.0).abs() < 0.5, "expected late-10 at 32.0, got {y}");

    // Explicit release_hold clears `held` without moving the offset and still notifies observers.
    let off = vp_offset(&rt, "list");
    rt.update(|_, tx| tx.release_hold("list"));
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"));
    assert!((vp_offset(&rt, "list") - off).abs() < 0.5);
    assert_eq!(rt.state.sync_held.borrow().last().copied(), Some(false));
    assert_eq!(rt.state.tx_held.last().copied(), Some(false));

    // Same-transaction hold followed by release leaves the viewport unheld.
    rt.update(|_, tx| {
        tx.hold_key_at("list", "row-5", 10.0);
        tx.release_hold("list");
    });
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"));
    assert!((vp_offset(&rt, "list") - off).abs() < 0.5);
}

#[test]
fn hold_key_at_ends_on_key_scroll_and_programmatic_scroll_and_wheel_notch() {
    let mut state = LogState::new(60);
    state.heights = vec![40.0; 60];
    let mut rt = Runtime::new(state, log_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);

    // 1. Key scroll (PageDown).
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-10", 20.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(read_held(&mut rt, "list"));
    let before = vp_offset(&rt, "list");
    rt.key(KeyEvent { key: Key::PageDown, mods: Mods::default() });
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"), "PageDown must end hold");
    assert!(vp_offset(&rt, "list") > before + 50.0);

    // 2. Programmatic scroll_to_y.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-20", 20.0);
    });
    rt.frame(1.0 / 120.0);
    assert!(read_held(&mut rt, "list"));
    rt.update(|_, tx| tx.scroll_to_y("list", 100.0));
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"), "scroll_to_y must end hold");
    assert!((vp_offset(&rt, "list") - 100.0).abs() < 0.5);

    // 3. Programmatic scroll_key_to.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-20", 20.0);
    });
    rt.frame(1.0 / 120.0);
    rt.update(|_, tx| tx.scroll_key_to("row-5", 10.0));
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"), "scroll_key_to must end hold");
    assert!((row_top(&rt, "row-5").unwrap() - 10.0).abs() < 0.5);

    // 4. Programmatic scroll_into_view.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-20", 20.0);
    });
    rt.frame(1.0 / 120.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.scroll_into_view("row-40");
    });
    rt.frame(1.0 / 120.0);
    assert!(!read_held(&mut rt, "list"), "scroll_into_view must end hold");

    // 5. Gliding wheel notch.
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("list", "row-20", 20.0);
    });
    rt.frame(1.0 / 120.0);
    let before_notch = vp_offset(&rt, "list");
    rt.wheel_event(WheelEvent::new(0.0, -100.0).at(100.0, 100.0).notch(true));
    rt.frame(1.0 / 60.0);
    assert!(!read_held(&mut rt, "list"), "wheel_notch must end hold");
    assert!(vp_offset(&rt, "list") > before_notch, "wheel_notch must advance offset");
}

#[test]
fn hold_key_at_is_scoped_and_isolated_across_sibling_viewports() {
    #[derive(Default)]
    struct Dual {
        left_extra: f32,
        right_extra: f32,
        left_held: Option<bool>,
        right_held: Option<bool>,
    }
    fn dual_view(s: &Dual, _: &mut Cx<Dual>) -> El {
        let pane = |name: &'static str, extra: f32| {
            let mut inner = col().w_full();
            for i in 0..30 {
                let h = if i == 9 { 40.0 + extra } else { 40.0 };
                inner = inner.child(el().key(format!("item-{i}")).w_full().h(h));
            }
            col()
                .key(name)
                .size(150.0, 200.0)
                .scroll(ScrollSpec::default())
                .scroll_anchor()
                .child(inner)
        };
        row()
            .size(300.0, 200.0)
            .child(pane("left", s.left_extra))
            .child(pane("right", s.right_extra))
    }

    let mut rt = Runtime::new(Dual::default(), dual_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.instant();
        tx.hold_key_at("left", "item-10", 50.0);
        tx.hold_key_at("right", "item-10", 80.0);
    });
    rt.frame(1.0 / 120.0);
    assert!((vp_offset(&rt, "left") - 350.0).abs() < 0.5);
    assert!((vp_offset(&rt, "right") - 320.0).abs() < 0.5);

    // Scrolling the right viewport (wheel) and growing both leaves left held and right released.
    rt.wheel(225.0, 100.0, -40.0);
    rt.update(|s, tx| {
        tx.instant();
        s.left_extra = 60.0;
        s.right_extra = 60.0;
    });
    rt.frame(1.0 / 120.0);
    assert!(
        (vp_offset(&rt, "left") - 410.0).abs() < 0.5,
        "left hold should compensate +60 pt, got {}",
        vp_offset(&rt, "left")
    );
    rt.update(|_, tx| {
        tx.read_scroll_offset("left", |s: &mut Dual, p, _| s.left_held = p.map(|p| p.held));
        tx.read_scroll_offset("right", |s: &mut Dual, p, _| s.right_held = p.map(|p| p.held));
    });
    assert_eq!(rt.state.left_held, Some(true));
    assert_eq!(rt.state.right_held, Some(false));
}

#[test]
fn targeted_scroll_destinations_preserve_sibling_holds_keeps_and_reveals() {
    use super::super::requests::{Event, Request};

    #[derive(Clone, Copy, Debug)]
    enum Op {
        Bottom,
        BottomInstant,
        ScrollTo,
        ScrollToY,
        ScrollToTop,
    }

    struct Dual {
        lead_h: f32,
        left_extra: f32,
        left_held: Option<bool>,
        right_held: Option<bool>,
    }

    // `right` is wider than `left` so `Runtime::scroll_to_top` selects `right` by area.
    fn dual_view(s: &Dual, _: &mut Cx<Dual>) -> El {
        let pane = |name: &'static str, w: f32, extra: f32| {
            let mut inner = col().w_full().child(
                el().key("lead")
                    .size(w, s.lead_h)
                    .motion(crate::Spring::new(0.4, 0.0)),
            );
            for i in 1..40 {
                let h = if i == 9 { 40.0 + extra } else { 40.0 };
                inner = inner.child(el().key(format!("r{i}")).size(w, h));
            }
            col()
                .key(name)
                .size(w, 200.0)
                .scroll(ScrollSpec::default())
                .child(inner)
        };
        row()
            .size(360.0, 200.0)
            .child(pane("left", 140.0, s.left_extra))
            .child(pane("right", 220.0, 0.0))
    }

    let make_keep = |viewport: &str| Keep {
        path: "item".into(),
        viewport: viewport.into(),
        was: 5.0,
        virtual_row: None,
        hold: None,
        fallbacks: Vec::new(),
        explicit: true,
        viewport_was: None,
    };

    let run_op = |rt: &mut Runtime<Dual>, op: Op| match op {
        Op::Bottom => rt.update(|_, tx| tx.scroll_to_bottom("right")),
        Op::BottomInstant => rt.update(|_, tx| tx.scroll_to_bottom_instant("right")),
        Op::ScrollTo => rt.update(|_, tx| tx.scroll_to("right", 0.0, 120.0)),
        Op::ScrollToY => rt.update(|_, tx| tx.scroll_to_y("right", 120.0)),
        Op::ScrollToTop => assert!(rt.scroll_to_top(), "right is scrolled down"),
    };

    let ops = [
        Op::Bottom,
        Op::BottomInstant,
        Op::ScrollTo,
        Op::ScrollToY,
        Op::ScrollToTop,
    ];

    for op in ops {
        // 1. Active `Keep` (`keep_on_screen` / `scroll_anchor`) stays on `left`, drops on `right`.
        let mut rt = Runtime::new(
            Dual { lead_h: 40.0, left_extra: 0.0, left_held: None, right_held: None },
            dual_view,
            (360.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.scroll_to_instant("left", 0.0, 200.0);
            tx.scroll_to_instant("right", 0.0, 200.0);
        });
        rt.frame(1.0 / 120.0);
        // Keep both subtrees animating so `finish_keeps` retains live keeps.
        rt.update(|s, _| s.lead_h = 80.0);
        rt.frame(1.0 / 120.0);
        let left_path = rt.tree.node(rt.core().scroll_viewport("left").unwrap()).path.to_string();
        let right_path = rt.tree.node(rt.core().scroll_viewport("right").unwrap()).path.to_string();
        rt.scroll.requests.step(Event::Arrive(Request::Capture(make_keep(&left_path))));
        rt.scroll.requests.step(Event::Arrive(Request::Capture(make_keep(&right_path))));

        // A missing target key must not clear either viewport's keep.
        rt.update(|_, tx| tx.scroll_to_bottom("missing-vp"));
        rt.frame(1.0 / 120.0);
        assert_eq!(rt.scroll.requests.keeps().count(), 2, "{op:?}: missing key dropped a keep");

        run_op(&mut rt, op);
        rt.frame(1.0 / 120.0);
        let kept: Vec<&str> = rt.scroll.requests.keeps().map(|k| k.viewport.as_str()).collect();
        assert_eq!(kept, vec![left_path.as_str()], "{op:?}: must keep only sibling viewport");

        // 2. Active `Reveal` (`scroll_center`) stays on `left`, drops on `right`.
        let mut rt = Runtime::new(
            Dual { lead_h: 40.0, left_extra: 0.0, left_held: None, right_held: None },
            dual_view,
            (360.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.scroll_center("left/r25");
            tx.scroll_center("right/r25");
        });
        for _ in 0..3 {
            rt.frame(1.0 / 120.0);
        }
        assert_eq!(rt.scroll.requests.reveals().count(), 2, "{op:?}: both reveals active");
        run_op(&mut rt, op);
        rt.frame(1.0 / 120.0);
        let revealed: Vec<&str> = rt.scroll.requests.reveals().map(|r| r.viewport.as_str()).collect();
        assert_eq!(revealed, vec![left_path.as_str()], "{op:?}: must preserve sibling reveal");

        // 3. Active `Tx::hold_key_at` stays on `left` and keeps compensating, drops on `right`.
        let mut rt = Runtime::new(
            Dual { lead_h: 40.0, left_extra: 0.0, left_held: None, right_held: None },
            dual_view,
            (360.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|_, tx| {
            tx.instant();
            tx.hold_key_at("left", "r10", 50.0);
            tx.hold_key_at("right", "r10", 80.0);
        });
        rt.frame(1.0 / 120.0);
        let left_before = vp_offset(&rt, "left");
        run_op(&mut rt, op);
        rt.frame(1.0 / 120.0);
        rt.update(|s, tx| {
            tx.instant();
            s.left_extra = 60.0;
        });
        rt.frame(1.0 / 120.0);
        assert!(
            (vp_offset(&rt, "left") - (left_before + 60.0)).abs() < 0.5,
            "{op:?}: left hold should compensate +60 pt (before={left_before}, after={})",
            vp_offset(&rt, "left")
        );
        rt.update(|_, tx| {
            tx.read_scroll_offset("left", |s: &mut Dual, p, _| s.left_held = p.map(|p| p.held));
            tx.read_scroll_offset("right", |s: &mut Dual, p, _| s.right_held = p.map(|p| p.held));
        });
        assert_eq!(rt.state.left_held, Some(true), "{op:?}: left must stay held");
        assert_eq!(rt.state.right_held, Some(false), "{op:?}: right hold must be cleared");
    }

    // 4. Same-transaction reveal + `scroll_to_bottom` cancels only the targeted viewport's reveal.
    let mut rt = Runtime::new(
        Dual { lead_h: 40.0, left_extra: 0.0, left_held: None, right_held: None },
        dual_view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let left_path = rt.tree.node(rt.core().scroll_viewport("left").unwrap()).path.to_string();
    rt.update(|_, tx| {
        tx.scroll_center("left/r25");
        tx.scroll_center("right/r25");
        tx.scroll_to_bottom("right");
    });
    rt.frame(1.0 / 120.0);
    let revealed: Vec<&str> = rt.scroll.requests.reveals().map(|r| r.viewport.as_str()).collect();
    assert_eq!(revealed, vec![left_path.as_str()]);
}
