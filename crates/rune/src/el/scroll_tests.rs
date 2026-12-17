use crate::el::{KeyboardDismissMode, col};

use super::ScrollSpec;

#[test]
fn scroll_spec_default_and_stick_bottom() {
    const STICK: ScrollSpec = ScrollSpec::stick_bottom();
    assert_eq!(ScrollSpec::default(), ScrollSpec { stick_bottom: false });
    assert!(!ScrollSpec::default().stick_bottom);
    assert_eq!(STICK, ScrollSpec { stick_bottom: true });
    assert!(ScrollSpec::stick_bottom().stick_bottom);
}

#[test]
fn scroll_anchor_and_no_scroll_anchor_override_each_other() {
    use super::ScrollEdges;

    let plain = crate::el();
    assert_eq!(plain.cold.scroll_edges.anchor, 0);
    assert!(!plain.cold.scroll_edges.viewport_anchor());
    assert!(!plain.cold.scroll_edges.anchor_off_top());
    assert!(!plain.cold.scroll_edges.no_anchor);

    let anchored = crate::el().scroll_anchor();
    assert!(anchored.cold.scroll_edges.viewport_anchor());
    assert!(!anchored.cold.scroll_edges.anchor_off_top());
    assert!(!anchored.cold.scroll_edges.no_anchor);

    let opted_out = anchored.no_scroll_anchor();
    assert_eq!(opted_out.cold.scroll_edges.anchor, 0);
    assert!(!opted_out.cold.scroll_edges.viewport_anchor());
    assert!(!opted_out.cold.scroll_edges.anchor_off_top());
    assert!(opted_out.cold.scroll_edges.no_anchor);

    let re_enabled = opted_out.scroll_anchor();
    assert!(re_enabled.cold.scroll_edges.viewport_anchor());
    assert!(!re_enabled.cold.scroll_edges.anchor_off_top());
    assert!(!re_enabled.cold.scroll_edges.no_anchor);

    // scroll_anchor_off_top sets its own bit and composes with scroll_anchor in either order.
    let off_top = crate::el().scroll_anchor_off_top();
    assert!(!off_top.cold.scroll_edges.viewport_anchor());
    assert!(off_top.cold.scroll_edges.anchor_off_top());
    assert!(!off_top.cold.scroll_edges.no_anchor);

    let both_a = crate::el().scroll_anchor().scroll_anchor_off_top();
    let both_b = crate::el().scroll_anchor_off_top().scroll_anchor();
    for both in [&both_a, &both_b] {
        assert!(both.cold.scroll_edges.viewport_anchor());
        assert!(both.cold.scroll_edges.anchor_off_top());
        assert!(!both.cold.scroll_edges.no_anchor);
        assert_eq!(
            both.cold.scroll_edges.anchor,
            ScrollEdges::ANCHOR_VIEWPORT | ScrollEdges::ANCHOR_OFF_TOP
        );
    }

    // no_scroll_anchor clears both bits; re-enabling scroll_anchor_off_top restores only its bit.
    let cleared = both_a.no_scroll_anchor();
    assert_eq!(cleared.cold.scroll_edges.anchor, 0);
    assert!(!cleared.cold.scroll_edges.viewport_anchor());
    assert!(!cleared.cold.scroll_edges.anchor_off_top());
    assert!(cleared.cold.scroll_edges.no_anchor);

    let restored = cleared.scroll_anchor_off_top();
    assert!(!restored.cold.scroll_edges.viewport_anchor());
    assert!(restored.cold.scroll_edges.anchor_off_top());
    assert!(!restored.cold.scroll_edges.no_anchor);

    // ScrollEdges equality reflects anchor bitmask changes (used by memo diffing).
    let mut a = ScrollEdges::default();
    let b = ScrollEdges::default();
    assert_eq!(a, b);
    a.anchor = ScrollEdges::ANCHOR_OFF_TOP;
    assert_ne!(a, b);
    a.anchor = ScrollEdges::ANCHOR_VIEWPORT;
    assert_ne!(a, b);

    // 0-byte size lock on ScrollEdges, El, Node, and ElCold (NodeCold is locked in node_cold.rs).
    assert_eq!(std::mem::size_of::<ScrollEdges>(), 120);
    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn scroll_resize_proportion_builder_toggles_without_growing_el_or_tx() {
    let plain = crate::el();
    assert!(!plain.cold.scroll_edges.resize_proportion);

    let mut enabled = plain.scroll_resize_proportion(true);
    assert!(enabled.cold.scroll_edges.resize_proportion);

    enabled.set_scroll_resize_proportion(false);
    assert!(!enabled.cold.scroll_edges.resize_proportion);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn scroll_x_wheel_builder_toggles_without_growing_el_or_tx() {
    let plain = crate::el().scroll_x();
    assert!(!plain.cold.scroll_edges.x_wheel);

    let mut enabled = plain.scroll_x_wheel(true);
    assert!(enabled.cold.scroll_edges.x_wheel);

    enabled.set_scroll_x_wheel(false);
    assert!(!enabled.cold.scroll_edges.x_wheel);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn stick_bottom_stop_at_normalizes_and_clears_without_growing_el_or_tx() {
    let plain = crate::el().scroll(ScrollSpec::stick_bottom());
    assert!(plain.cold.stick_bottom_stop.is_none());

    let mut guarded = plain.stick_bottom_stop_at("reply-1", 12.0);
    let (k, off) = guarded.cold.stick_bottom_stop.as_ref().expect("guard set");
    assert_eq!(k.as_ref(), "reply-1");
    assert_eq!(*off, 12.0);

    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0] {
        guarded.set_stick_bottom_stop_at("reply-2", bad);
        let (k, off) = guarded.cold.stick_bottom_stop.as_ref().expect("guard set");
        assert_eq!(k.as_ref(), "reply-2");
        assert_eq!(off.to_bits(), 0.0f32.to_bits());
    }

    guarded.set_stick_bottom_stop_at("reply-3", -8.0);
    assert_eq!(guarded.cold.stick_bottom_stop.as_ref().unwrap().1, -8.0);

    // Passing an empty key clears the guard.
    guarded.set_stick_bottom_stop_at("", 4.0);
    assert!(guarded.cold.stick_bottom_stop.is_none());

    // Passing an empty key on a fresh El does not allocate ElCold.
    let untouched = crate::el().stick_bottom_stop_at("", 4.0);
    assert!(untouched.cold.stick_bottom_stop.is_none());

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn overscroll_behavior_builders_and_invariants() {
    use super::OverscrollBehavior;

    assert_eq!(OverscrollBehavior::default(), OverscrollBehavior::Auto);
    assert!(!OverscrollBehavior::Auto.stops_chaining());
    assert!(OverscrollBehavior::Auto.allows_rubber_band());
    assert!(OverscrollBehavior::Contain.stops_chaining());
    assert!(OverscrollBehavior::Contain.allows_rubber_band());
    assert!(OverscrollBehavior::None.stops_chaining());
    assert!(!OverscrollBehavior::None.allows_rubber_band());

    // Default Auto does not allocate ElCold on a plain element.
    let plain = crate::el().overscroll_behavior(OverscrollBehavior::Auto);
    assert!(plain.cold.is_empty());
    assert_eq!(plain.cold.scroll_edges.overscroll(true), OverscrollBehavior::Auto);
    assert_eq!(plain.cold.scroll_edges.overscroll(false), OverscrollBehavior::Auto);

    let mut both = crate::el()
        .scroll(ScrollSpec::default())
        .overscroll_behavior(OverscrollBehavior::Contain);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::Contain);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Contain);

    both.set_overscroll_behavior_x(OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Contain);

    both.set_overscroll_behavior_y(OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::None);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Auto);

    both.set_overscroll_behavior(OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_x, OverscrollBehavior::Auto);
    assert_eq!(both.cold.scroll_edges.overscroll_y, OverscrollBehavior::Auto);

    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn keyboard_dismiss_mode_defaults_to_none_and_updates_in_cold_storage() {
    let plain = col().scroll(ScrollSpec::default());
    assert_eq!(plain.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::None);

    let mut on_drag = col()
        .scroll(ScrollSpec::default())
        .keyboard_dismiss_mode(KeyboardDismissMode::OnDrag);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::OnDrag);

    on_drag.set_keyboard_dismiss_mode(KeyboardDismissMode::Interactive);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::Interactive);

    on_drag.set_keyboard_dismiss_mode(KeyboardDismissMode::None);
    assert_eq!(on_drag.cold.scroll_edges.keyboard_dismiss, KeyboardDismissMode::None);

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<crate::El>(), 160);
        assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    }
}

