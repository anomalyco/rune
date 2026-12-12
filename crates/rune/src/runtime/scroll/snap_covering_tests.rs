use super::tests::{ItemCfg, LayoutKind, State, item_xy, off_x, off_y, run_frames, view, vp_id};
use super::*;
use crate::{
    Direction, Env, Key, KeyEvent, Mods, Runtime, ScrollSnapAlign, ScrollSnapStop, ScrollSnapType,
    WheelEvent,
};

#[test]
fn covering_range_and_snap_target_offset_geometry_and_edges() {
    let port = (0.0, 200.0);
    // Exact fit or smaller than snapport has no covering range.
    assert_eq!(covering_range(port, (0.0, 200.0), ScrollSnapAlign::Start, 600.0), None);
    assert_eq!(covering_range(port, (50.0, 150.0), ScrollSnapAlign::Center, 600.0), None);
    assert_eq!(covering_range(port, (0.0, 600.0), ScrollSnapAlign::None, 600.0), None);

    // Oversized area [200, 800] in 200pt snapport -> covering range [200, 600] for Start/Center/End.
    for align in [ScrollSnapAlign::Start, ScrollSnapAlign::Center, ScrollSnapAlign::End] {
        assert_eq!(covering_range(port, (200.0, 800.0), align, 800.0), Some((200.0, 600.0)));
    }

    // Clamping to [0, max]: partially before 0, partially past max, fully beyond max, and max = 0.
    assert_eq!(covering_range((20.0, 180.0), (0.0, 400.0), ScrollSnapAlign::Start, 500.0), Some((0.0, 220.0)));
    assert_eq!(covering_range(port, (200.0, 800.0), ScrollSnapAlign::Start, 500.0), Some((200.0, 500.0)));
    assert_eq!(covering_range(port, (700.0, 1300.0), ScrollSnapAlign::Start, 500.0), None);
    assert_eq!(covering_range(port, (0.0, 600.0), ScrollSnapAlign::Start, 0.0), None);

    // Collapsed snapport and non-finite inputs never produce a covering range.
    assert_eq!(covering_range((100.0, 100.0), (0.0, 400.0), ScrollSnapAlign::Start, 400.0), None);
    assert_eq!(covering_range(port, (f64::NAN, 600.0), ScrollSnapAlign::Start, 600.0), None);
    assert_eq!(covering_range(port, (0.0, f64::INFINITY), ScrollSnapAlign::Start, 600.0), None);

    // snap_target_offset: inside covering range stays at intended for Mandatory and Proximity;
    // outside clamps to nearest boundary for Mandatory and evaluates declared align for Proximity.
    let area = (200.0, 800.0);
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::Start, 800.0, 350.0, true), Some((350.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::Start, 800.0, 350.0, false), Some((350.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::Start, 800.0, 650.0, true), Some((600.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::Start, 800.0, 650.0, false), Some((200.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::End, 800.0, 150.0, true), Some((200.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::End, 800.0, 150.0, false), Some((600.0, Some((200.0, 600.0)))));
    assert_eq!(snap_target_offset(port, area, ScrollSnapAlign::Center, 800.0, f64::NAN, true), Some((400.0, Some((200.0, 600.0)))));

    // Padding shrinking snapport and margin outsetting/shrinking snap area.
    let view_r = [0.0, 0.0, 300.0, 200.0];
    let padded_port = axis_snapport(view_r, [20.0, 0.0, 30.0, 0.0], Flow::Ltr, false); // (20, 170), len 150
    let item_180 = axis_snap_area(view_r, [0.0, 100.0, 300.0, 280.0], [0.0; 4], Flow::Ltr, false);
    assert_eq!(covering_range(padded_port, item_180, ScrollSnapAlign::Start, 500.0), Some((80.0, 110.0)));
    let shrunk = axis_snap_area(view_r, [0.0, 100.0, 300.0, 320.0], [-40.0, 0.0, -40.0, 0.0], Flow::Ltr, false);
    assert_eq!(covering_range(padded_port, shrunk, ScrollSnapAlign::Start, 500.0), None);
    let outset = axis_snap_area(view_r, [0.0, 100.0, 300.0, 260.0], [20.0, 0.0, 20.0, 0.0], Flow::Ltr, false);
    assert_eq!(covering_range(port, outset, ScrollSnapAlign::Start, 500.0), None);
    assert_eq!(covering_range(padded_port, outset, ScrollSnapAlign::Start, 500.0), Some((60.0, 110.0)));

    // RTL horizontal covering range operates in inline-start coordinates.
    let rtl_port = axis_snapport(view_r, [0.0, 20.0, 0.0, 10.0], Flow::Rtl, true); // (20, 290), len 270
    let rtl_area = axis_snap_area(view_r, [-300.0, 0.0, 300.0, 200.0], [0.0; 4], Flow::Rtl, true); // (0, 600)
    assert_eq!(covering_range(rtl_port, rtl_area, ScrollSnapAlign::Start, 500.0), Some((0.0, 310.0)));
}

#[test]
fn vertical_mandatory_oversized_section_start_center_end_and_neighbor_snapping() {
    for align in [ScrollSnapAlign::Start, ScrollSnapAlign::Center, ScrollSnapAlign::End] {
        let s = State {
            kind: LayoutKind::Vertical,
            vp_w: 300.0,
            vp_h: 200.0,
            snap_type: ScrollSnapType::y_mandatory(),
            items: vec![
                ItemCfg::new("s0", 300.0, 200.0, align),
                ItemCfg::new("tall", 300.0, 600.0, align),
                ItemCfg::new("s2", 300.0, 200.0, align),
            ],
            ..State::default()
        };
        let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(off_y(&rt), 0.0, "align={align:?}");

        // Every offset inside tall's covering range [200, 600] settles in place without yanking.
        for target in [200.0, 260.0, 400.0, 585.0, 600.0] {
            rt.update(|_, tx| tx.scroll_to_y("vp", target));
            run_frames(&mut rt, 2);
            assert_eq!(off_y(&rt), f64::from(target), "align={align:?} target={target}");
            assert_eq!(rt.state.snaps.last().cloned(), Some(Some("tall".into())), "align={align:?}");
        }

        // Layout change while settled inside tall's covering range preserves the offset.
        rt.update(|_, tx| tx.scroll_to_y("vp", 350.0));
        run_frames(&mut rt, 2);
        rt.update(|st, _| st.trailing = 10.0);
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 350.0, "layout re-snap must not yank back to edge for align={align:?}");
        rt.update(|st, _| st.trailing = 0.0);
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 350.0, "restoring layout keeps covering offset for align={align:?}");

        // Landing outside tall snaps to the nearest boundary (200 or 600) or neighboring item (0 or 800).
        rt.update(|_, tx| tx.scroll_to_y("vp", 160.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 200.0, "align={align:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("tall".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 40.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 0.0, "align={align:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s0".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 640.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 600.0, "align={align:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("tall".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 760.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 800.0, "align={align:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));

        // Shrinking tall while settled near its bottom clamps smoothly to the new covering range.
        rt.update(|_, tx| tx.scroll_to_y("vp", 550.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 550.0);
        rt.update(|st, _| st.items[1].h = 500.0); // [200, 700] -> cov [200, 500]
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 500.0, "shrinking oversized section clamps to new end boundary");
    }
}

#[test]
fn horizontal_mandatory_oversized_section_ltr_and_rtl() {
    let s = State {
        kind: LayoutKind::Horizontal,
        vp_w: 200.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::x_mandatory(),
        items: vec![
            ItemCfg::new("s0", 200.0, 200.0, ScrollSnapAlign::Start),
            ItemCfg::new("wide", 600.0, 200.0, ScrollSnapAlign::Start),
            ItemCfg::new("s2", 200.0, 200.0, ScrollSnapAlign::Start),
        ],
        ..State::default()
    };
    let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let id = vp_id(&rt);

    // Programmatic and touch drags inside wide's [200, 600] covering range stay put without bounce.
    rt.update(|_, tx| tx.scroll_to_x("vp", 240.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_x(&rt), 240.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("wide".into())));

    let v = rt.touch_scroll_start(100.0, 100.0);
    rt.touch_scroll_pan(100.0, 100.0, true, v);
    rt.touch_scroll_move(id, -180.0); // 240 -> 420 (inside [200, 600])
    rt.touch_scroll_end(Some(id), 0.0);
    run_frames(&mut rt, 30);
    assert!((off_x(&rt) - 420.0).abs() < 1e-3, "got {}", off_x(&rt));

    // Drag slightly past wide's end boundary (630) and release -> snaps back to 600 (not 200!).
    let v = rt.touch_scroll_start(100.0, 100.0);
    rt.touch_scroll_pan(100.0, 100.0, true, v);
    rt.touch_scroll_move(id, -210.0); // 420 -> 630
    rt.touch_scroll_end(Some(id), 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 600.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("wide".into())));

    // Drag closer to s2 (740) and release -> snaps forward to 800 (s2).
    let v = rt.touch_scroll_start(100.0, 100.0);
    rt.touch_scroll_pan(100.0, 100.0, true, v);
    rt.touch_scroll_move(id, -140.0); // 600 -> 740
    rt.touch_scroll_end(Some(id), 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 800.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));

    // RTL horizontal oversized section covers its inline-start range [200, 600].
    let rtl = State {
        kind: LayoutKind::Horizontal,
        vp_w: 200.0,
        vp_h: 200.0,
        dir: Direction::Rtl,
        snap_type: ScrollSnapType::x_mandatory(),
        items: vec![
            ItemCfg::new("s0", 200.0, 200.0, ScrollSnapAlign::Start),
            ItemCfg::new("wide", 600.0, 200.0, ScrollSnapAlign::Start),
            ItemCfg::new("s2", 200.0, 200.0, ScrollSnapAlign::Start),
        ],
        ..State::default()
    };
    let mut rt_rtl = Runtime::new(rtl, view, (200.0, 200.0), Env::new(true, 1.0));
    rt_rtl.frame(0.0);
    rt_rtl.update(|_, tx| tx.scroll_to_x("vp", 380.0));
    run_frames(&mut rt_rtl, 2);
    assert_eq!(off_x(&rt_rtl), 380.0);
    rt_rtl.update(|_, tx| tx.scroll_to_x("vp", 640.0));
    run_frames(&mut rt_rtl, 2);
    assert_eq!(off_x(&rt_rtl), 600.0);
    rt_rtl.update(|_, tx| tx.scroll_to_x("vp", 760.0));
    run_frames(&mut rt_rtl, 2);
    assert_eq!(off_x(&rt_rtl), 800.0);
}

#[test]
fn mandatory_vs_proximity_oversized_section_behavior() {
    let make = |snap_type| State {
        kind: LayoutKind::Vertical,
        vp_w: 300.0,
        vp_h: 200.0, // proximity threshold = 66.67pt
        snap_type,
        items: vec![
            ItemCfg::new("s0", 300.0, 600.0, ScrollSnapAlign::Start),
            ItemCfg::new("s1", 300.0, 200.0, ScrollSnapAlign::Start),
        ],
        ..State::default()
    };

    // Proximity: inside [0, 400] stays put (even within 66.67pt of Start=0); outside [0, 400]
    // stays free until within 66.67pt of s1 (600), never creating a phantom magnet at 400.
    let mut rt_p = Runtime::new(make(ScrollSnapType::y_proximity()), view, (300.0, 200.0), Env::new(true, 1.0));
    rt_p.frame(0.0);
    rt_p.frame(1.0 / 60.0);

    rt_p.update(|_, tx| tx.scroll_to_y("vp", 30.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 30.0, "proximity must not yank back to 0 inside covering range");
    assert_eq!(rt_p.state.snaps.last().cloned(), Some(Some("s0".into())));

    rt_p.update(|_, tx| tx.scroll_to_y("vp", 250.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 250.0);
    assert_eq!(rt_p.state.snaps.last().cloned(), Some(Some("s0".into())));

    rt_p.update(|_, tx| tx.scroll_to_y("vp", 430.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 430.0, "proximity outside Start-aligned covering range stays free");
    assert_eq!(rt_p.state.snaps.last().cloned(), Some(None));

    rt_p.update(|_, tx| tx.scroll_to_y("vp", 560.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 600.0);
    assert_eq!(rt_p.state.snaps.last().cloned(), Some(Some("s1".into())));

    // Mandatory: 430 snaps back 30pt to s0's end covering boundary (400), not all the way to 0.
    let mut rt_m = Runtime::new(make(ScrollSnapType::y_mandatory()), view, (300.0, 200.0), Env::new(true, 1.0));
    rt_m.frame(0.0);
    rt_m.update(|_, tx| tx.scroll_to_y("vp", 430.0));
    run_frames(&mut rt_m, 2);
    assert_eq!(off_y(&rt_m), 400.0);
    rt_m.update(|_, tx| tx.scroll_to_y("vp", 560.0));
    run_frames(&mut rt_m, 2);
    assert_eq!(off_y(&rt_m), 600.0);
}

#[test]
fn directional_flings_steps_and_always_stop_entering_reading_and_exiting_covering_range() {
    let s = State {
        kind: LayoutKind::Vertical,
        vp_w: 300.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::y_mandatory(),
        focusable: true,
        items: vec![
            ItemCfg::new("s0", 300.0, 200.0, ScrollSnapAlign::Start),
            ItemCfg::new("tall", 300.0, 600.0, ScrollSnapAlign::Start),
            ItemCfg::new("s2", 300.0, 200.0, ScrollSnapAlign::Start),
        ],
        ..State::default()
    };
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("vp", false));
    rt.frame(1.0 / 60.0);

    // Forward fling from s0 (0) landing inside tall ([200, 600]): natural coast ~ 349.1pt.
    let exp_enter = fling_distance(700.0);
    rt.fling(100.0, 100.0, -700.0);
    run_frames(&mut rt, 90);
    assert!((off_y(&rt) - exp_enter).abs() < 0.25, "expected ~{exp_enter}, got {}", off_y(&rt));
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("tall".into())));

    // Small unphased direct wheel delta (< DIR_EPS) inside tall stays inside tall instead of jumping to s2.
    rt.update(|_, tx| tx.scroll_to_y("vp", 300.0));
    run_frames(&mut rt, 2);
    rt.wheel_event(WheelEvent::new(0.0, -0.1).at(100.0, 100.0).precise(true));
    run_frames(&mut rt, 30);
    assert!((off_y(&rt) - 300.1).abs() < 1e-2, "tiny wheel delta inside covering range got {}", off_y(&rt));

    // Forward fling inside tall landing slightly past cov_hi (600): snaps to boundary 600 (not 800).
    rt.update(|_, tx| tx.scroll_to_y("vp", 450.0));
    run_frames(&mut rt, 2);
    rt.fling(100.0, 100.0, -380.0); // 450 + ~189.3 = ~639.3 -> closer to 600 than 800
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 600.0);

    // Forward fling from the exit boundary 600 exits cleanly to s2 (800) instead of trapping at 600.
    rt.fling(100.0, 100.0, -200.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 800.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));

    // Backward fling from s2 (800) landing inside tall ([200, 600]): settles smoothly at ~450.9.
    let exp_back = 800.0 - fling_distance(700.0);
    rt.fling(100.0, 100.0, 700.0);
    run_frames(&mut rt, 90);
    assert!((off_y(&rt) - exp_back).abs() < 0.25, "expected ~{exp_back}, got {}", off_y(&rt));

    // Keyboard ArrowDown steps through tall and exits at 600 -> 800; ArrowUp reverses cleanly.
    rt.update(|_, tx| tx.scroll_to_y("vp", 560.0));
    run_frames(&mut rt, 2);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 600.0);
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 800.0);
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 600.0);

    rt.update(|_, tx| tx.scroll_to_y("vp", 200.0));
    run_frames(&mut rt, 2);
    rt.fling(100.0, 100.0, 200.0); // backward fling from top boundary 200 exits cleanly to s0 (0)
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 0.0);

    // ScrollSnapStop::Always on oversized tall arrests a fast skip at its entry edge (200 forward,
    // 600 backward) without trapping scrolling once inside tall.
    rt.update(|st, _| st.items[1].stop = ScrollSnapStop::Always);
    run_frames(&mut rt, 2);
    rt.fling(100.0, 100.0, -2400.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 200.0, "forward fast fling stops at Always entry edge");

    rt.fling(100.0, 100.0, -400.0); // already at 200 inside tall -> scrolls freely inside
    run_frames(&mut rt, 90);
    assert!(off_y(&rt) > 350.0 && off_y(&rt) < 450.0, "got {}", off_y(&rt));

    rt.fling(100.0, 100.0, -1200.0); // exits tall forward to s2 (800)
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 800.0);

    rt.fling(100.0, 100.0, 2400.0); // backward fast fling stops at Always bottom entry edge (600)
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 600.0, "backward fast fling stops at Always bottom edge");
}

