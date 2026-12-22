use super::*;

#[test]
fn a_touch_pan_moves_the_axis_its_first_direction_picks() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let tiles = (0..10).fold(crate::row(), |r, i| r.child(crate::el().key(format!("tile{i}")).w(100.0).h(100.0)));
        let rows = (0..20).fold(crate::col().w_full().child(crate::col().key("strip").w_full().h(100.0).scroll_x().child(tiles)),
            |c, i| c.child(crate::el().key(format!("row{i}")).w_full().h(40.0)));
        crate::col().w_full().h_full().child(crate::col().key("page").w_full().h(300.0)
            .scroll(crate::ScrollSpec { stick_bottom: false }).child(rows))
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let id = |rt: &Runtime<()>, key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    let (page, strip) = (id(&rt, "page"), id(&rt, "strip"));

    let vertical = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(vertical, Some(page));
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, true, vertical), (Some(strip), true));
    rt.touch_scroll_move(strip, -50.0);
    assert_eq!((rt.scroll.scrolls[&strip].x.offset, rt.scroll.scrolls[&page].offset), (50.0, 0.0));
    rt.touch_scroll_end(Some(strip), 0.0);

    // A vertical pan over the strip passes through to the page.
    let vertical = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, false, vertical), (Some(page), false));
    rt.touch_scroll_move(page, -30.0);
    assert_eq!((rt.scroll.scrolls[&strip].x.offset, rt.scroll.scrolls[&page].offset), (50.0, 30.0));
    rt.touch_scroll_end(Some(page), 0.0);

    // A touch on the strip while it springs back past its left edge holds it there, until a
    // tap lets it go or a sideways pan carries on from where it was caught.
    let held = |rt: &Runtime<()>| rt.pointer.touch_scroll().map(|t| (t.id(), t.horizontal(), !t.coasting(), t.origin()));
    rt.scroll.scrolls.get_mut(&strip).unwrap().x.offset = -20.0;
    *rt.pointer.touch_scroll_mut() = Some(TouchScroll::Coasting { id: strip, horizontal: true, touch_origin: true, curve: StretchCurve::Touch });
    let vertical = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(held(&rt), Some((strip, true, true, Some(inv_rubber_band(-20.0, 700.0)))), "caught, not handed to the page");
    rt.touch_scroll_end(vertical, 0.0);
    assert_eq!(held(&rt), Some((strip, true, false, None)), "a tap lets it go back");
    let vertical = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, true, vertical), (Some(strip), true));
    rt.touch_scroll_move(strip, 10.0);
    assert!(rt.scroll.scrolls[&strip].x.offset < -20.0, "pulling further outward continues without backward snap: {}", rt.scroll.scrolls[&strip].x.offset);
    rt.touch_scroll_end(Some(strip), 0.0);

    // Caught there, a vertical pan lets the strip go and moves the page.
    rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, false, vertical), (Some(page), false));
    assert_eq!(held(&rt).map(|h| (h.0, h.1, h.2)), Some((page, false, true)));
}

#[test]
fn edge_return_is_frame_rate_independent() {
    let one = rebound(-50.0, -400.0, 0.0, 0.5);
    let mut many = (-50.0, -400.0);
    for _ in 0..60 { many = rebound(many.0, many.1, 0.0, 0.5 / 60.0); }
    assert!((one.0 - many.0).abs() < 0.001);
    assert!((one.1 - many.1).abs() < 0.01);
    assert!(one.0 < 0.0 && one.0 > -1.0);
}

fn run(state: &mut Option<TouchScroll>, event: TouchEvent) -> Vec<TouchEffect> {
    step(state, event).into_iter().collect()
}

#[test]
fn a_down_holds_the_viewport_under_it_and_stops_its_motion() {
    let (page, strip) = (NodeId(1), NodeId(2));
    let mut state = None;
    let effects = run(&mut state, TouchEvent::Down { across: Some((strip, 5.0)), vertical: Some((page, 7.0)) });
    assert_eq!(state, Some(TouchScroll::Held { id: page, origin: 7.0, horizontal: false, curve: StretchCurve::Touch }));
    assert_eq!(effects, vec![TouchEffect::StopAcross(strip), TouchEffect::Halt(page)]);

    // A horizontal viewport still settling is caught where the finger lands on it.
    let mut state = Some(TouchScroll::Coasting { id: strip, horizontal: true, touch_origin: true, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Down { across: Some((strip, -20.0)), vertical: Some((page, 7.0)) });
    assert_eq!(state, Some(TouchScroll::Held { id: strip, origin: -20.0, horizontal: true, curve: StretchCurve::Touch }), "caught, not handed to the page");

    // A touch outside every viewport leaves the settling one alone.
    let mut state = Some(TouchScroll::Coasting { id: strip, horizontal: false, touch_origin: true, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Down { across: None, vertical: None });
    assert_eq!(state, Some(TouchScroll::Coasting { id: strip, horizontal: false, touch_origin: true, curve: StretchCurve::Touch }));
}

#[test]
fn a_pan_turns_a_held_viewport_into_a_drag_with_the_offset_it_was_caught_at() {
    let (page, strip) = (NodeId(1), NodeId(2));
    let mut state = Some(TouchScroll::Held { id: page, origin: 7.0, horizontal: false, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Pan { horizontal: false, across: None, vertical: Some((page, 9.0)) });
    assert_eq!(state, Some(TouchScroll::Dragging { id: page, origin: 7.0, horizontal: false, curve: StretchCurve::Touch }), "keeps the offset the finger went down at");

    // A horizontal pan takes the horizontal viewport under the finger, from its offset now.
    let mut state = Some(TouchScroll::Held { id: page, origin: 7.0, horizontal: false, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Pan { horizontal: true, across: Some((strip, 4.0)), vertical: Some((page, 9.0)) });
    assert_eq!(state, Some(TouchScroll::Dragging { id: strip, origin: 4.0, horizontal: true, curve: StretchCurve::Touch }));

    // A finger down on a horizontal viewport with no vertical one still pans it.
    let mut state = None;
    run(&mut state, TouchEvent::Pan { horizontal: true, across: Some((strip, 4.0)), vertical: None });
    assert_eq!(state, Some(TouchScroll::Dragging { id: strip, origin: 4.0, horizontal: true, curve: StretchCurve::Touch }));

    // A vertical pan lets a caught horizontal viewport go to the vertical one.
    let mut state = Some(TouchScroll::Held { id: strip, origin: -20.0, horizontal: true, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Pan { horizontal: false, across: Some((strip, -20.0)), vertical: Some((page, 9.0)) });
    assert_eq!(state, Some(TouchScroll::Dragging { id: page, origin: 9.0, horizontal: false, curve: StretchCurve::Touch }));
    // With no vertical viewport under it, the horizontal one is left settling.
    let mut state = Some(TouchScroll::Held { id: strip, origin: -20.0, horizontal: true, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Pan { horizontal: false, across: None, vertical: None });
    assert_eq!(state, Some(TouchScroll::Coasting { id: strip, horizontal: true, touch_origin: true, curve: StretchCurve::Touch }));
}

#[test]
fn a_lift_starts_the_coast_and_flings_only_the_viewport_it_held() {
    let (page, strip) = (NodeId(1), NodeId(2));
    let mut state = Some(TouchScroll::Dragging { id: page, origin: 0.0, horizontal: false, curve: StretchCurve::Touch });
    let effects = run(&mut state, TouchEvent::Up { id: Some(page), velocity: -1200.0, touch_origin: true });
    assert_eq!(state, Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch }));
    assert_eq!(effects, vec![TouchEffect::Fling { id: page, horizontal: false, velocity: -1200.0, touch_origin: true }]);

    // A lift from another viewport still lets this one go, without a fling.
    let mut state = Some(TouchScroll::Dragging { id: page, origin: 0.0, horizontal: false, curve: StretchCurve::Touch });
    assert_eq!(run(&mut state, TouchEvent::Up { id: Some(strip), velocity: 0.0, touch_origin: true }), vec![]);
    assert_eq!(state, Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch }));
}

#[test]
fn a_move_and_a_frame_tick_go_through_step() {
    let page = NodeId(1);
    let mut state = Some(TouchScroll::Dragging { id: page, origin: 5.0, horizontal: false, curve: StretchCurve::Touch });
    assert_eq!(
        run(&mut state, TouchEvent::Move { id: page, d: -30.0 }),
        vec![TouchEffect::Pan { id: page, origin: 5.0, horizontal: false, d: -30.0 }]
    );
    assert_eq!(
        run(&mut state, TouchEvent::Tick { id: page, horizontal: false, overflow: 40.0, dt: 1.0 / 60.0 }),
        vec![TouchEffect::Hold { id: page, horizontal: false, overflow: 40.0 }],
        "a held viewport only has its bounds set"
    );
    let mut state = Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch });
    assert_eq!(
        run(&mut state, TouchEvent::Tick { id: page, horizontal: false, overflow: 40.0, dt: 1.0 / 60.0 }),
        vec![TouchEffect::Coast { id: page, horizontal: false, overflow: 40.0, dt: 1.0 / 60.0, touch_origin: true }],
        "a coasting one is stepped"
    );

    // A move of a viewport the finger no longer drags, or a tick for another axis, asks for nothing.
    let mut state = Some(TouchScroll::Held { id: page, origin: 5.0, horizontal: false, curve: StretchCurve::Touch });
    assert_eq!(run(&mut state, TouchEvent::Move { id: page, d: -30.0 }), vec![]);
    assert_eq!(run(&mut state, TouchEvent::Tick { id: page, horizontal: true, overflow: 40.0, dt: 0.1 }), vec![]);
}

