use super::*;
use crate::el::{col, el};
use crate::{ScrollPos, ScrollSource};
use std::borrow::Cow;
use std::cell::RefCell;

// One state type for every test here: each type monomorphises a whole `Runtime<S>`.
struct State {
    items: Vec<(String, f32)>,
    stop: Option<(String, f32)>,
    stick_bottom: bool,
    top_banner: f32,
    vp_h: f32,
    growth: bool,
    nested_scroller_key: Option<String>,
    virtual_rows: Option<Vec<(String, f32)>>,
    virtual_estimate: f32,
    compound_child: Option<(usize, String)>,
    tail_gap: Vec<bool>,
    at_bottom: Vec<bool>,
    scroll_events: Rc<RefCell<Vec<ScrollPos>>>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            stop: None,
            stick_bottom: true,
            top_banner: 0.0,
            vp_h: 300.0,
            growth: false,
            nested_scroller_key: None,
            virtual_rows: None,
            virtual_estimate: 50.0,
            compound_child: None,
            tail_gap: Vec::new(),
            at_bottom: Vec::new(),
            scroll_events: Rc::new(RefCell::new(Vec::new())),
        }
    }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    let mut stack = col().key("stack").w_full();
    if s.growth {
        stack = stack.growth(GrowthSpec::default());
    }
    if let Some(ref vrows) = s.virtual_rows {
        let len = vrows.len();
        if !s.growth {
            stack = stack.growth(GrowthSpec::default()).instant_changes();
        }
        stack = stack.virtual_rows(
            len,
            s.virtual_estimate,
            |st: &State, i| Cow::Owned(st.virtual_rows.as_ref().unwrap()[i].0.clone()),
            |st: &State, i| {
                let h = st.virtual_rows.as_ref().unwrap()[i].1;
                let mut row = col().w_full().h(h);
                if let Some((ci, ref child_key)) = st.compound_child
                    && ci == i
                {
                    row = row.child(el().key(child_key.as_str()).w_full().h(16.0));
                }
                row
            },
        );
    } else {
        for (idx, (k, h)) in s.items.iter().enumerate() {
            let mut row = col().key(k.as_str()).w_full().h(*h);
            if let Some((ci, ref child_key)) = s.compound_child
                && ci == idx
            {
                row = row.child(el().key(child_key.as_str()).w_full().h(16.0));
            }
            stack = stack.child(row);
        }
        if let Some(ref inner_key) = s.nested_scroller_key {
            let inner = col()
                .key("nested-scroll")
                .w_full()
                .h(80.0)
                .scroll(ScrollSpec::default())
                .child(el().key(inner_key.as_str()).w_full().h(200.0));
            stack = stack.child(inner);
        }
    }

    let events = Rc::clone(&s.scroll_events);
    let spec = ScrollSpec { stick_bottom: s.stick_bottom };
    let mut sc = col()
        .key("scroll")
        .w_full()
        .h(s.vp_h)
        .scroll(spec)
        .on_at_bottom_if(|st: &mut State, at| {
            st.at_bottom.push(at);
            false
        })
        .on_scroll_tail_gap_if(0.0, |st: &mut State, far| {
            st.tail_gap.push(far);
            false
        })
        .on_scroll_offset(move |pos| events.borrow_mut().push(pos))
        .child(stack);
    if let Some((ref key, off)) = s.stop {
        sc = sc.stick_bottom_stop_at(key.as_str(), off);
    }

    let mut root = col().w_full().h_full();
    if s.top_banner > 0.0 {
        root = root.child(el().key("banner").w_full().h(s.top_banner));
    }
    root.child(sc)
}

fn make_rt(state: State) -> Runtime<State> {
    let win_h = state.top_banner + state.vp_h;
    let mut rt = Runtime::new(state, view, (200.0, win_h), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn scroll_offset_max(rt: &Runtime<State>) -> (f64, f64) {
    let i = rt.scroll_viewport("scroll").expect("scroll viewport");
    let id = rt.tree.nodes[i].id;
    let st = rt.scroll.scrolls.get(&id).expect("scroll state");
    (st.offset, st.max)
}

fn drawn_top(rt: &Runtime<State>, key: &str) -> Option<f32> {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .map(|e| e.rect[1])
}

#[test]
fn normal_stick_bottom_stays_pinned_while_guard_fits() {
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 100.0)],
        stop: Some(("reply".into(), 12.0)),
        ..Default::default()
    });
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert_eq!(scroll_offset_max(&rt), (200.0, 200.0));
    assert!((drawn_top(&rt, "reply").unwrap() - 200.0).abs() < 0.02);

    // Grow right up to exact boundary: reply top lands exactly at `top_offset = 12.0`.
    rt.state.items[1].1 = 288.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 388.0).abs() < 0.02);
    assert!((drawn_top(&rt, "reply").unwrap() - 12.0).abs() < 0.02);

    // Without a guard, normal stick_bottom keeps following past viewport height.
    rt.state.stop = None;
    rt.state.items[1].1 = 450.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 550.0).abs() < 0.02);
}