#[test]
fn covering_range_with_scroll_padding_margin_and_2d_both() {
    // scroll_padding = [20, 0, 30, 0] shrinks 200pt viewport to 150pt snapport [20, 170].
    // - "a": [0, 200] -> cov [0, 30]
    // - "b": [200, 440] with margin [10, 0, 20, 0] -> area [190, 460] -> cov [170, 290]
    // - "c": [440, 660] with negative margin [-40, 0, -40, 0] -> area [480, 620] (140pt < 150pt) -> Start 460
    let mut b = ItemCfg::new("b", 300.0, 240.0, ScrollSnapAlign::Start);
    b.margin = [10.0, 0.0, 20.0, 0.0];
    let mut c = ItemCfg::new("c", 300.0, 220.0, ScrollSnapAlign::Start);
    c.margin = [-40.0, 0.0, -40.0, 0.0];
    let s = State {
        kind: LayoutKind::Vertical,
        vp_w: 300.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::y_mandatory(),
        padding: Some([20.0, 0.0, 30.0, 0.0]),
        items: vec![ItemCfg::new("a", 300.0, 200.0, ScrollSnapAlign::Start), b, c],
        ..State::default()
    };
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    // "a" covers [0, 30] due to scroll_padding even though item height == viewport height.
    rt.update(|_, tx| tx.scroll_to_y("vp", 15.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 15.0);
    rt.update(|_, tx| tx.scroll_to_y("vp", 50.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 30.0);

    // "b" covers [170, 290] accounting for both scroll_padding and scroll_snap_margin.
    for target in [170.0, 230.0, 290.0] {
        rt.update(|_, tx| tx.scroll_to_y("vp", target));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), f64::from(target));
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("b".into())));
    }

    // "c" has negative margin shrinking its snap area to 140pt (< 150pt snapport) -> point snap at 460.
    rt.update(|_, tx| tx.scroll_to_y("vp", 430.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 460.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c".into())));

    // 2D both_mandatory: oversized 500x500 cell covers [0, 300] x [0, 300] in 200x200 viewport.
    let col0 = vec![
        item_xy(Some("big"), 500.0, 500.0, ScrollSnapAlign::Start, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
        item_xy(Some("below"), 500.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
    ];
    let s2d = State {
        kind: LayoutKind::LaneCols,
        vp_w: 200.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::both_mandatory(),
        lanes: vec![col0],
        ..State::default()
    };
    let mut rt_2d = Runtime::new(s2d, view, (200.0, 200.0), Env::new(true, 1.0));
    rt_2d.frame(0.0);
    rt_2d.frame(1.0 / 60.0);
    rt_2d.update(|_, tx| tx.scroll_to_instant("vp", 150.0, 220.0));
    run_frames(&mut rt_2d, 2);
    assert_eq!((off_x(&rt_2d), off_y(&rt_2d)), (150.0, 220.0));
    assert_eq!(rt_2d.state.snaps.last().cloned(), Some(Some("big".into())));
}

#[test]
fn fling_distance_matches_programmatic_and_touch_stop_thresholds() {
    use crate::runtime::scroll::touch::{DEFAULT_END_COAST_VEL, TOUCH_END_COAST_VEL};

    // Programmatic/wheel/trackpad projection keeps the 1.0 pt/s stop threshold.
    assert_eq!(fling_distance(0.0), 0.0);
    assert_eq!(fling_distance(DEFAULT_END_COAST_VEL), 0.0);
    assert_eq!(fling_distance(-DEFAULT_END_COAST_VEL), 0.0);
    let expected_default = f64::from(700.0 - DEFAULT_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    assert!((fling_distance(700.0) - expected_default).abs() < 1e-6);
    assert!((fling_distance(-700.0) + expected_default).abs() < 1e-6);

    // Touchscreen projection stops at TOUCH_END_COAST_VEL (10.0 pt/s).
    assert_eq!(fling_distance_to(TOUCH_END_COAST_VEL, TOUCH_END_COAST_VEL), 0.0);
    assert_eq!(fling_distance_to(-TOUCH_END_COAST_VEL, TOUCH_END_COAST_VEL), 0.0);
    let expected_touch = f64::from(700.0 - TOUCH_END_COAST_VEL) / f64::from(SCROLL_DECAY);
    assert!((fling_distance_to(700.0, TOUCH_END_COAST_VEL) - expected_touch).abs() < 1e-6);
    assert!((fling_distance_to(-700.0, TOUCH_END_COAST_VEL) + expected_touch).abs() < 1e-6);
}