#[test]
fn a_coast_reaches_rest_and_nothing_else_is_cleared() {
    let page = NodeId(1);
    let mut state = Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Settled { moving: true });
    assert_eq!(state, Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch }), "still moving");
    run(&mut state, TouchEvent::Settled { moving: false });
    assert_eq!(state, None, "came to rest");

    let mut state = Some(TouchScroll::Dragging { id: page, origin: 0.0, horizontal: false, curve: StretchCurve::Touch });
    run(&mut state, TouchEvent::Settled { moving: false });
    assert_eq!(state, Some(TouchScroll::Dragging { id: page, origin: 0.0, horizontal: false, curve: StretchCurve::Touch }), "a drag never settles itself");
}

#[test]
fn streaming_commits_during_negative_touch_overscroll_do_not_snap_back_to_zero() {
    use std::borrow::Cow;
    use crate::TouchPhase;

    struct State {
        rows: Vec<(String, f32)>,
        tick: usize,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let len = s.rows.len();
        crate::col().w_full().h_full().child(
            crate::col()
                .key("list")
                .w_full()
                .h(300.0)
                .scroll(crate::ScrollSpec { stick_bottom: true })
                .child(
                    crate::col().key("items").w_full().growth(crate::GrowthSpec::default()).virtual_rows(
                        len,
                        40.0,
                        |s: &State, i| Cow::Borrowed(s.rows[i].0.as_str()),
                        |s: &State, i| {
                            let h = s.rows[i].1;
                            let suffix = if i + 1 == s.rows.len() { s.tick } else { 0 };
                            crate::el()
                                .w_full()
                                .h(h)
                                .child(crate::text(format!("row-{i}-{suffix}")))
                        },
                    ),
                ),
        )
    }

    let init = State {
        rows: (0..20).map(|i| (format!("r{i}"), 40.0)).collect(),
        tick: 0,
    };
    let mut rt = Runtime::new(init, view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // Scroll to the top of the stick_bottom virtual list.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 0.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.scroll.scrolls[&list].offset, 0.0);

    // Pull past the top edge into negative rubber-band overscroll and hold finger there.
    rt.touch(1, TouchPhase::Started, 150.0, 80.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 140.0, 0.016);
    rt.touch(1, TouchPhase::Moved, 150.0, 200.0, 0.032);
    rt.frame(1.0 / 60.0);
    let pulled = rt.scroll.scrolls[&list].offset;
    assert!(pulled < -30.0, "expected negative rubber-band overscroll, got {pulled}");

    // Streaming updates arrive (content at the bottom updates and appends) while the finger is held.
    for step_i in 1..=5 {
        rt.update(|s, _| {
            s.tick = step_i;
            if step_i % 2 == 0 {
                let n = s.rows.len();
                s.rows.push((format!("r{n}"), 40.0));
            }
        });
        assert!(
            (rt.scroll.scrolls[&list].offset - pulled).abs() < 1e-6,
            "streaming commit {step_i} must not snap negative overscroll to 0: got {} vs {pulled}",
            rt.scroll.scrolls[&list].offset
        );
        rt.frame(1.0 / 60.0);
        assert!(
            (rt.scroll.scrolls[&list].offset - pulled).abs() < 1e-6,
            "frame after streaming commit {step_i} must keep pulled offset: got {} vs {pulled}",
            rt.scroll.scrolls[&list].offset
        );
        // Another touch move at the same finger position must not jump or flicker either.
        rt.touch(1, TouchPhase::Moved, 150.0, 200.0, 0.032 + step_i as f64 * 0.016);
        assert!(
            (rt.scroll.scrolls[&list].offset - pulled).abs() < 1e-6,
            "holding finger must stay steady without flickering: got {} vs {pulled}",
            rt.scroll.scrolls[&list].offset
        );
    }

    // Releasing the finger starts edge return; a streaming commit mid-rebound must not snap to 0.
    rt.touch(1, TouchPhase::Ended, 150.0, 200.0, 0.30);
    rt.frame(1.0 / 60.0);
    let rebounding = rt.scroll.scrolls[&list].offset;
    assert!(rebounding < -10.0, "still rebounding from negative overscroll: {rebounding}");
    rt.update(|s, _| s.tick += 1);
    assert!(
        (rt.scroll.scrolls[&list].offset - rebounding).abs() < 1e-6,
        "streaming commit mid-rebound must not snap to 0: got {} vs {rebounding}",
        rt.scroll.scrolls[&list].offset
    );
}

#[test]
fn anchor_shift_during_active_touch_overscroll_keeps_origin_and_rubber_band_aligned() {
    use std::borrow::Cow;
    use crate::TouchPhase;

    struct State {
        rows: Vec<(String, f32)>,
        version: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let len = s.rows.len();
        crate::col().w_full().h_full().child(
            crate::col()
                .key("list")
                .w_full()
                .h(300.0)
                .scroll(crate::ScrollSpec { stick_bottom: false })
                .child(
                    crate::col()
                        .key("items")
                        .w_full()
                        .growth(crate::GrowthSpec::default())
                        .virtual_rows_version(s.version)
                        .virtual_rows(
                            len,
                            40.0,
                            |s: &State, i| Cow::Borrowed(s.rows[i].0.as_str()),
                            |s: &State, i| crate::el().w_full().h(s.rows[i].1),
                        ),
                ),
        )
    }

    let init = State {
        rows: (0..20).map(|i| (format!("r{i}"), 40.0)).collect(),
        version: 0,
    };
    let mut rt = Runtime::new(init, view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let list = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("list")).unwrap().id;

    // 1. Top overscroll with a row prepended above (delta = +40.0): stays smoothly negative
    //    (does not snap to 0.0) and matches the subsequent TouchPhase::Moved at the same spot.
    rt.touch(1, TouchPhase::Started, 150.0, 80.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.016); // toward = -140.0
    rt.frame(1.0 / 60.0);
    let pulled_top = rt.scroll.scrolls[&list].offset;
    assert!(pulled_top < -50.0, "pulled into top overscroll: {pulled_top}");

    rt.update(|s, tx| {
        s.rows.insert(0, ("prepended_top".to_owned(), 40.0));
        s.version += 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let after_prepend_top = rt.scroll.scrolls[&list].offset;
    assert!(
        after_prepend_top < -20.0,
        "prepending 40 pt while pulled 140 pt past top must remain in negative overscroll, got {after_prepend_top}"
    );
    rt.touch(1, TouchPhase::Moved, 150.0, 220.0, 0.032);
    assert!(
        (rt.scroll.scrolls[&list].offset - after_prepend_top).abs() < 1e-3,
        "subsequent touch move at same y must not fight commit: commit={after_prepend_top}, pan={}",
        rt.scroll.scrolls[&list].offset
    );
    rt.touch(1, TouchPhase::Ended, 150.0, 220.0, 0.30);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }

    // 2. Bottom overscroll with a row prepended above (delta = +40.0): offset shifts with max
    //    and matches subsequent TouchPhase::Moved at the same spot.
    let max_before = rt.scroll.scrolls[&list].max;
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, max_before as f32));
    rt.frame(1.0 / 60.0);
    assert!((rt.scroll.scrolls[&list].offset - max_before).abs() < 1e-3);

    rt.touch(2, TouchPhase::Started, 150.0, 250.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 150.0, 130.0, 1.016); // toward = +120.0 past bottom
    rt.frame(1.0 / 60.0);
    let pulled_bottom = rt.scroll.scrolls[&list].offset;
    assert!(pulled_bottom > max_before + 30.0, "pulled into bottom overscroll: {pulled_bottom} vs max {max_before}");

    rt.update(|s, tx| {
        s.rows.insert(0, ("prepended_bottom".to_owned(), 40.0));
        s.version += 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let max_after = rt.scroll.scrolls[&list].max;
    let after_prepend_bottom = rt.scroll.scrolls[&list].offset;
    assert!((max_after - (max_before + 40.0)).abs() < 1e-3);
    assert!(
        (after_prepend_bottom - (pulled_bottom + 40.0)).abs() < 1e-3,
        "bottom overscroll must carry +40 pt anchor shift: expected {}, got {after_prepend_bottom}",
        pulled_bottom + 40.0
    );
    rt.touch(2, TouchPhase::Moved, 150.0, 130.0, 1.032);
    assert!(
        (rt.scroll.scrolls[&list].offset - after_prepend_bottom).abs() < 1e-3,
        "subsequent touch move at same y must not fight bottom overscroll shift: commit={after_prepend_bottom}, pan={}",
        rt.scroll.scrolls[&list].offset
    );
    rt.touch(2, TouchPhase::Ended, 150.0, 130.0, 1.30);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }

    // 3. In-bounds drag with a row prepended above (delta = +40.0): origin shifts with offset
    //    so holding finger steady does not snap back by 40 pt.
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 200.0));
    rt.frame(1.0 / 60.0);
    rt.touch(3, TouchPhase::Started, 150.0, 200.0, 2.0);
    rt.touch(3, TouchPhase::Moved, 150.0, 160.0, 2.016); // offset = 240.0
    rt.frame(1.0 / 60.0);
    assert!((rt.scroll.scrolls[&list].offset - 240.0).abs() < 1e-3);

    rt.update(|s, tx| {
        s.rows.insert(0, ("prepended_mid".to_owned(), 40.0));
        s.version += 1;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    assert!((rt.scroll.scrolls[&list].offset - 280.0).abs() < 1e-3);
    rt.touch(3, TouchPhase::Moved, 150.0, 160.0, 2.032);
    assert!(
        (rt.scroll.scrolls[&list].offset - 280.0).abs() < 1e-3,
        "in-bounds touch move after prepend must keep 280.0 instead of snapping back to 240.0, got {}",
        rt.scroll.scrolls[&list].offset
    );
}

#[test]
fn anchor_shift_event_updates_matching_held_or_dragging_origin_only() {
    let (page, strip) = (NodeId(1), NodeId(2));

    let mut held = Some(TouchScroll::Held { id: page, origin: 10.0, horizontal: false, curve: StretchCurve::Touch });
    assert_eq!(run(&mut held, TouchEvent::AnchorShift { id: page, horizontal: false, delta: 25.0 }), vec![]);
    assert_eq!(held, Some(TouchScroll::Held { id: page, origin: 35.0, horizontal: false, curve: StretchCurve::Touch }));
    assert_eq!(TouchScroll::hold_for(held, page, false), TouchHold::Active(StretchCurve::Touch));
    assert_eq!(TouchScroll::hold_for(held, page, true), TouchHold::None);

    let mut dragging = Some(TouchScroll::Dragging { id: strip, origin: -12.0, horizontal: true, curve: StretchCurve::Touch });
    run(&mut dragging, TouchEvent::AnchorShift { id: strip, horizontal: false, delta: 50.0 });
    assert_eq!(dragging, Some(TouchScroll::Dragging { id: strip, origin: -12.0, horizontal: true, curve: StretchCurve::Touch }), "other axis untouched");
    run(&mut dragging, TouchEvent::AnchorShift { id: page, horizontal: true, delta: 50.0 });
    assert_eq!(dragging, Some(TouchScroll::Dragging { id: strip, origin: -12.0, horizontal: true, curve: StretchCurve::Touch }), "other viewport untouched");
    run(&mut dragging, TouchEvent::AnchorShift { id: strip, horizontal: true, delta: 40.0 });
    assert_eq!(dragging, Some(TouchScroll::Dragging { id: strip, origin: 28.0, horizontal: true, curve: StretchCurve::Touch }));

    let mut coasting = Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch });
    assert_eq!(TouchScroll::hold_for(coasting, page, false), TouchHold::Coasting);
    run(&mut coasting, TouchEvent::AnchorShift { id: page, horizontal: false, delta: 40.0 });
    assert_eq!(coasting, Some(TouchScroll::Coasting { id: page, horizontal: false, touch_origin: true, curve: StretchCurve::Touch }));
}