#[test]
fn growth_past_top_offset_detaches_on_exact_frame_before_paint() {
    let mut rt = make_rt(State {
        top_banner: 40.0,
        items: vec![("m0".into(), 400.0), ("reply".into(), 200.0)],
        stop: Some(("reply".into(), 16.0)),
        ..Default::default()
    });
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert_eq!(scroll_offset_max(&rt), (300.0, 300.0));
    assert!((drawn_top(&rt, "reply").unwrap() - 140.0).abs() < 0.02);

    // Single frame growth that would push `reply` above `viewport.top + 16.0` (40 + 16 = 56).
    rt.state.scroll_events.borrow_mut().clear();
    rt.state.items[1].1 = 420.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    let (off, max) = scroll_offset_max(&rt);
    assert!((off - 384.0).abs() < 0.02, "expected stop at 384.0, got {off}");
    assert!((max - 520.0).abs() < 0.02, "expected max 520.0, got {max}");
    assert!(
        (drawn_top(&rt, "reply").unwrap() - 56.0).abs() < 0.02,
        "must paint reply at viewport.top + top_offset with zero over-scrolled frame: {:?}",
        drawn_top(&rt, "reply")
    );
    let last_pos = *rt.state.scroll_events.borrow().last().expect("scroll pos reported");
    assert!((last_pos.offset[1] - 384.0).abs() < 0.02);
    assert_eq!(last_pos.source, ScrollSource::Programmatic);

    // Next frame delivers queued bottom observers cleanly.
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.at_bottom.last().copied(), Some(false));
    assert_eq!(rt.state.tail_gap.last().copied(), Some(true));

    // Subsequent streaming growth keeps the reader anchored at `reply`'s top.
    rt.state.items[1].1 = 600.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 384.0).abs() < 0.02);
    assert!((drawn_top(&rt, "reply").unwrap() - 56.0).abs() < 0.02);
}

#[test]
fn micro_overflow_stays_detached_and_first_item_clamps_to_zero() {
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 300.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 400.0).abs() < 0.02);

    // 0.25 pt overshoot (< 0.5 pt re-pin threshold) must still detach and stay detached.
    rt.state.items[1].1 = 300.25;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 400.0).abs() < 0.02);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));

    // Wheel-down at the bottom (`let_down`) re-arms stick_bottom and keeps it pinned.
    rt.wheel(100.0, 150.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    rt.state.items[1].1 = 420.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 520.0).abs() < 0.02);

    // Guarding the first item (`y = 0.0`) with positive `top_offset` does not detach while short,
    // and clamps to `offset = 0.0` once it overflows the viewport.
    let mut first = make_rt(State {
        items: vec![("only".into(), 200.0)],
        stop: Some(("only".into(), 12.0)),
        ..Default::default()
    });
    assert_eq!(first.scroll_pinned("scroll"), Some(true));
    assert_eq!(scroll_offset_max(&first), (0.0, 0.0));
    first.state.items[0].1 = 420.0;
    first.invalidate();
    first.frame(1.0 / 60.0);
    assert_eq!(first.scroll_pinned("scroll"), Some(false));
    assert_eq!(scroll_offset_max(&first), (0.0, 120.0));
    assert!(drawn_top(&first, "only").unwrap().abs() < 0.02);
}

#[test]
fn manual_rescroll_reattaches_one_shot_and_key_change_rearms() {
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply-1".into(), 200.0)],
        stop: Some(("reply-1".into(), 0.0)),
        ..Default::default()
    });
    rt.state.items[1].1 = 450.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 400.0).abs() < 0.02);

    // Manual wheel-down to bottom re-attaches stick_bottom.
    rt.wheel(100.0, 150.0, -300.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 550.0).abs() < 0.02);

    // Further growth on the SAME key stays pinned (one-shot per key).
    rt.state.items[1].1 = 650.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 750.0).abs() < 0.02);

    // Switching to a new key re-arms automatically.
    rt.state.items.push(("reply-2".into(), 100.0));
    rt.state.stop = Some(("reply-2".into(), 0.0));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.state.items[2].1 = 400.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 1050.0).abs() < 0.02);

    // Programmatic jump to bottom re-attaches and stays pinned on further growth.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 1150.0).abs() < 0.02);
    rt.state.items[2].1 = 500.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 1250.0).abs() < 0.02);

    // Clearing and re-applying the same key re-arms it.
    rt.state.stop = None;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    rt.state.items[2].1 = 150.0;
    rt.state.stop = Some(("reply-2".into(), 0.0));
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    rt.state.items[2].1 = 420.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 1050.0).abs() < 0.02);
}