#[test]
fn always_bounce_bitmask_builders_equality_and_size_lock() {
    use super::ScrollEdges;

    // Default false does not allocate ElCold on a plain element.
    let plain = crate::el()
        .always_bounce(false)
        .always_bounce_x(false)
        .always_bounce_y(false);
    assert!(plain.cold.is_empty());
    assert_eq!(plain.cold.scroll_edges.always_bounce, 0);
    assert!(!plain.cold.scroll_edges.always_bounce(true));
    assert!(!plain.cold.scroll_edges.always_bounce(false));

    let mut vp = col().scroll(ScrollSpec::default()).always_bounce_y(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_Y);
    assert!(!vp.cold.scroll_edges.always_bounce(true));
    assert!(vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce_x(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce_y(false);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_X);
    assert!(vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce(false);
    assert_eq!(vp.cold.scroll_edges.always_bounce, 0);
    assert!(!vp.cold.scroll_edges.always_bounce(true));
    assert!(!vp.cold.scroll_edges.always_bounce(false));

    vp.set_always_bounce(true);
    assert_eq!(vp.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);

    let x_only = col().scroll_x().always_bounce_x(true);
    assert_eq!(x_only.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_X);

    let both = col().scroll_xy().always_bounce(true);
    assert_eq!(both.cold.scroll_edges.always_bounce, ScrollEdges::ALWAYS_BOUNCE_BOTH);

    // ScrollEdges equality reflects always_bounce bit changes (used by memo diffing).
    let mut a = ScrollEdges::default();
    let b = ScrollEdges::default();
    assert_eq!(a, b);
    a.always_bounce = ScrollEdges::ALWAYS_BOUNCE_Y;
    assert_ne!(a, b);
    a.always_bounce = ScrollEdges::ALWAYS_BOUNCE_X;
    assert_ne!(a, b);

    // 0-byte size lock on ScrollEdges, El, Node, and ElCold (NodeCold is locked in runtime::size_tests).
    assert_eq!(std::mem::size_of::<ScrollEdges>(), 120);
    assert_eq!(std::mem::size_of::<crate::El>(), 160);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::runtime::Node>(), 136);
    assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}
fn sync_test_thumb(thumb: &crate::Live<[f32; 4]>, pos: crate::ScrollPos, track_len: f32) {
    let h = if pos.max[1] > 0.5 && pos.viewport[1] > 0.0 {
        (track_len * pos.viewport[1] / (pos.viewport[1] + pos.max[1])).clamp(16.0, track_len)
    } else {
        0.0
    };
    let top = if pos.max[1] > 0.0 {
        (track_len - h) * (pos.offset[1] / pos.max[1]).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let _ = thumb.snap([0.0, top, 6.0, h]);
}

#[test]
fn non_sole_virtual_list_collapse_stays_mounted_with_taller_thumb_on_frame_zero() {
    use crate::{Cx, El, Env, Live, Runtime, ScrollPos, el};

    struct State {
        rows: usize,
        version: u32,
        thumb: Live<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let thumb = s.thumb.clone();
        let list = col()
            .key("rows")
            .w_full()
            .growth(crate::GrowthSpec::default())
            .virtual_overscan(0.0, 0.0)
            .virtual_rows_version(s.version)
            .virtual_rows(
                s.rows,
                20.0,
                |_: &State, i| format!("r{i}").into(),
                |_: &State, _| el().w_full().h(20.0),
            );
        let vp = col()
            .key("scroll")
            .size(240.0, 200.0)
            .scroll(ScrollSpec::stick_bottom())
            .on_scroll_offset(move |pos: ScrollPos| sync_test_thumb(&thumb, pos, 200.0))
            .child(
                col()
                    .key("wrap")
                    .w_full()
                    .child(el().key("hdr").w_full().h(24.0).sticky_top(0.0))
                    .child(list),
            );
        col()
            .size(240.0, 200.0)
            .child(vp)
            .child(el().key("thumb").absolute(0.0, 0.0).live_rect(&s.thumb))
    }

    for keep_sticky in [false, true] {
        let mut rt = Runtime::new(
            State { rows: 200, version: 1, thumb: Live::new([0.0; 4]) },
            view,
            (240.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        for _ in 0..16 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        {
            let v = rt.core().commit.virtuals().iter().find(|(p, _)| p.ends_with("/rows")).expect("rows").1;
            assert!(!v.sole_scroll_child, "keep_sticky={keep_sticky}: wrapped list must be non-sole");
            assert_eq!(v.tail, 0.0, "keep_sticky={keep_sticky}: no trailing sibling below list");
            assert!(!v.range.is_empty());
        }
        assert_eq!(rt.scroll_at_bottom("scroll"), Some(true));
        let thumb_before = rt.state.thumb.get()[3];
        assert!(thumb_before > 0.0, "keep_sticky={keep_sticky}: initial thumb must be visible");

        rt.update(|s, tx| {
            s.rows = 25;
            s.version += 1;
            tx.instant();
            if keep_sticky {
                tx.keep_on_screen("hdr");
            }
        });
        let animating = rt.frame(1.0 / 60.0);
        {
            let v = rt.core().commit.virtuals().iter().find(|(p, _)| p.ends_with("/rows")).expect("rows").1;
            assert!(!v.passed(), "keep_sticky={keep_sticky}: tail==0 collapse must not set passed");
            assert!(!v.range.is_empty(), "keep_sticky={keep_sticky}: range must stay non-empty on frame 0");
        }
        assert!(!rt.core().virtual_viewport_uncovered(), "keep_sticky={keep_sticky}: viewport must be covered");
        let (_, y) = rt.scroll_offset_f64("scroll").expect("offset");
        let (_, max_y) = rt.scroll_max_f64("scroll").expect("max");
        assert!((max_y - 324.0).abs() < 0.5, "keep_sticky={keep_sticky}: expected max_y 324, got {max_y}");
        assert!(y <= max_y + 0.5, "keep_sticky={keep_sticky}: offset {y} exceeded max {max_y}");
        if !keep_sticky {
            assert!((y - max_y).abs() < 0.5, "pinned collapse must land at {max_y}, got {y}");
        }
        let thumb_after = rt.state.thumb.get()[3];
        assert!(
            thumb_after > thumb_before,
            "keep_sticky={keep_sticky}: collapsed thumb must grow taller ({thumb_after} vs {thumb_before})"
        );
        assert!(!animating, "keep_sticky={keep_sticky}: instant collapse must not request extra frame");
        assert_eq!(rt.next_wake(), None, "keep_sticky={keep_sticky}: no extra wake deadline");
    }
}

#[test]
fn on_scroll_offset_view_reads_shrink_recommits_same_frame_without_looping() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use crate::{Cx, El, Env, Live, Runtime, ScrollPos, Tracked, el};

    struct State {
        count: usize,
        scroll_y: Rc<RefCell<Tracked<f32>>>,
        thumb: Live<[f32; 4]>,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        const ROW_H: f32 = 40.0;
        const VP_H: f32 = 700.0;
        s.views.set(s.views.get() + 1);
        let y = **s.scroll_y.borrow();
        let start = ((y / ROW_H).floor() as isize).max(0) as usize;
        let end = (((y + VP_H) / ROW_H).ceil() as isize).max(start as isize) as usize;
        let (start, end) = (start.min(s.count), end.min(s.count));
        let custom = col()
            .key("custom")
            .w_full()
            .h(s.count as f32 * ROW_H)
            .pt(start as f32 * ROW_H)
            .children((start..end).map(|i| el().key(format!("item-{i}")).w_full().h(ROW_H)));
        let sy = Rc::clone(&s.scroll_y);
        let thumb = s.thumb.clone();
        let vp = col()
            .key("scroll")
            .size(240.0, VP_H)
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos: ScrollPos| {
                Tracked::set(&mut *sy.borrow_mut(), pos.offset[1]);
                sync_test_thumb(&thumb, pos, VP_H);
            })
            .child(custom);
        col()
            .size(240.0, VP_H)
            .child(vp)
            .child(el().key("thumb").absolute(0.0, 0.0).live_rect(&s.thumb))
    }

    let mut rt = Runtime::new(
        State {
            count: 100,
            scroll_y: Rc::new(RefCell::new(Tracked::new(0.0))),
            thumb: Live::new([0.0; 4]),
            views: Rc::new(Cell::new(0)),
        },
        view,
        (240.0, 700.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().enable_view_reads();
    rt.frame(0.0);

    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 3300.0));
    // Step past `NUDGE_HOLD` (`2.0 / 60.0`) so the shrink frame isolates shrink wakes.
    for _ in 0..4 {
        let _ = rt.frame(1.0 / 60.0);
    }
    assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 3300.0).abs() < 0.5);
    assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-99")));
    let thumb_before = rt.state.thumb.get()[3];
    assert!(thumb_before > 0.0);

    rt.update(|s, tx| {
        s.count = 30;
        tx.instant();
    });
    let views_before = rt.state.views.get();
    let animating = rt.frame(1.0 / 60.0);
    assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 500.0).abs() < 0.5);
    assert!((rt.scroll_max_f64("scroll").expect("max").1 - 500.0).abs() < 0.5);
    assert!((**rt.state.scroll_y.borrow() - 500.0).abs() < 0.5);
    assert!(
        rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-29")),
        "collapsed bottom item must render on the collapse frame itself"
    );
    assert!(
        rt.state.views.get() >= views_before + 2,
        "expected initial commit plus synchronous scroll-tell recommit"
    );
    let thumb_after = rt.state.thumb.get()[3];
    assert!(thumb_after > thumb_before, "thumb must grow taller ({thumb_after} vs {thumb_before})");
    assert!(!animating, "must stop cleanly without looping");
    assert_eq!(rt.next_wake(), None);

    let views_after = rt.state.views.get();
    assert!(!rt.frame(1.0 / 60.0));
    assert_eq!(rt.state.views.get(), views_after, "no extra rebuilds after settling");
}
#[test]
fn on_scroll_offset_cascading_shrink_and_exhausted_feedback_recover_without_looping() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use crate::{Cx, El, Env, Live, Runtime, ScrollPos, Tracked, el};

    const ROW_H: f32 = 40.0;
    const VP_H: f32 = 700.0;

    // Part A: Two cascading shrinks (4000 -> 1200 -> 800) where the second `tell_scroll_offsets`
    // invalidates `view_reads` again; both resolve on the same collapse frame via `PASSES`.
    {
        struct CascadeState {
            phase: u8,
            scroll_y: Rc<RefCell<Tracked<f32>>>,
            views: Rc<Cell<usize>>,
        }
        fn view(s: &CascadeState, _: &mut Cx<CascadeState>) -> El {
            s.views.set(s.views.get() + 1);
            let y = **s.scroll_y.borrow();
            let count = if s.phase == 0 { 100 } else if y > 600.0 { 30 } else { 20 };
            let start = ((y / ROW_H).floor() as isize).max(0) as usize;
            let end = (((y + VP_H) / ROW_H).ceil() as isize).max(start as isize) as usize;
            let (start, end) = (start.min(count), end.min(count));
            let custom = col()
                .key("custom")
                .w_full()
                .h(count as f32 * ROW_H)
                .children((start..end).map(|i| {
                    el().key(format!("item-{i}")).absolute(0.0, i as f32 * ROW_H).size(240.0, ROW_H)
                }));
            let sy = Rc::clone(&s.scroll_y);
            col()
                .key("scroll")
                .size(240.0, VP_H)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: ScrollPos| {
                    Tracked::set(&mut *sy.borrow_mut(), pos.offset[1]);
                })
                .child(custom)
        }
        let mut rt = Runtime::new(
            CascadeState { phase: 0, scroll_y: Rc::new(RefCell::new(Tracked::new(0.0))), views: Rc::new(Cell::new(0)) },
            view,
            (240.0, VP_H),
            Env::new(true, 1.0),
        );
        rt.core_mut().enable_view_reads();
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 3300.0));
        rt.frame(1.0 / 60.0);
        assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 3300.0).abs() < 0.5);

        rt.update(|s, tx| {
            s.phase = 1;
            tx.instant();
        });
        let views_before = rt.state.views.get();
        let animating = rt.frame(1.0 / 60.0);
        assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 100.0).abs() < 0.5);
        assert!((rt.scroll_max_f64("scroll").expect("max").1 - 100.0).abs() < 0.5);
        assert!((**rt.state.scroll_y.borrow() - 100.0).abs() < 0.5);
        assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-19")));
        assert!(!rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-20")));
        assert!(rt.state.views.get() >= views_before + 3, "expected initial commit plus 2 cascading recommits");
        assert!(!animating, "cascading shrink must settle without extra frames");
        let views_after = rt.state.views.get();
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.state.views.get(), views_after);
    }

    // Part B & C: Exhausted layout feedback budget defers a follow-up commit to the next frame
    // so content does not stall blank, and a runaway observer terminates in finite frames
    // (both at normal speed and when paused with `time_scale == 0.0`).
    for paused in [false, true] {
        struct BudgetState {
            paused: bool,
            custom_h: Live<f32>,
            scroll_y: Rc<RefCell<Tracked<f32>>>,
            oscillate: Rc<Cell<bool>>,
            views: Rc<Cell<usize>>,
            bump: u32,
        }
        fn view(s: &BudgetState, cx: &mut Cx<BudgetState>) -> El {
            if s.paused {
                cx.time_scale(0.0);
            }
            let _ = s.bump;
            s.views.set(s.views.get() + 1);
            let h = s.custom_h.get();
            let count = (h / ROW_H) as usize;
            let y = **s.scroll_y.borrow();
            let start = ((y / ROW_H).floor() as isize).max(0) as usize;
            let end = (((y + VP_H) / ROW_H).ceil() as isize).max(start as isize) as usize;
            let (start, end) = (start.min(count), end.min(count));
            let custom = col()
                .key("custom")
                .w_full()
                .h(h)
                .live_height(&s.custom_h)
                .children((start..end).map(|i| {
                    el().key(format!("item-{i}")).absolute(0.0, i as f32 * ROW_H).size(240.0, ROW_H)
                }));
            let sy = Rc::clone(&s.scroll_y);
            let osc = Rc::clone(&s.oscillate);
            col()
                .key("scroll")
                .size(240.0, VP_H)
                .scroll(ScrollSpec::default())
                .on_scroll_offset(move |pos: ScrollPos| {
                    let next = if osc.get() { **sy.borrow() + 1.0 } else { pos.offset[1] };
                    Tracked::set(&mut *sy.borrow_mut(), next);
                })
                .child(custom)
        }
        let mut rt = Runtime::new(
            BudgetState {
                paused,
                custom_h: Live::new(4000.0),
                scroll_y: Rc::new(RefCell::new(Tracked::new(0.0))),
                oscillate: Rc::new(Cell::new(false)),
                views: Rc::new(Cell::new(0)),
                bump: 0,
            },
            view,
            (240.0, VP_H),
            Env::new(true, 1.0),
        );
        rt.core_mut().enable_view_reads();
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 3300.0));
        for _ in 0..4 {
            let _ = rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.core().time_scale(), if paused { 0.0 } else { 1.0 });
        assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 3300.0).abs() < 0.5);

        // Exhaust layout feedback budget while keeping `other == false` via an in-place live_height shrink.
        for _ in 0..8 {
            rt.core_mut().count_layout_echo(true, false);
        }
        assert!(!rt.core().layout_feedback_open(), "feedback budget must be quiet");
        let _ = rt.state.custom_h.snap(1200.0);
        let views_before = rt.state.views.get();
        let anim1 = rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.views.get(), views_before, "quiet feedback defers instead of re-committing inline");
        assert!((rt.scroll_offset_f64("scroll").expect("offset").1 - 500.0).abs() < 0.5);
        assert!(anim1 && rt.core().needs_commit(), "exhausted feedback must schedule a follow-up commit");

        let anim2 = rt.frame(1.0 / 60.0);
        assert!(!anim2 && !rt.core().needs_commit(), "follow-up frame must settle cleanly");
        assert_eq!(rt.core().scroll.tell_followups, 0, "settled follow-up must reset tell_followups");
        assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-29")));
        assert!(!rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-30")));
        let views_settled = rt.state.views.get();
        rt.core_mut().scroll.tell_followups = 2;
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.core().scroll.tell_followups, 0, "quiet frame without told_scroll must reset tell_followups");
        assert_eq!(rt.state.views.get(), views_settled);

        // Runaway observer unconditionally bumping `Tracked` stops in finite frames and stays quiet.
        rt.state.oscillate.set(true);
        rt.update(|s, tx| {
            s.bump += 1;
            tx.instant();
        });
        let mut terminated = false;
        for _ in 0..16 {
            if !rt.frame(1.0 / 60.0) {
                terminated = true;
                break;
            }
        }
        assert!(terminated, "unconditionally dirtying on_scroll_offset must terminate cleanly");
        let views_stopped = rt.state.views.get();
        assert!(!rt.frame(1.0 / 60.0));
        assert_eq!(rt.state.views.get(), views_stopped);
    }
}