#[test]
fn horizontal_anchor_shift_during_touch_drag_preserves_overscroll_and_origin() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let tiles = (0..10).fold(crate::row(), |r, i| r.child(crate::el().key(format!("t{i}")).w(100.0).h(100.0)));
            crate::col().w_full().h_full().child(crate::col().key("strip").w(300.0).h(100.0).scroll_x().child(tiles))
        },
        (300.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);
    let strip = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("strip")).unwrap().id;

    // Pull past the left edge into negative horizontal overscroll.
    let v = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, true, v), (Some(strip), true));
    rt.touch_scroll_move(strip, 120.0); // toward = -120.0
    let pulled = rt.scroll.scrolls[&strip].x.offset;
    assert!(pulled < -40.0, "expected negative horizontal overscroll, got {pulled}");

    // Zero-delta shift is a no-op; positive delta keeps rubber-band aligned with TouchEffect::Pan.
    scroll_offset::shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), strip, true, 0.0, crate::OverscrollBehavior::Auto);
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, pulled);

    scroll_offset::shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), strip, true, 40.0, crate::OverscrollBehavior::Auto);
    let shifted = rt.scroll.scrolls[&strip].x.offset;
    assert!(shifted < -20.0, "remains in negative horizontal overscroll: {shifted}");
    rt.touch_scroll_move(strip, 120.0);
    assert!(
        (rt.scroll.scrolls[&strip].x.offset - shifted).abs() < 1e-6,
        "subsequent horizontal pan at same travel must match: shifted={shifted}, pan={}",
        rt.scroll.scrolls[&strip].x.offset
    );

    // Right overscroll also shifts consistently with max and origin.
    rt.touch_scroll_end(Some(strip), 0.0);
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    let max_x = rt.scroll.scrolls[&strip].x.max;
    rt.scroll.scrolls.get_mut(&strip).unwrap().x.offset = max_x;
    let v = rt.touch_scroll_start(150.0, 50.0);
    assert_eq!(rt.touch_scroll_pan(150.0, 50.0, true, v), (Some(strip), true));
    rt.touch_scroll_move(strip, -120.0); // toward = +120.0 past right edge
    let pulled_right = rt.scroll.scrolls[&strip].x.offset;
    assert!(pulled_right > max_x + 30.0);

    scroll_offset::shift_scroll_anchor(&mut rt.scroll.scrolls, rt.pointer.touch_scroll_mut(), strip, true, 40.0, crate::OverscrollBehavior::Auto);
    let shifted_right = rt.scroll.scrolls[&strip].x.offset;
    assert!((shifted_right - (pulled_right + 40.0)).abs() < 1e-6);
    rt.touch_scroll_move(strip, -120.0);
    assert!((rt.scroll.scrolls[&strip].x.offset - shifted_right).abs() < 1e-6);
}