#[test]
fn same_frame_manual_scroll_and_repin_while_tall_vs_short() {
    // 1. Same-frame wheel UP supersedes automatic stop.
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 200.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    rt.state.items[1].1 = 450.0;
    rt.invalidate();
    rt.wheel(100.0, 150.0, 120.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 180.0).abs() < 0.02);

    // 2. Same-frame explicit `scroll_to_y` supersedes automatic stop.
    let mut rt2 = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 200.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    rt2.update(|s, tx| {
        s.items[1].1 = 450.0;
        tx.scroll_to_y("scroll", 120.0);
    });
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt2).0 - 120.0).abs() < 0.02);

    // 3. Same-frame `scroll_to_bottom_instant` supersedes automatic stop and stays pinned.
    let mut rt3 = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 200.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    rt3.update(|s, tx| {
        s.items[1].1 = 450.0;
        tx.scroll_to_bottom_instant("scroll");
    });
    rt3.frame(1.0 / 60.0);
    assert_eq!(rt3.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt3).0 - 550.0).abs() < 0.02);

    // 4. Scrolled up while short -> grew tall -> wheel back to bottom disarms (never snaps back up).
    let mut rt4 = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 150.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    rt4.wheel(100.0, 150.0, 100.0);
    rt4.frame(1.0 / 60.0);
    assert_eq!(rt4.scroll_pinned("scroll"), Some(false));
    rt4.state.items[1].1 = 500.0;
    rt4.invalidate();
    rt4.frame(1.0 / 60.0);
    rt4.wheel(100.0, 150.0, -1000.0);
    rt4.frame(1.0 / 60.0);
    assert_eq!(rt4.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt4).0 - 600.0).abs() < 0.02);
    rt4.state.items[1].1 = 600.0;
    rt4.invalidate();
    rt4.frame(1.0 / 60.0);
    assert_eq!(rt4.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt4).0 - 700.0).abs() < 0.02);

    // 5. Scrolled up while short -> jump back to bottom while STILL short keeps guard armed.
    let mut rt5 = make_rt(State {
        items: vec![("m0".into(), 400.0), ("reply".into(), 150.0)],
        stop: Some(("reply".into(), 0.0)),
        ..Default::default()
    });
    rt5.wheel(100.0, 150.0, 100.0);
    rt5.frame(1.0 / 60.0);
    rt5.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    rt5.frame(1.0 / 60.0);
    assert_eq!(rt5.scroll_pinned("scroll"), Some(true));
    rt5.state.items[1].1 = 450.0;
    rt5.invalidate();
    rt5.frame(1.0 / 60.0);
    assert_eq!(rt5.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt5).0 - 400.0).abs() < 0.02);
}

#[test]
fn missing_empty_and_nested_scroller_keys_are_quiet_noops() {
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 400.0), ("m1".into(), 200.0)],
        stop: Some(("nonexistent".into(), 0.0)),
        nested_scroller_key: Some("inner-guard".into()),
        ..Default::default()
    });
    rt.state.items[1].1 = 500.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 680.0).abs() < 0.02);

    // Empty key is a no-op.
    rt.state.stop = Some((String::new(), 0.0));
    rt.state.items[1].1 = 600.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 780.0).abs() < 0.02);

    // Key inside a nested vertical scroll viewport must not trigger the outer viewport.
    rt.state.stop = Some(("inner-guard".into(), 0.0));
    rt.state.items[1].1 = 700.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 880.0).abs() < 0.02);
}

#[test]
fn user_message_header_guards_streaming_sibling_below() {
    let mut rt = make_rt(State {
        items: vec![
            ("old".into(), 400.0),
            ("user-turn".into(), 40.0),
            ("assistant-turn".into(), 100.0),
        ],
        stop: Some(("user-turn".into(), 0.0)),
        ..Default::default()
    });
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.state.items[2].1 = 350.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 400.0).abs() < 0.02);
    assert!(drawn_top(&rt, "user-turn").unwrap().abs() < 0.02);
}