#[test]
fn negative_top_overscroll_clamp_skips_clamp_pending_and_early_observer_report() {
    use std::ops::Range;
    use crate::{Cx, El, Env, GrowthSpec, Runtime, el};

    struct S {
        fully: Range<usize>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("scroll")
            .size(300.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("rows")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        2,
                        50.0,
                        |_: &S, i| format!("r{i}").into(),
                        |_: &S, _| el().w_full().h(50.0),
                    )
                    .virtual_rows_version(0u32)
                    .on_fully_visible_rows(|s: &mut S, r| {
                        s.fully = r;
                        false
                    }),
            )
    }

    let mut rt = Runtime::new(S { fully: 0..0 }, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(
        (0..240).any(|_| !rt.frame(1.0 / 60.0)),
        "virtual list runtime must settle"
    );
    assert_eq!(rt.state.fully, 0..2);

    let scroll_id = rt.node("scroll").expect("scroll node").id;
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = -20.0;
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scroll.scrolls[&scroll_id].offset, 0.0);
    assert_eq!(
        rt.state.fully,
        0..1,
        "negative top overscroll clamp must keep observer updates on the next-frame cadence"
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.fully, 0..2);

    rt.core_mut().scroll.clamp_pending = false;
    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = -20.0;
    let _ = rt.core_mut().step_scroll(0.0);
    assert_eq!(rt.core().scroll.scrolls[&scroll_id].offset, 0.0);
    assert!(
        !rt.core().scroll.clamp_pending,
        "negative top overscroll returning to 0.0 must not set clamp_pending"
    );

    rt.core_mut().scroll.scrolls.get_mut(&scroll_id).expect("scroll state").offset = 50.0;
    let _ = rt.core_mut().step_scroll(0.0);
    assert_eq!(rt.core().scroll.scrolls[&scroll_id].offset, 0.0);
    assert!(
        rt.core().scroll.clamp_pending,
        "trailing max-shrink clamp must set clamp_pending"
    );
}