#[test]
fn touch_fling_velocity_filters_single_sample_jitter_and_axis_switch() {
    use crate::TouchPhase;

    fn list_view(_: &(), _: &mut Cx<()>) -> El {
        let strip = (0..30).fold(crate::row(), |r, i| r.child(crate::el().key(format!("c{i}")).w(120.0).h(80.0)));
        crate::col().w_full().h_full().child(
            crate::col()
                .key("list")
                .w(300.0)
                .h(300.0)
                .scroll(crate::ScrollSpec { stick_bottom: false })
                .child(crate::col().key("strip").w_full().h(80.0).scroll_x().child(strip))
                .child(crate::el().w_full().h(6000.0)),
        )
    }

    let id = |rt: &Runtime<()>, key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;

    // 1. Steady 500 pt/s swipe + a 0.5 ms 4 pt lift-off jitter spike (8000 pt/s single-sample)
    //    must coast at ~500-700 pt/s, not launch at 8000 pt/s.
    let mut rt = Runtime::new((), list_view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let list = id(&rt, "list");
    rt.touch(1, TouchPhase::Started, 150.0, 260.0, 0.0);
    for i in 1..=4 {
        rt.touch(1, TouchPhase::Moved, 150.0, 260.0 - 8.0 * i as f32, i as f64 * 0.016);
    }
    // 0.5 ms lift-off spike of 4 pt -> single-sample rate would be 8000 pt/s.
    rt.touch(1, TouchPhase::Moved, 150.0, 224.0, 0.0645);
    rt.touch(1, TouchPhase::Ended, 150.0, 224.0, 0.068);
    let coast_v = rt.scroll.scrolls[&list].coast();
    assert!(
        coast_v > 400.0 && coast_v < 900.0,
        "rolling window must smooth out sub-ms lift-off spike (expected ~500-700 pt/s, got {coast_v})"
    );

    // 2. Fast vertical swipe followed by a final 0-dy X-only jitter event right before lift
    //    must preserve fling momentum instead of dropping to 0 pt/s.
    let mut rt2 = Runtime::new((), list_view, (300.0, 300.0), Env::default());
    rt2.frame(0.0);
    let list2 = id(&rt2, "list");
    rt2.touch(2, TouchPhase::Started, 150.0, 260.0, 0.0);
    for i in 1..=3 {
        rt2.touch(2, TouchPhase::Moved, 150.0, 260.0 - 24.0 * i as f32, i as f64 * 0.016);
    }
    rt2.touch(2, TouchPhase::Moved, 151.0, 188.0, 0.053); // 0 dy, small x jitter
    rt2.touch(2, TouchPhase::Ended, 151.0, 188.0, 0.058);
    let coast_v2 = rt2.scroll.scrolls[&list2].coast();
    assert!(
        coast_v2 > 1000.0,
        "zero-dy jitter before lift must not kill vertical fling (got {coast_v2})"
    );

    // 3. Pre-slop vertical movement followed by a horizontal pan must not mix dy into horizontal velocity.
    let mut rt3 = Runtime::new((), list_view, (300.0, 300.0), Env::default());
    rt3.frame(0.0);
    let strip3 = id(&rt3, "strip");
    rt3.touch(3, TouchPhase::Started, 200.0, 40.0, 0.0);
    rt3.touch(3, TouchPhase::Moved, 198.0, 46.0, 0.010); // pre-slop: dx=-2, dy=+6
    rt3.touch(3, TouchPhase::Moved, 184.0, 46.0, 0.020); // crosses slop horizontally: dx=-16 (delta dx=-14)
    rt3.touch(3, TouchPhase::Ended, 184.0, 46.0, 0.025);
    let coast_x = rt3.scroll.scrolls[&strip3].x.coast();
    // Exact horizontal delta was -14 over 0.010s -> coast speed +1400 pt/s (not (-16 - 6)/0.01 = +2200).
    assert!(
        (coast_x - 1400.0).abs() < 50.0,
        "horizontal pan velocity must use dx history only (~1400 pt/s), got {coast_x}"
    );
}

#[test]
fn touch_append_rebases_pan_origin_from_bottom_overscroll() {
    use crate::{GrowthSpec, ScrollSpec, TouchPhase, col, el};

    const ROW_HEIGHT: f32 = 40.0;
    const FRAME: f64 = 1.0 / 120.0;

    fn row_top(rt: &Runtime<usize>, key: &str) -> f32 {
        rt.elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key) && !element.exiting)
            .map_or(f32::INFINITY, |element| element.rect[1])
    }

    fn view(rows: &usize, _: &mut Cx<usize>) -> El {
        col()
            .key("scroll")
            .size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().growth(GrowthSpec::default()).virtual_rows(
                *rows,
                ROW_HEIGHT,
                |_: &usize, index| format!("row-{index}").into(),
                |_: &usize, _| el().w_full().h(ROW_HEIGHT),
            ))
    }

    let mut rt = Runtime::new(20, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_touch_controls(true);
    rt.frame(0.0);
    let scroll_id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("scroll")).unwrap().id;

    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 15.0 * ROW_HEIGHT));
    rt.frame(FRAME);
    let baseline = row_top(&rt, "row-17");

    rt.touch(1, TouchPhase::Started, 150.0, 130.0, 1.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 100.0, 1.02);
    rt.frame(FRAME);
    let before = row_top(&rt, "row-17");
    let offset_before = rt.scroll.scrolls[&scroll_id].offset;
    assert!((baseline - 20.0..baseline - 10.0).contains(&before), "finger rubber-banded at the bottom: {before} vs {baseline}");

    // Append a new page below while finger stays held in bottom overscroll.
    rt.update(|rows, _| *rows += 10);
    rt.frame(0.0);
    assert!(
        (row_top(&rt, "row-17") - before).abs() <= 1.0,
        "append frame must hold anchor: expected {before}, got {}",
        row_top(&rt, "row-17")
    );

    // Next 2 pt move shifts content by 2 pt (no ~16 pt jump from uncompressed overscroll).
    rt.touch(1, TouchPhase::Moved, 150.0, 98.0, 1.04);
    rt.frame(FRAME);
    let after = row_top(&rt, "row-17");
    assert!((after - (before - 2.0)).abs() <= 0.1, "next touch move: expected {}, got {after}", before - 2.0);
    assert!((rt.scroll.scrolls[&scroll_id].offset - (offset_before + 2.0)).abs() < 1e-3);

    // Releasing after holding must stay in bounds rather than springing back to stale old_max (600).
    let settled_target = rt.scroll.scrolls[&scroll_id].offset;
    rt.touch(1, TouchPhase::Ended, 150.0, 98.0, 1.30);
    for _ in 0..60 { rt.frame(FRAME); }
    assert!(
        (rt.scroll.scrolls[&scroll_id].offset - settled_target).abs() < 1e-3,
        "release after append must not rebound to stale old_max: expected {settled_target}, got {}",
        rt.scroll.scrolls[&scroll_id].offset
    );
}