#[test]
fn virtual_rows_detaches_on_tail_growth_and_large_batch_append() {
    // A. Mounted tail row grows past viewport height.
    let rows: Vec<(String, f32)> = (0..20).map(|i| (format!("r{i}"), 50.0)).collect();
    let mut rt = make_rt(State {
        virtual_rows: Some(rows),
        virtual_estimate: 50.0,
        stop: Some(("r19".into(), 10.0)),
        ..Default::default()
    });
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));
    assert!((scroll_offset_max(&rt).0 - 700.0).abs() < 0.02);

    rt.state.virtual_rows.as_mut().unwrap()[19].1 = 400.0;
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 940.0).abs() < 0.02);
    assert!((drawn_top(&rt, "r19").unwrap() - 10.0).abs() < 0.02);

    // B. Non-existent compound descendant on a mounted virtual row is a quiet no-op.
    let rows_b: Vec<(String, f32)> = (0..12).map(|i| (format!("r{i}"), 60.0)).collect();
    let mut rt_b = make_rt(State {
        virtual_rows: Some(rows_b),
        virtual_estimate: 60.0,
        stop: Some(("r11/missing".into(), 0.0)),
        ..Default::default()
    });
    rt_b.state.virtual_rows.as_mut().unwrap()[11].1 = 420.0;
    rt_b.invalidate();
    rt_b.frame(1.0 / 60.0);
    assert_eq!(rt_b.scroll_pinned("scroll"), Some(true));

    // C. Large single-frame append pushes `r9` above the bottom window: mounts & aligns same frame.
    let rows_c: Vec<(String, f32)> = (0..10).map(|i| (format!("r{i}"), 60.0)).collect();
    let mut rt_c = make_rt(State {
        virtual_rows: Some(rows_c),
        virtual_estimate: 50.0,
        stop: Some(("r9".into(), 8.0)),
        ..Default::default()
    });
    assert_eq!(rt_c.scroll_pinned("scroll"), Some(true));
    for i in 10..50 {
        rt_c.state.virtual_rows.as_mut().unwrap().push((format!("r{i}"), 60.0));
    }
    rt_c.invalidate();
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.scroll_pinned("scroll"), Some(false));
    let r9_top = drawn_top(&rt_c, "r9").expect("r9 must be mounted on the exact detach frame");
    assert!((r9_top - 8.0).abs() < 0.05, "expected r9 at top_offset 8.0, got {r9_top}");

    // Jumping back to bottom re-attaches cleanly and follows subsequent appends.
    rt_c.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.scroll_pinned("scroll"), Some(true));
    rt_c.state.virtual_rows.as_mut().unwrap().push(("r50".into(), 60.0));
    rt_c.invalidate();
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.scroll_pinned("scroll"), Some(true));
}

#[test]
fn growth_stack_detaches_when_presented_height_crosses_viewport() {
    let mut rt = make_rt(State {
        items: vec![("m0".into(), 350.0), ("reply".into(), 100.0)],
        stop: Some(("reply".into(), 0.0)),
        growth: true,
        ..Default::default()
    });
    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.scroll_pinned("scroll"), Some(true));

    rt.state.items[1].1 = 500.0;
    rt.invalidate();
    let mut saw_detached = false;
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        let top = drawn_top(&rt, "reply").expect("reply visible");
        assert!(top >= -0.05, "reply must never over-scroll above viewport top: {top}");
        if rt.scroll_pinned("scroll") == Some(false) {
            saw_detached = true;
            assert!(top.abs() < 0.05, "detached reply must sit at top edge: {top}");
        }
    }
    assert!(saw_detached, "growth past viewport height must detach stick_bottom");
    assert_eq!(rt.scroll_pinned("scroll"), Some(false));
    assert!((scroll_offset_max(&rt).0 - 350.0).abs() < 0.05);
}

#[test]
fn stop_state_reuses_rc_and_preserves_type_sizes_and_scroll_spec_copy() {
    let mut st = StopState::default();
    let k1: Rc<str> = Rc::from("reply-1");
    let k2: Rc<str> = Rc::from("reply-2");
    assert!(!st.disarmed_for("reply-1"));

    st.disarm(&k1);
    assert!(st.disarmed_for("reply-1"));
    assert!(Rc::ptr_eq(st.disarmed_key.as_ref().unwrap(), &k1));

    // Syncing same key keeps disarm; different key re-arms.
    st.sync_key("reply-1");
    assert!(st.disarmed_for("reply-1"));
    st.sync_key("reply-2");
    assert!(!st.disarmed_for("reply-1"));
    assert!(!st.disarmed_for("reply-2"));

    // Snapshot / restore round-trips without allocating.
    st.disarm(&k2);
    let snap = st.snapshot();
    st.clear();
    assert!(!st.disarmed_for("reply-2"));
    st.restore(snap);
    assert!(st.disarmed_for("reply-2"));

    // Guardrail invariants.
    const SPEC: ScrollSpec = ScrollSpec { stick_bottom: true };
    let copy: ScrollSpec = SPEC;
    assert!(copy.stick_bottom);
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144);
}