#[test]
fn deferred_scroll_tell_preserves_coalesced_update_animation_and_snaps_when_pure() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use crate::runtime::CommitWhy;
    use crate::{Color, Cx, El, Env, Key, KeyEvent, Live, Runtime, ScrollPos, Tracked, Transition, el};

    const ROW_H: f32 = 40.0;
    const VP_H: f32 = 700.0;

    struct State {
        custom_h: Live<f32>,
        scroll_y: Rc<RefCell<Tracked<f32>>>,
        open: bool,
        panel_on_scroll: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let h = s.custom_h.get();
        let count = (h / ROW_H) as usize;
        let y = **s.scroll_y.borrow();
        let start = ((y / ROW_H).floor() as isize).max(0) as usize;
        let end = (((y + VP_H) / ROW_H).ceil() as isize).max(start as isize) as usize;
        let (start, end) = (start.min(count), end.min(count));
        let custom = col()
            .key("custom")
            .w_full()
            .h(h)
            .live_height(&s.custom_h)
            .children((start..end).map(|i| {
                el().key(format!("item-{i}")).absolute(0.0, i as f32 * ROW_H).size(240.0, ROW_H)
            }));
        let sy = Rc::clone(&s.scroll_y);
        let vp = col()
            .key("scroll")
            .size(240.0, VP_H)
            .scroll(ScrollSpec::default())
            .on_scroll_offset(move |pos: ScrollPos| {
                Tracked::set(&mut *sy.borrow_mut(), pos.offset[1]);
            })
            .child(custom);
        let mut root = col().size(240.0, VP_H).child(vp).child(
            el().key("target")
                .absolute(0.0, 0.0)
                .size(1.0, 1.0)
                .focusable(true)
                .on_key(|s: &mut State, ev, _| {
                    if matches!(ev.key, Key::Text(_)) {
                        s.open = true;
                        true
                    } else {
                        false
                    }
                }),
        );
        let overlay = |key| {
            el().key(key)
                .absolute(20.0, 20.0)
                .size(100.0, 40.0)
                .fill(Color::WHITE)
                .transition(Transition::opacity())
        };
        if s.panel_on_scroll && y > 0.0 && y < 600.0 {
            root = root.child(overlay("scroll-panel"));
        }
        if s.open {
            root = root.child(overlay("open-panel"));
        }
        root
    }

    #[derive(Clone, Copy)]
    enum Case {
        Pure,
        PureWithUnhandledKey,
        PureWithHandledKey,
        CoalescedAnimated { needs_cause: bool },
        CoalescedPlain,
    }

    for case in [
        Case::Pure,
        Case::PureWithUnhandledKey,
        Case::PureWithHandledKey,
        Case::CoalescedAnimated { needs_cause: false },
        Case::CoalescedAnimated { needs_cause: true },
        Case::CoalescedPlain,
    ] {
        let pure_scroll = matches!(case, Case::Pure | Case::PureWithUnhandledKey | Case::PureWithHandledKey);
        let mut rt = Runtime::new(
            State {
                custom_h: Live::new(4000.0),
                scroll_y: Rc::new(RefCell::new(Tracked::new(0.0))),
                open: false,
                panel_on_scroll: pure_scroll,
            },
            view,
            (240.0, VP_H),
            Env::new(true, 1.0),
        );
        if matches!(case, Case::CoalescedAnimated { needs_cause: true }) {
            rt.core_mut().enable_motion_needs_cause();
        }
        rt.core_mut().enable_view_reads();
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 3300.0));
        if matches!(case, Case::PureWithUnhandledKey | Case::PureWithHandledKey) {
            rt.update(|_, tx| tx.focus("target", false));
        }
        for _ in 0..4 {
            let _ = rt.frame(1.0 / 60.0);
        }
        for _ in 0..8 {
            rt.core_mut().count_layout_echo(true, false);
        }
        assert!(!rt.core().layout_feedback_open());

        let _ = rt.state.custom_h.snap(1200.0);
        let anim1 = rt.frame(1.0 / 60.0);
        assert!(anim1 && rt.core().needs_commit());
        assert!(!rt.core().commit.dirty, "deferred scroll tell must stay separate from commit.dirty");
        let _ = rt.core_mut().take_commit_why();

        match case {
            Case::Pure => {}
            Case::PureWithUnhandledKey => rt.key(KeyEvent::from(Key::Escape)),
            Case::PureWithHandledKey => rt.key(KeyEvent::from(Key::Text("a".into()))),
            Case::CoalescedAnimated { .. } => rt.update(|s, tx| {
                s.open = true;
                tx.animated();
            }),
            Case::CoalescedPlain => rt.update(|s, _| s.open = true),
        }

        let anim2 = rt.frame(1.0 / 120.0);
        let why = rt.core_mut().take_commit_why();
        let opacity = |key| {
            rt.elements()
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(key))
                .expect("panel mounted")
                .opacity
        };
        assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("item-29")));
        assert_eq!(rt.core().scroll.tell_followups, 0);

        match case {
            Case::Pure => {
                assert_ne!(why & CommitWhy::INSTANT, 0, "pure deferred scroll tell must commit Instant");
                assert!(!anim2, "pure deferred scroll tell must settle without animating");
                assert_eq!(opacity("scroll-panel"), 1.0, "pure deferred scroll-tell panel must mount immediately");
            }
            Case::PureWithUnhandledKey => {
                assert_ne!(why & CommitWhy::ROUTE, 0, "queued key must trigger pre-route commit");
                assert_ne!(why & CommitWhy::INSTANT, 0, "pre-route pure deferred scroll tell must commit Instant");
                assert!(!anim2, "unhandled key must leave pure deferred scroll tell settled");
                assert_eq!(opacity("scroll-panel"), 1.0, "pre-route deferred scroll-tell panel must mount immediately");
                assert!(!rt.core().layout_feedback_open(), "pre-route pure deferred scroll tell must count echo");
            }
            Case::PureWithHandledKey => {
                assert_ne!(why & CommitWhy::ROUTE, 0, "queued key must trigger pre-route commit");
                assert_ne!(why & CommitWhy::INSTANT, 0, "pre-route pure deferred scroll tell must commit Instant");
                assert_eq!(opacity("scroll-panel"), 1.0, "pre-route deferred scroll-tell panel must mount immediately");
                assert!(anim2, "subsequent routed key commit must keep animating");
                assert!(opacity("open-panel") < 0.9, "routed key commit must not inherit Instant");
                assert!(rt.core().layout_feedback_open(), "handled key input must reopen feedback");
            }
            Case::CoalescedAnimated { .. } | Case::CoalescedPlain => {
                assert_eq!(why & CommitWhy::INSTANT, 0, "coalesced update must not be forced to Instant");
                assert!(anim2, "coalesced update must stay animating");
                assert!(opacity("open-panel") < 0.9, "coalesced update panel must animate in");
            }
        }
    }
}