#[test]
fn touch_hold_bounds_changes_rebase_partial_grow_shrink_trim_horizontal_and_reduced_motion() {
    use crate::{GrowthSpec, ScrollSpec, TouchPhase, col, el, row};
    use std::borrow::Cow;

    const FRAME: f64 = 1.0 / 60.0;
    let id_of = |tree: &crate::runtime::types::TreeState, key: &str| tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).unwrap().id;

    // 1. Partial growth (still in bottom overscroll) + shrink from in-bounds and overscroll.
    fn box_view(h: &f32, _: &mut Cx<f32>) -> El {
        col().key("list").size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(el().w_full().h(*h))
    }
    let mut rt = Runtime::new(800.0f32, box_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let list = id_of(&rt.tree, "list");
    rt.update(|_, tx| tx.scroll_to_instant("list", 0.0, 600.0));
    rt.frame(FRAME);

    rt.touch(1, TouchPhase::Started, 150.0, 130.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 100.0, 0.02); // toward = +30 -> offset ~ 615.64
    rt.frame(FRAME);
    let pulled = rt.scroll.scrolls[&list].offset;
    assert!(pulled > 612.0 && pulled < 618.0, "pulled={pulled}");

    // Partial grow: new_max = 610 (< pulled, still in bottom overscroll).
    rt.update(|h, _| *h = 810.0);
    rt.frame(0.0);
    assert!((rt.scroll.scrolls[&list].offset - pulled).abs() < 1e-6);
    rt.touch(1, TouchPhase::Moved, 150.0, 100.0, 0.04);
    assert!((rt.scroll.scrolls[&list].offset - pulled).abs() < 1e-4, "same y must not jump on partial grow");
    rt.touch(1, TouchPhase::Moved, 150.0, 98.0, 0.06);
    let expected_partial = rubber_band(inv_rubber_band(pulled, 610.0) + 2.0, 610.0);
    assert!((rt.scroll.scrolls[&list].offset - expected_partial).abs() < 1e-4);

    // Shrink while already in bottom overscroll: new_max = 580.
    let before_shrink = rt.scroll.scrolls[&list].offset;
    rt.update(|h, _| *h = 780.0);
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Moved, 150.0, 98.0, 0.08);
    assert!((rt.scroll.scrolls[&list].offset - before_shrink).abs() < 1e-4, "same y must not jump on overscroll shrink");
    rt.touch(1, TouchPhase::Moved, 150.0, 100.0, 0.10);
    let expected_shrink = rubber_band(inv_rubber_band(before_shrink, 580.0) - 2.0, 580.0);
    assert!((rt.scroll.scrolls[&list].offset - expected_shrink).abs() < 1e-4);
    // Release rebounds to new_max (580), not stale 600.
    rt.touch(1, TouchPhase::Ended, 150.0, 100.0, 0.40);
    for _ in 0..90 { rt.frame(FRAME); }
    assert!((rt.scroll.scrolls[&list].offset - 580.0).abs() < 0.2);

    // Shrink below a finger that was previously strictly in-bounds (500 -> new_max 450).
    rt.update(|h, tx| { *h = 800.0; tx.scroll_to_instant("list", 0.0, 470.0); });
    rt.frame(FRAME);
    rt.touch(2, TouchPhase::Started, 150.0, 130.0, 1.0);
    rt.touch(2, TouchPhase::Moved, 150.0, 100.0, 1.02); // offset = 500
    rt.frame(FRAME);
    rt.update(|h, _| *h = 650.0); // new_max = 450
    rt.frame(0.0);
    rt.touch(2, TouchPhase::Moved, 150.0, 100.0, 1.04);
    assert!((rt.scroll.scrolls[&list].offset - 500.0).abs() < 1e-4, "same y must not jump when max shrinks below held offset");
    rt.touch(2, TouchPhase::Moved, 150.0, 102.0, 1.06);
    let expected_in_shrink = rubber_band(inv_rubber_band(500.0, 450.0) - 2.0, 450.0);
    assert!((rt.scroll.scrolls[&list].offset - expected_in_shrink).abs() < 1e-4);
    rt.touch(2, TouchPhase::Ended, 150.0, 102.0, 1.40);
    for _ in 0..90 { rt.frame(FRAME); }
    assert!((rt.scroll.scrolls[&list].offset - 450.0).abs() < 0.2);

    // 2. Append below + trim front in the same commit on virtual_rows.
    struct Window { start: usize, len: usize, version: u64 }
    fn win_view(w: &Window, _: &mut Cx<Window>) -> El {
        col().key("win").size(300.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().growth(GrowthSpec::default()).virtual_rows_version(w.version).virtual_rows(
                w.len,
                40.0,
                |w: &Window, i| Cow::Owned(format!("row-{}", w.start + i)),
                |_: &Window, _| el().w_full().h(40.0),
            ))
    }
    let mut rt_w = Runtime::new(Window { start: 0, len: 20, version: 0 }, win_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_w.set_touch_controls(true);
    rt_w.frame(0.0);
    rt_w.update(|_, tx| tx.scroll_to_instant("win", 0.0, 600.0));
    rt_w.frame(FRAME);
    rt_w.touch(1, TouchPhase::Started, 150.0, 130.0, 0.0);
    rt_w.touch(1, TouchPhase::Moved, 150.0, 100.0, 0.02);
    rt_w.frame(FRAME);
    let top_of = |r: &Runtime<Window>, k: &str| {
        r.elements().into_iter().find(|e| e.key.as_deref() == Some(k) && !e.exiting).unwrap().rect[1]
    };
    let y_before = top_of(&rt_w, "row-17");
    // Drop 5 rows from front (-200 pt) and append 10 rows at bottom (+400 pt).
    rt_w.update(|w, tx| { w.start = 5; w.len = 25; w.version += 1; tx.instant(); });
    rt_w.frame(0.0);
    assert!((top_of(&rt_w, "row-17") - y_before).abs() <= 0.1, "trim+append holds anchor");
    rt_w.touch(1, TouchPhase::Moved, 150.0, 98.0, 0.04);
    rt_w.frame(FRAME);
    assert!((top_of(&rt_w, "row-17") - (y_before - 2.0)).abs() <= 0.1, "trim+append next move shifts by 2 pt");

    // 3. Horizontal scroll_x right overscroll growth (LTR and RTL) + release.
    for rtl in [false, true] {
        fn strip_view(s: &(usize, bool), _: &mut Cx<(usize, bool)>) -> El {
            let tiles = (0..s.0).fold(row(), |r, i| r.child(el().key(format!("t{i}")).w(100.0).h(100.0)));
            let mut vp = col().key("strip").size(300.0, 100.0).scroll_x().child(tiles);
            if s.1 { vp = vp.dir(crate::Direction::Rtl); }
            vp
        }
        let mut rt_x = Runtime::new((10usize, rtl), strip_view, (300.0, 100.0), Env::new(true, 1.0));
        rt_x.frame(0.0);
        let strip = id_of(&rt_x.tree, "strip");
        rt_x.scroll.scrolls.get_mut(&strip).unwrap().x.offset = 700.0;
        let v = rt_x.touch_scroll_start(150.0, 50.0);
        assert_eq!(rt_x.touch_scroll_pan(150.0, 50.0, true, v), (Some(strip), true));
        let sign = if rtl { 1.0f32 } else { -1.0f32 };
        rt_x.touch_scroll_move(strip, sign * 30.0);
        rt_x.frame(FRAME);
        let x_before = rt_x.scroll.scrolls[&strip].x.offset;
        assert!(x_before > 712.0 && x_before < 718.0, "rtl={rtl} x_before={x_before}");

        rt_x.update(|s, _| s.0 = 15); // new x.max = 1200
        rt_x.frame(0.0);
        assert!((rt_x.scroll.scrolls[&strip].x.offset - x_before).abs() < 1e-6);
        rt_x.touch_scroll_move(strip, sign * 32.0);
        assert!(
            (rt_x.scroll.scrolls[&strip].x.offset - (x_before + 2.0)).abs() < 1e-4,
            "rtl={rtl}: expected {}, got {}",
            x_before + 2.0,
            rt_x.scroll.scrolls[&strip].x.offset
        );
        rt_x.touch_scroll_end(Some(strip), 0.0);
        for _ in 0..30 { rt_x.frame(FRAME); }
        assert!((rt_x.scroll.scrolls[&strip].x.offset - (x_before + 2.0)).abs() < 1e-4);
    }

    // 4. Reduced motion keeps direct finger overscroll across Hold frames (so pull-to-refresh
    //    works), while a deliberate settle cut still clamps and rebases origin with no dead zone.
    let mut rt_rm = Runtime::new(800.0f32, box_view, (300.0, 200.0), Env::new(true, 1.0));
    rt_rm.set_system_reduced_motion(true);
    rt_rm.frame(0.0);
    let rm_list = id_of(&rt_rm.tree, "list");
    rt_rm.update(|_, tx| tx.scroll_to_instant("list", 0.0, 600.0));
    rt_rm.frame(FRAME);
    rt_rm.touch(1, TouchPhase::Started, 150.0, 130.0, 0.0);
    rt_rm.touch(1, TouchPhase::Moved, 150.0, 100.0, 0.02);
    rt_rm.frame(0.0);
    assert!((rt_rm.scroll.scrolls[&rm_list].offset - rubber_band(630.0, 600.0)).abs() < 1e-4);
    rt_rm.touch(1, TouchPhase::Moved, 150.0, 105.0, 0.04);
    assert!((rt_rm.scroll.scrolls[&rm_list].offset - rubber_band(625.0, 600.0)).abs() < 1e-4);
    rt_rm.settle_all();
    rt_rm.frame(0.0);
    assert_eq!(rt_rm.scroll.scrolls[&rm_list].offset, 600.0);
    rt_rm.touch(1, TouchPhase::Moved, 150.0, 110.0, 0.06);
    assert!((rt_rm.scroll.scrolls[&rm_list].offset - 595.0).abs() < 1e-4);
}

#[test]
fn reduced_motion_keeps_a_pull_past_the_top_for_pull_to_refresh() {
    use crate::{ScrollPos, ScrollSource, ScrollSpec, TouchPhase, col, el};
    use std::cell::RefCell;
    use std::rc::Rc;

    const FRAME: f64 = 1.0 / 60.0;
    type Log = Rc<RefCell<Vec<(f32, ScrollSource)>>>;

    let make = |reduced: bool| -> (Runtime<Log>, Log, NodeId) {
        let log: Log = Rc::new(RefCell::new(Vec::new()));
        let view = |log: &Log, _: &mut Cx<Log>| {
            let log = log.clone();
            col()
                .key("list")
                .size(300.0, 400.0)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: ScrollPos| {
                    log.borrow_mut().push((pos.offset[1], pos.source));
                })
                .child(el().w_full().h(1200.0))
        };
        let mut rt = Runtime::new(log.clone(), view, (300.0, 400.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(reduced);
        rt.frame(0.0);
        let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("list")).unwrap().id;
        log.borrow_mut().clear();
        (rt, log, id)
    };

    let (mut rt_rm, log_rm, list_rm) = make(true);
    let (mut rt_norm, log_norm, list_norm) = make(false);

    // 1. Direct finger pull past top matches normal rubber-band and emits negative Direct offsets.
    rt_rm.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    rt_norm.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    for i in 1..=15 {
        let y = 50.0 + 10.0 * i as f32;
        let t = 0.02 * i as f64;
        rt_rm.touch(1, TouchPhase::Moved, 150.0, y, t);
        rt_rm.frame(FRAME);
        rt_norm.touch(1, TouchPhase::Moved, 150.0, y, t);
        rt_norm.frame(FRAME);
    }
    let expected_top = rubber_band(-150.0, 800.0);
    let pulled_rm = rt_rm.scroll.scrolls[&list_rm].offset;
    let pulled_norm = rt_norm.scroll.scrolls[&list_norm].offset;
    assert!((pulled_rm - expected_top).abs() < 1e-4, "expected {expected_top}, got {pulled_rm}");
    assert!((pulled_rm - pulled_norm).abs() < 1e-6, "reduced={pulled_rm} vs normal={pulled_norm}");
    {
        let events = log_rm.borrow();
        assert_eq!(events.len(), 15, "every drag frame reports on_scroll_offset: {events:?}");
        assert!(
            events.iter().all(|&(y, src)| y < 0.0 && src == ScrollSource::Direct),
            "reduced-motion pull frames must be negative Direct: {events:?}"
        );
        assert!((f64::from(events.last().unwrap().0) - expected_top).abs() < 1e-3);
    }

    // 2. Release snaps back to 0.0 in one EdgeReturn frame under reduced motion (no spring),
    //    while normal motion still rebounds across multiple EdgeReturn frames.
    log_rm.borrow_mut().clear();
    log_norm.borrow_mut().clear();
    rt_rm.touch(1, TouchPhase::Ended, 150.0, 200.0, 0.32);
    assert!(!rt_rm.frame(FRAME), "reduced-motion release must land in one frame without spring");
    assert_eq!(rt_rm.scroll.scrolls[&list_rm].offset, 0.0);
    assert_eq!(log_rm.borrow().as_slice(), &[(0.0, ScrollSource::EdgeReturn)]);
    assert!(rt_rm.pointer.touch_scroll().is_none(), "touch scroll cleared after reduced-motion snap");
    log_rm.borrow_mut().clear();
    for _ in 0..5 {
        assert!(!rt_rm.frame(FRAME), "no oscillating follow-up frames after reduced-motion snap");
    }
    assert!(log_rm.borrow().is_empty(), "idle frames after snap must not fire on_scroll_offset");

    rt_norm.touch(1, TouchPhase::Ended, 150.0, 200.0, 0.32);
    assert!(rt_norm.frame(FRAME), "normal release must keep animating elastic rebound");
    assert!(rt_norm.scroll.scrolls[&list_norm].offset < -10.0, "normal release rebounds gradually");
    for _ in 0..120 {
        rt_norm.frame(FRAME);
    }
    assert_eq!(rt_norm.scroll.scrolls[&list_norm].offset, 0.0);
    assert!(log_norm.borrow().len() > 2, "normal rebound spans multiple frames");
    assert!(log_norm.borrow().iter().all(|&(_, src)| src == ScrollSource::EdgeReturn));

    // 3. Pulling past the bottom edge yields > max Direct offset and snaps to max in one frame.
    rt_rm.update(|_, tx| tx.scroll_to_instant("list", 0.0, 800.0));
    rt_rm.frame(FRAME);
    log_rm.borrow_mut().clear();
    rt_rm.touch(2, TouchPhase::Started, 150.0, 300.0, 1.0);
    rt_rm.touch(2, TouchPhase::Moved, 150.0, 180.0, 1.02);
    rt_rm.frame(FRAME);
    let expected_bottom = rubber_band(920.0, 800.0);
    assert!((rt_rm.scroll.scrolls[&list_rm].offset - expected_bottom).abs() < 1e-4);
    {
        let events = log_rm.borrow();
        assert_eq!(events.len(), 1, "bottom pull reports one Direct event: {events:?}");
        assert!(events[0].0 > 800.0 && events[0].1 == ScrollSource::Direct, "{events:?}");
        assert!((f64::from(events[0].0) - expected_bottom).abs() < 1e-3);
    }
    log_rm.borrow_mut().clear();
    rt_rm.touch(2, TouchPhase::Ended, 150.0, 180.0, 1.04);
    assert!(!rt_rm.frame(FRAME), "bottom overscroll release snaps in one frame");
    assert_eq!(rt_rm.scroll.scrolls[&list_rm].offset, 800.0);
    assert_eq!(log_rm.borrow().as_slice(), &[(800.0, ScrollSource::EdgeReturn)]);

    // 4. Fling/momentum aiming past an edge clamps/stops without bouncing under reduced motion,
    //    including when reduced motion turns on mid-coast.
    rt_rm.update(|_, tx| tx.scroll_to_instant("list", 0.0, 60.0));
    rt_rm.frame(FRAME);
    rt_rm.touch(3, TouchPhase::Started, 150.0, 100.0, 2.0);
    rt_rm.touch(3, TouchPhase::Moved, 150.0, 120.0, 2.01);
    rt_rm.touch(3, TouchPhase::Moved, 150.0, 140.0, 2.02);
    rt_rm.touch(3, TouchPhase::Ended, 150.0, 140.0, 2.025);
    assert!(!rt_rm.frame(FRAME), "reduced-motion fling must not coast or bounce past the edge");
    assert_eq!(rt_rm.scroll.scrolls[&list_rm].offset, 20.0);
    assert_eq!(rt_rm.scroll.scrolls[&list_rm].coast(), 0.0);

    rt_norm.update(|_, tx| tx.scroll_to_instant("list", 0.0, 60.0));
    rt_norm.frame(FRAME);
    rt_norm.touch(3, TouchPhase::Started, 150.0, 100.0, 2.0);
    rt_norm.touch(3, TouchPhase::Moved, 150.0, 120.0, 2.01);
    rt_norm.touch(3, TouchPhase::Moved, 150.0, 140.0, 2.02);
    rt_norm.touch(3, TouchPhase::Ended, 150.0, 140.0, 2.025);
    assert!(rt_norm.scroll.scrolls[&list_norm].coast() < -1000.0, "fast fling armed");
    rt_norm.set_system_reduced_motion(true);
    assert!(!rt_norm.frame(FRAME), "enabling reduced motion mid-fling stops coast without bouncing");
    assert_eq!(rt_norm.scroll.scrolls[&list_norm].offset, 20.0);
    assert_eq!(rt_norm.scroll.scrolls[&list_norm].coast(), 0.0);

    // 5. Horizontal scroll_x keeps direct finger overscroll and snaps back in one frame.
    let mut rt_x = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let tiles = (0..10).fold(crate::row(), |r, i| r.child(el().key(format!("t{i}")).w(100.0).h(100.0)));
            col().key("strip").size(300.0, 100.0).scroll_x().child(tiles)
        },
        (300.0, 100.0),
        Env::new(true, 1.0),
    );
    rt_x.set_system_reduced_motion(true);
    rt_x.frame(0.0);
    let strip = rt_x.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("strip")).unwrap().id;
    rt_x.touch(1, TouchPhase::Started, 100.0, 50.0, 0.0);
    rt_x.touch(1, TouchPhase::Moved, 220.0, 50.0, 0.02);
    rt_x.frame(FRAME);
    assert!((rt_x.scroll.scrolls[&strip].x.offset - rubber_band(-120.0, 700.0)).abs() < 1e-4);
    rt_x.touch(1, TouchPhase::Ended, 220.0, 50.0, 0.04);
    assert!(!rt_x.frame(FRAME));
    assert_eq!(rt_x.scroll.scrolls[&strip].x.offset, 0.0);

    // 6. A non-overflowing viewport (max == 0) stays clamped at 0 under reduced motion.
    let fit_log: Log = Rc::new(RefCell::new(Vec::new()));
    let mut rt_fit = Runtime::new(
        fit_log.clone(),
        |log: &Log, _: &mut Cx<Log>| {
            let log = log.clone();
            col()
                .key("fit")
                .size(300.0, 400.0)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: ScrollPos| {
                    log.borrow_mut().push((pos.offset[1], pos.source));
                })
                .child(el().w_full().h(200.0))
        },
        (300.0, 400.0),
        Env::new(true, 1.0),
    );
    rt_fit.set_system_reduced_motion(true);
    rt_fit.frame(0.0);
    let fit = rt_fit.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("fit")).unwrap().id;
    fit_log.borrow_mut().clear();
    rt_fit.touch(1, TouchPhase::Started, 150.0, 50.0, 0.0);
    rt_fit.touch(1, TouchPhase::Moved, 150.0, 200.0, 0.02);
    rt_fit.frame(FRAME);
    assert_eq!(rt_fit.scroll.scrolls[&fit].offset, 0.0);
    assert!(fit_log.borrow().is_empty(), "non-overflowing viewport must stay at 0: {:?}", fit_log.borrow());
}

#[test]
fn touch_scroll_start_reports_caught_momentum_overscroll_and_rtl_velocity_sign() {
    use crate::{Direction, ScrollSpec, col, el, row};
    let make = |rtl: bool| {
        let mut rt = Runtime::new(
            rtl,
            |rtl: &bool, _: &mut Cx<bool>| {
                let tiles = (0..10).fold(row(), |r, i| r.child(el().key(format!("t{i}")).size(100.0, 100.0)));
                let mut strip = col().key("strip").size(300.0, 100.0).scroll_x().child(tiles);
                if *rtl { strip = strip.dir(Direction::Rtl); }
                col().key("page").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false })
                    .child(strip).child(el().w_full().h(800.0))
            },
            (300.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let id = |k: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap().id;
        let (page, strip) = (id("page"), id("strip"));
        (rt, page, strip)
    };
    let (mut rt, page, strip) = make(false);
    // Idle and slow tail (< 120 pt/s) return caught: None.
    assert_eq!(rt.core_mut().touch_scroll_start(150.0, 50.0), TouchScrollStart { vertical: Some(page), caught: None });
    let set_v = |rt: &mut Runtime<bool>, v: f32| { let st = rt.scroll.scrolls.get_mut(&page).unwrap(); st.mode = st.mode.to_momentum(v); };
    set_v(&mut rt, CATCH_MOMENTUM_VEL - 10.0);
    assert_eq!(rt.core_mut().touch_scroll_start(150.0, 50.0).caught, None);
    assert_eq!(rt.scroll.scrolls[&page].coast(), 0.0);
    // Fast vertical coast and vertical overscroll are caught before halting.
    set_v(&mut rt, 600.0);
    let fast = rt.core_mut().touch_scroll_start(150.0, 50.0);
    assert_eq!(fast.caught, Some(CaughtScroll { id: page, horizontal: false, velocity: 600.0 }));
    assert_eq!(rt.core().caught_finger_velocity(fast.caught.unwrap()), -600.0);
    assert_eq!(rt.scroll.scrolls[&page].coast(), 0.0);
    rt.scroll.scrolls.get_mut(&page).unwrap().offset = -12.0;
    assert_eq!(rt.core_mut().touch_scroll_start(150.0, 50.0).caught, Some(CaughtScroll { id: page, horizontal: false, velocity: 0.0 }));
    rt.scroll.scrolls.get_mut(&page).unwrap().offset = 0.0;
    // Horizontal LTR and RTL coasting report exact signed offset velocity and flipped/matched finger sign.
    rt.scroll.scrolls.get_mut(&strip).unwrap().x.set_coast(500.0);
    let ltr = rt.core_mut().touch_scroll_start(150.0, 50.0);
    assert_eq!(ltr.caught, Some(CaughtScroll { id: strip, horizontal: true, velocity: 500.0 }));
    assert_eq!(rt.core().caught_finger_velocity(ltr.caught.unwrap()), -500.0);
    let (mut rt_rtl, _, strip_rtl) = make(true);
    rt_rtl.scroll.scrolls.get_mut(&strip_rtl).unwrap().x.set_coast(500.0);
    let rtl = rt_rtl.core_mut().touch_scroll_start(150.0, 50.0);
    assert_eq!(rtl.caught, Some(CaughtScroll { id: strip_rtl, horizontal: true, velocity: 500.0 }));
    assert_eq!(rt_rtl.core().caught_finger_velocity(rtl.caught.unwrap()), 500.0);
}
