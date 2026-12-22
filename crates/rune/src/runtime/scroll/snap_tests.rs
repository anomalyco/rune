use super::*;
use crate::el::{col, el, row};
use crate::{
    Direction, Env, GesturePhase, Key, KeyEvent, Mods, Runtime, ScrollSnapAlign, ScrollSnapAxis,
    ScrollSnapHandler, ScrollSnapStop, ScrollSnapType, ScrollSource, ScrollSpec, Spring, WheelEvent,
};
use std::cell::Cell;

// Single state type shared across runtime tests to avoid extra `Runtime<S>` monomorphisations.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LayoutKind {
    Vertical,
    Horizontal,
    Grid,
    Nested,
    LaneCols,
    LaneRows,
}

#[derive(Clone)]
pub(super) struct ItemCfg {
    pub(super) key: Option<String>,
    pub(super) w: f32,
    pub(super) h: f32,
    pub(super) align_x: ScrollSnapAlign,
    pub(super) align_y: ScrollSnapAlign,
    pub(super) stop: ScrollSnapStop,
    pub(super) margin: [f32; 4],
}

impl ItemCfg {
    pub(super) fn new(key: &str, w: f32, h: f32, align: ScrollSnapAlign) -> Self {
        Self {
            key: Some(key.to_string()),
            w,
            h,
            align_x: align,
            align_y: align,
            stop: ScrollSnapStop::Normal,
            margin: [0.0; 4],
        }
    }
}

pub(super) struct State {
    pub(super) kind: LayoutKind,
    pub(super) vp_w: f32,
    pub(super) vp_h: f32,
    pub(super) snap_type: ScrollSnapType,
    pub(super) inner_snap_type: ScrollSnapType,
    pub(super) padding: Option<[f32; 4]>,
    pub(super) legacy_margin: f32,
    pub(super) dir: Direction,
    pub(super) x_wheel: bool,
    pub(super) focusable: bool,
    pub(super) items: Vec<ItemCfg>,
    pub(super) lanes: Vec<Vec<ItemCfg>>,
    pub(super) trailing: f32,
    pub(super) rebuild_on_snap: bool,
    pub(super) use_erased_handler: bool,
    pub(super) erased_handler: Option<ScrollSnapHandler>,
    pub(super) snaps: Vec<Option<String>>,
    pub(super) sources: Rc<std::cell::RefCell<Vec<ScrollSource>>>,
    pub(super) builds: Cell<usize>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            kind: LayoutKind::Vertical,
            vp_w: 300.0,
            vp_h: 200.0,
            snap_type: ScrollSnapType::None,
            inner_snap_type: ScrollSnapType::None,
            padding: None,
            legacy_margin: 0.0,
            dir: Direction::Ltr,
            x_wheel: false,
            focusable: false,
            items: Vec::new(),
            lanes: Vec::new(),
            trailing: 0.0,
            rebuild_on_snap: false,
            use_erased_handler: false,
            erased_handler: None,
            snaps: Vec::new(),
            sources: Rc::new(std::cell::RefCell::new(Vec::new())),
            builds: Cell::new(0),
        }
    }
}

fn build_item(it: &ItemCfg) -> El {
    let mut node = el().w(it.w).h(it.h);
    if let Some(k) = &it.key {
        node = node.key(k.as_str());
    }
    if it.align_x != ScrollSnapAlign::None || it.align_y != ScrollSnapAlign::None {
        if it.align_x == it.align_y {
            node = node.scroll_snap_align(it.align_x);
        } else {
            node = node.scroll_snap_align_xy(it.align_x, it.align_y);
        }
    }
    if it.stop != ScrollSnapStop::Normal {
        node = node.scroll_snap_stop(it.stop);
    }
    if it.margin != [0.0; 4] {
        node = node.scroll_snap_margin_sides(it.margin);
    }
    node
}

pub(super) fn view(s: &State, _: &mut Cx<State>) -> El {
    s.builds.set(s.builds.get() + 1);
    let mut vp = col().key("vp").size(s.vp_w, s.vp_h).dir(s.dir);
    vp = match s.kind {
        LayoutKind::Vertical => vp.scroll(ScrollSpec { stick_bottom: false }),
        LayoutKind::Horizontal | LayoutKind::Nested => vp.scroll_x().scroll_x_wheel(s.x_wheel),
        LayoutKind::Grid | LayoutKind::LaneCols | LayoutKind::LaneRows => vp.scroll_xy(),
    };
    if s.focusable {
        vp = vp.focusable(true);
    }
    if s.legacy_margin > 0.0 {
        vp = vp.scroll_margin(s.legacy_margin);
    }
    if let Some(pad) = s.padding {
        vp = vp.scroll_padding_sides(pad);
    }
    if s.snap_type.is_active() {
        vp = vp.scroll_snap_type(s.snap_type);
    }
    let sources = Rc::clone(&s.sources);
    vp = vp.on_scroll_offset(move |pos| {
        if pos.source != ScrollSource::None {
            sources.borrow_mut().push(pos.source);
        }
    });
    if s.use_erased_handler {
        if let Some(h) = &s.erased_handler {
            vp = vp.on_scroll_snap_handler(h.clone());
        }
    } else if s.snap_type.is_active() {
        let rebuild = s.rebuild_on_snap;
        vp = vp.on_scroll_snap_if(move |st: &mut State, key| {
            st.snaps.push(key.map(str::to_string));
            rebuild
        });
    }

    match s.kind {
        LayoutKind::Vertical => {
            let mut stack = col().w_full();
            for it in &s.items {
                stack = stack.child(build_item(it));
            }
            if s.trailing > 0.0 {
                stack = stack.child(el().w_full().h(s.trailing));
            }
            vp = vp.child(stack);
        }
        LayoutKind::Horizontal => {
            let mut strip = row().h_full();
            for it in &s.items {
                strip = strip.child(build_item(it));
            }
            if s.trailing > 0.0 {
                strip = strip.child(el().w(s.trailing).h_full());
            }
            vp = vp.child(strip);
        }
        LayoutKind::Grid => {
            // 3x3 grid of 200x200 cells keyed c{col}{row}.
            let mut grid = col();
            for r in 0..3 {
                let mut line = row();
                for c in 0..3 {
                    let cell = el()
                        .key(format!("c{c}{r}"))
                        .size(200.0, 200.0)
                        .scroll_snap_align_xy(ScrollSnapAlign::Start, ScrollSnapAlign::Start);
                    line = line.child(cell);
                }
                grid = grid.child(line);
            }
            vp = vp.child(grid);
        }
        LayoutKind::Nested => {
            // Horizontal pager of 3 pages, each a vertical scroller with its own snap items.
            let mut strip = row().h_full();
            for p in 0..3 {
                let mut inner_col = col().w_full();
                for r in 0..4 {
                    inner_col = inner_col.child(
                        el().key(format!("p{p}_r{r}"))
                            .w_full()
                            .h(100.0)
                            .scroll_snap_align(ScrollSnapAlign::Start),
                    );
                }
                let mut page = col()
                    .key(format!("page{p}"))
                    .size(s.vp_w, s.vp_h)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .scroll_snap_align(ScrollSnapAlign::Start)
                    .child(inner_col);
                if s.inner_snap_type.is_active() {
                    page = page.scroll_snap_type(s.inner_snap_type);
                }
                strip = strip.child(page);
            }
            vp = vp.child(strip);
        }
        LayoutKind::LaneCols => {
            let total_w: f32 = s.lanes.iter().map(|lane| lane.first().map_or(0.0, |it| it.w)).sum();
            let max_h: f32 = s.lanes.iter().map(|lane| lane.iter().map(|it| it.h).sum::<f32>()).fold(0.0, f32::max);
            let mut board = row().w(total_w).h(max_h);
            for lane in &s.lanes {
                let lane_w = lane.first().map_or(0.0, |it| it.w);
                let lane_h: f32 = lane.iter().map(|it| it.h).sum();
                let mut stack = col().w(lane_w).h(lane_h);
                for it in lane {
                    stack = stack.child(build_item(it));
                }
                board = board.child(stack);
            }
            vp = vp.child(board);
        }
        LayoutKind::LaneRows => {
            let max_w: f32 = s.lanes.iter().map(|lane| lane.iter().map(|it| it.w).sum::<f32>()).fold(0.0, f32::max);
            let total_h: f32 = s.lanes.iter().map(|lane| lane.first().map_or(0.0, |it| it.h)).sum();
            let mut board = col().w(max_w).h(total_h);
            for lane in &s.lanes {
                let lane_w: f32 = lane.iter().map(|it| it.w).sum();
                let lane_h = lane.first().map_or(0.0, |it| it.h);
                let mut strip = row().w(lane_w).h(lane_h);
                for it in lane {
                    strip = strip.child(build_item(it));
                }
                board = board.child(strip);
            }
            vp = vp.child(board);
        }
    }
    col().w_full().h_full().child(vp)
}

pub(super) fn vp_id(rt: &Runtime<State>) -> NodeId {
    node_id(rt, "vp")
}

fn node_id(rt: &Runtime<State>, key: &str) -> NodeId {
    rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).expect("key present").id
}

pub(super) fn off_y(rt: &Runtime<State>) -> f64 {
    rt.scroll.scrolls[&vp_id(rt)].offset
}

pub(super) fn off_x(rt: &Runtime<State>) -> f64 {
    rt.scroll.scrolls[&vp_id(rt)].x.offset
}

pub(super) fn run_frames(rt: &mut Runtime<State>, n: usize) {
    for _ in 0..n {
        rt.frame(1.0 / 60.0);
    }
}

fn vertical_state(snap_type: ScrollSnapType, count: usize, item_h: f32, align: ScrollSnapAlign) -> State {
    let items = (0..count)
        .map(|i| ItemCfg::new(&format!("s{i}"), 300.0, item_h, align))
        .collect();
    State { kind: LayoutKind::Vertical, vp_w: 300.0, vp_h: 200.0, snap_type, items, ..State::default() }
}

fn horizontal_state(snap_type: ScrollSnapType, count: usize, item_w: f32, align: ScrollSnapAlign) -> State {
    let items = (0..count)
        .map(|i| ItemCfg::new(&format!("s{i}"), item_w, 200.0, align))
        .collect();
    State { kind: LayoutKind::Horizontal, vp_w: 300.0, vp_h: 200.0, snap_type, items, ..State::default() }
}

#[test]
fn sizes_and_cold_storage_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert_eq!(ScrollSnapType::Mandatory(ScrollSnapAxis::X), ScrollSnapType::x_mandatory());
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);

    // ScrollSpec remains literal-constructible and Copy.
    let spec = ScrollSpec { stick_bottom: false };
    let copy: ScrollSpec = spec;
    assert_eq!(spec, copy);

    // Plain element never allocates ElCold.
    let plain = el();
    assert!(plain.cold.get().is_none());

    // Setting and clearing defaults keeps scroll_snap None.
    let cleared = el()
        .scroll_snap_type(ScrollSnapType::y_mandatory())
        .scroll_snap_type(ScrollSnapType::None);
    assert!(cleared.cold.scroll_snap.is_none());

    // Non-finite padding clamps to 0.0; negative margin is preserved.
    let padded = el()
        .scroll_padding_sides([-5.0, f32::NAN, f32::INFINITY, 12.0])
        .scroll_snap_margin_sides([-8.0, f32::NEG_INFINITY, 14.0, -0.0]);
    let s = padded.cold.scroll_snap.as_deref().expect("cold snap");
    assert_eq!(s.padding, Some([0.0, 0.0, 0.0, 12.0]));
    assert_eq!(s.margin, [-8.0, 0.0, 14.0, 0.0]);
    assert!(s.margin[3].is_sign_positive());
}

#[test]
fn pure_snap_geometry_start_center_end_padding_margin_rtl_and_clamping() {
    let view = [10.0, 20.0, 310.0, 220.0]; // 300x200
    let pad = [20.0, 15.0, 10.0, 25.0]; // [top, right, bottom, left]

    // Vertical snapport: [20, 190], center = 105.
    let py = axis_snapport(view, pad, Flow::Ltr, false);
    assert_eq!(py, (20.0, 190.0));
    let item = [10.0, 220.0, 310.0, 320.0]; // relative y = [200, 300]
    let ay = axis_snap_area(view, item, [10.0, 0.0, 5.0, 0.0], Flow::Ltr, false);
    assert_eq!(ay, (190.0, 305.0));
    assert_eq!(align_offset(py, ay, ScrollSnapAlign::Start, 500.0), Some(170.0));
    assert_eq!(align_offset(py, ay, ScrollSnapAlign::Center, 500.0), Some(142.5));
    assert_eq!(align_offset(py, ay, ScrollSnapAlign::End, 500.0), Some(115.0));
    // Clamping to [0, max].
    assert_eq!(align_offset(py, ay, ScrollSnapAlign::Start, 120.0), Some(120.0));
    assert_eq!(align_offset(py, (0.0, 10.0), ScrollSnapAlign::Start, 120.0), Some(0.0));

    // Negative scroll_snap_margin shrinks snap area.
    let shrunk = axis_snap_area(view, item, [-10.0, 0.0, -20.0, 0.0], Flow::Ltr, false);
    assert_eq!(shrunk, (210.0, 280.0));
    assert_eq!(align_offset(py, shrunk, ScrollSnapAlign::Start, 500.0), Some(190.0));

    // Inverted padding collapses to midpoint without panicking or inverting.
    let collapsed = axis_snapport(view, [150.0, 0.0, 150.0, 0.0], Flow::Ltr, false);
    assert_eq!(collapsed, (100.0, 100.0));
    assert_eq!(proximity_threshold(ScrollSnapType::y_proximity(), collapsed), 0.0);

    // RTL horizontal: start is right edge (`view[2] = 310`), pad_start = pad[1] = 15.
    let px_rtl = axis_snapport(view, pad, Flow::Rtl, true);
    assert_eq!(px_rtl, (15.0, 275.0));
    let rtl_item = [110.0, 20.0, 210.0, 120.0]; // 100pt inset from right edge
    let ax_rtl = axis_snap_area(view, rtl_item, [0.0, 5.0, 0.0, 10.0], Flow::Rtl, true);
    assert_eq!(ax_rtl, (95.0, 210.0));
    assert_eq!(align_offset(px_rtl, ax_rtl, ScrollSnapAlign::Start, 500.0), Some(80.0));

    // Proximity caps at 200 pt.
    assert!((proximity_threshold(ScrollSnapType::y_proximity(), (0.0, 300.0)) - 100.0).abs() < 1e-6);
    assert_eq!(proximity_threshold(ScrollSnapType::y_proximity(), (0.0, 1200.0)), 200.0);
    assert_eq!(proximity_threshold(ScrollSnapType::y_mandatory(), (0.0, 300.0)), f64::INFINITY);
}

#[test]
fn vertical_mandatory_and_proximity_programmatic_snap() {
    // Mandatory: 4 items x 200pt (offsets 0, 200, 400, 600), max = 600.
    let mut rt = Runtime::new(
        vertical_state(ScrollSnapType::y_mandatory(), 4, 200.0, ScrollSnapAlign::Start),
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 0.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    // Closer to 200 -> snaps to 200 (s1).
    rt.update(|_, tx| tx.scroll_to_y("vp", 140.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 200.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into()), Some("s1".into())]);

    // Animated programmatic glide lands on snapped target 400 (s2) without reporting s1 again.
    rt.update(|_, tx| tx.scroll_to_with("vp", 0.0, 430.0, Spring::new(0.2, 0.0)));
    run_frames(&mut rt, 60);
    assert!((off_y(&rt) - 400.0).abs() < 0.2, "got {}", off_y(&rt));
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s2".into())));

    // Clamp above max -> snaps to 600 (s3).
    rt.update(|_, tx| tx.scroll_to_y("vp", 9999.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 600.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s3".into())));

    // Proximity: 300pt viewport (threshold = 100pt), 3 items x 400pt (offsets 0, 400, 800).
    let mut prox = vertical_state(ScrollSnapType::y_proximity(), 3, 400.0, ScrollSnapAlign::Start);
    prox.vp_h = 300.0;
    let mut rt_p = Runtime::new(prox, view, (300.0, 300.0), Env::new(true, 1.0));
    rt_p.frame(0.0);
    rt_p.frame(1.0 / 60.0);
    assert_eq!(rt_p.state.snaps, vec![Some("s0".into())]);

    // Offset 200 is 200pt from both 0 and 400 (> 100pt threshold) -> stays at 200, reports None.
    rt_p.update(|_, tx| tx.scroll_to_y("vp", 200.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 200.0);
    assert_eq!(rt_p.state.snaps, vec![Some("s0".into()), None]);

    // Offset 340 is 60pt from 400 (<= 100pt threshold) -> snaps to 400 (s1).
    rt_p.update(|_, tx| tx.scroll_to_y("vp", 340.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 400.0);
    assert_eq!(rt_p.state.snaps, vec![Some("s0".into()), None, Some("s1".into())]);
}

#[test]
fn alignment_center_end_padding_margin_and_legacy_margin_fallback() {
    // Center alignment: 200pt viewport, 4 items x 100pt (centers 50, 150, 250, 350 -> raw -50, 50, 150, 250, max = 200).
    let mut rt_c = Runtime::new(
        vertical_state(ScrollSnapType::y_mandatory(), 4, 100.0, ScrollSnapAlign::Center),
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_c.frame(0.0);
    assert_eq!(off_y(&rt_c), 0.0); // s0 raw -50 clamped to 0
    rt_c.update(|_, tx| tx.scroll_to_y("vp", 40.0));
    rt_c.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_c), 50.0); // s1 centered
    rt_c.update(|_, tx| tx.scroll_to_y("vp", 160.0));
    rt_c.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_c), 150.0); // s2 centered
    rt_c.update(|_, tx| tx.scroll_to_y("vp", 190.0));
    rt_c.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_c), 200.0); // s3 raw 250 clamped to max 200

    // End alignment with scroll_padding fallback to El::scroll_margin.
    let mut s_fb = vertical_state(ScrollSnapType::y_mandatory(), 4, 100.0, ScrollSnapAlign::Start);
    s_fb.legacy_margin = 20.0;
    s_fb.items[1].margin = [10.0, 0.0, 0.0, 0.0]; // top outset 10 -> snap offset = (100 - 10) - 20 = 70
    let mut rt_fb = Runtime::new(s_fb, view, (300.0, 200.0), Env::new(true, 1.0));
    rt_fb.frame(0.0);
    rt_fb.update(|_, tx| tx.scroll_to_y("vp", 80.0));
    rt_fb.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_fb), 70.0);

    // Explicit scroll_padding(0.0) overrides legacy scroll_margin(20.0) -> (100 - 10) - 0 = 90.
    rt_fb.update(|st, _| st.padding = Some([0.0; 4]));
    rt_fb.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_fb), 90.0);

    // End alignment: item 2 is [200, 300], bottom padding 16 -> port_end = 184 -> offset = 300 - 184 = 116.
    let mut s_end = vertical_state(ScrollSnapType::y_mandatory(), 4, 100.0, ScrollSnapAlign::End);
    s_end.padding = Some([0.0, 0.0, 16.0, 0.0]);
    let mut rt_e = Runtime::new(s_end, view, (300.0, 200.0), Env::new(true, 1.0));
    rt_e.frame(0.0);
    rt_e.update(|_, tx| tx.scroll_to_y("vp", 120.0));
    rt_e.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt_e), 116.0);
}

#[test]
fn fling_lands_directly_on_snap_target_monotonically_without_double_bounce() {
    let mut rt = Runtime::new(
        vertical_state(ScrollSnapType::y_mandatory(), 5, 200.0, ScrollSnapAlign::Start),
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.state.snaps.clear();
    rt.state.sources.borrow_mut().clear();

    // Fling forward (negative velocity moves content up -> offset increases).
    // Natural coast distance ~ 800 / 2.002 ≈ 400pt -> lands directly on s2 (400.0).
    rt.fling(100.0, 100.0, -800.0);
    assert!(matches!(rt.scroll.scrolls[&vp_id(&rt)].mode, ScrollMode::Glide { to: GlideTo::Snap(400.0), .. }));

    let mut prev = 0.0;
    let mut saw_mid_snap = false;
    for _ in 0..90 {
        let moving = rt.frame(1.0 / 60.0);
        let cur = off_y(&rt);
        assert!(cur >= prev - 1e-4, "must never double-bounce backward: {prev} -> {cur}");
        assert!(cur <= 400.0 + 1e-3, "must never overshoot target 400.0: {cur}");
        if moving && cur < 399.0 && !rt.state.snaps.is_empty() {
            saw_mid_snap = true;
        }
        prev = cur;
    }
    assert!(!saw_mid_snap, "on_scroll_snap must not fire mid-glide across s1");
    assert_eq!(off_y(&rt), 400.0);
    assert_eq!(rt.state.snaps, vec![Some("s2".into())], "reports s2 exactly once on settle");
    assert!(rt.state.sources.borrow().contains(&ScrollSource::Momentum));
}

#[test]
fn scroll_snap_stop_always_blocks_skipping_past_item_in_mandatory_and_proximity() {
    let mut s = vertical_state(ScrollSnapType::y_mandatory(), 5, 200.0, ScrollSnapAlign::Start);
    s.items[1].stop = ScrollSnapStop::Always;
    s.items[3].stop = ScrollSnapStop::Always;
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Huge forward fling from s0 (0) would reach s4 (800), must stop at s1 (200).
    rt.fling(100.0, 100.0, -2400.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 200.0);

    // Starting ON s1 (Always) must NOT trap the user; fast fling stops at s3 (600).
    rt.fling(100.0, 100.0, -2400.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 600.0);

    // Backward fling from s3 (600) must stop at s1 (200).
    rt.fling(100.0, 100.0, 2400.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 200.0);

    // Multi-page Tx::scroll_page forward from 0 also stops at Always item s1 (200).
    rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.scroll_page("vp", 4));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 200.0);

    // Proximity mode: crossing an Always item still catches it.
    let mut sp = vertical_state(ScrollSnapType::y_proximity(), 4, 300.0, ScrollSnapAlign::Start);
    sp.vp_h = 200.0; // proximity ~ 66.7pt
    sp.items[1].stop = ScrollSnapStop::Always;
    let mut rt_p = Runtime::new(sp, view, (300.0, 200.0), Env::new(true, 1.0));
    rt_p.frame(0.0);
    // Natural distance ~ 900 / 2.002 ≈ 450pt (not near 300 or 600), but crosses 300 (Always)!
    rt_p.fling(100.0, 100.0, -900.0);
    run_frames(&mut rt_p, 90);
    assert_eq!(off_y(&rt_p), 300.0);
}

#[test]
fn horizontal_ltr_rtl_wheel_and_fling_xy() {
    let mut s = horizontal_state(ScrollSnapType::x_mandatory(), 4, 300.0, ScrollSnapAlign::Start);
    s.x_wheel = true;
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.snaps, vec![Some("s0".into())]);

    // Single vertical notched mouse wheel on scroll_x_wheel strip advances one slide to s1 (300).
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 100.0).notch(true));
    run_frames(&mut rt, 30);
    assert_eq!(off_x(&rt), 300.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s1".into())));

    // Horizontal fling_xy advances directly to s3 (900) monotonically.
    rt.fling_xy(150.0, 100.0, -1200.0, 0.0);
    let mut prev = off_x(&rt);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
        let cur = off_x(&rt);
        assert!(cur >= prev - 1e-4 && cur <= 900.0 + 1e-3);
        prev = cur;
    }
    assert_eq!(off_x(&rt), 900.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("s3".into())));

    // RTL horizontal carousel snaps by inline-start offset.
    let mut rtl = horizontal_state(ScrollSnapType::x_mandatory(), 3, 300.0, ScrollSnapAlign::Start);
    rtl.dir = Direction::Rtl;
    let mut rt_rtl = Runtime::new(rtl, view, (300.0, 200.0), Env::new(true, 1.0));
    rt_rtl.frame(0.0);
    rt_rtl.update(|_, tx| tx.scroll_to_x("vp", 260.0));
    run_frames(&mut rt_rtl, 2);
    assert_eq!(off_x(&rt_rtl), 300.0);
}

#[test]
fn two_axis_both_grid_snaps_and_reports_exact_cell_key() {
    let s = State {
        kind: LayoutKind::Grid,
        vp_w: 200.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::both_mandatory(),
        ..State::default()
    };
    let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.snaps, vec![Some("c00".into())]);

    rt.update(|_, tx| tx.scroll_to_instant("vp", 230.0, 380.0));
    run_frames(&mut rt, 2);
    assert_eq!((off_x(&rt), off_y(&rt)), (200.0, 400.0));
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c12".into())));
}

#[test]
fn touch_drag_release_and_overscroll_and_mid_snap_catch() {
    let mut rt = Runtime::new(
        horizontal_state(ScrollSnapType::x_mandatory(), 4, 300.0, ScrollSnapAlign::Start),
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let id = vp_id(&rt);

    // Drag 80pt (< half of 300) and drop with zero velocity -> glides back to 0.
    let v = rt.touch_scroll_start(150.0, 100.0);
    rt.touch_scroll_pan(150.0, 100.0, true, v);
    rt.touch_scroll_move(id, -80.0);
    rt.frame(1.0 / 60.0);
    assert!((off_x(&rt) - 80.0).abs() < 1e-3, "must NOT snap while finger holds it");
    rt.touch_scroll_end(Some(id), 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 0.0);

    // Drag 190pt (> half of 300) and drop with zero velocity -> snaps forward to 300.
    let v = rt.touch_scroll_start(150.0, 100.0);
    rt.touch_scroll_pan(150.0, 100.0, true, v);
    rt.touch_scroll_move(id, -190.0);
    rt.touch_scroll_end(Some(id), 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 300.0);

    // Flick forward and catch mid-glide with a new touch down -> glide stops immediately.
    let v = rt.touch_scroll_start(150.0, 100.0);
    rt.touch_scroll_pan(150.0, 100.0, true, v);
    rt.touch_scroll_move(id, -20.0);
    rt.touch_scroll_end(Some(id), -600.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.scroll.scrolls[&id].x.motion, XMotion::Glide { snap: true, .. }));
    rt.touch_scroll_start(150.0, 100.0);
    assert_eq!(rt.scroll.scrolls[&id].x.motion, XMotion::Rest);
}

#[test]
fn phased_trackpad_waits_for_wheel_ended_and_synthesized_zero_velocity_snaps() {
    let mut rt = Runtime::new(
        vertical_state(ScrollSnapType::y_mandatory(), 4, 200.0, ScrollSnapAlign::Start),
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);

    // OS-phased deltas stay unsnapped while fingers are down.
    rt.wheel_began();
    rt.wheel_event(WheelEvent::new(0.0, -70.0).at(100.0, 100.0).precise(true).phase(GesturePhase::Moved));
    rt.frame(1.0 / 60.0);
    assert!((off_y(&rt) - 70.0).abs() < 1e-3);
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(100.0, 100.0).precise(true).phase(GesturePhase::Moved));
    rt.frame(1.0 / 60.0);
    assert!((off_y(&rt) - 130.0).abs() < 1e-3);

    // Lifting fingers (wheel_ended) glides smoothly to nearest snap target (200).
    rt.wheel_ended();
    run_frames(&mut rt, 90);
    assert_eq!(off_y(&rt), 200.0);
}

#[test]
fn keyboard_scroll_and_resize_resnap_and_nested_isolation() {
    let mut s = vertical_state(ScrollSnapType::y_mandatory(), 4, 200.0, ScrollSnapAlign::Start);
    s.focusable = true;
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("vp", false));
    rt.frame(1.0 / 60.0);

    // ArrowDown (40pt line) steps cleanly to next snap point s1 (200), not stuck at 0.
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 200.0);

    rt.key(KeyEvent { key: Key::End, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 600.0);

    rt.key(KeyEvent { key: Key::Home, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 0.0);

    // Resize re-snap: scroll to s2 (400), then resize every item from 200pt to 350pt and viewport
    // to 350pt -> s2 stays synchronously anchored at 700.0 in the same frame!
    rt.update(|_, tx| tx.scroll_to_y("vp", 400.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 400.0);
    rt.update(|st, _| {
        st.vp_h = 350.0;
        for it in &mut st.items {
            it.h = 350.0;
        }
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 700.0, "Mandatory resize keeps previously snapped item s2 aligned");

    // Nested isolation: vertical snap scrollers inside horizontal snap pager.
    let nested = State {
        kind: LayoutKind::Nested,
        vp_w: 300.0,
        vp_h: 200.0,
        snap_type: ScrollSnapType::x_mandatory(),
        inner_snap_type: ScrollSnapType::y_mandatory(),
        ..State::default()
    };
    let mut rt_n = Runtime::new(nested, view, (300.0, 200.0), Env::new(true, 1.0));
    rt_n.frame(0.0);
    rt_n.frame(1.0 / 60.0);
    assert_eq!(rt_n.state.snaps, vec![Some("page0".into())]);
    // Outer horizontal snaps to page1 (300), never picking an inner p0_r* row.
    rt_n.update(|_, tx| tx.scroll_to_x("vp", 220.0));
    run_frames(&mut rt_n, 2);
    assert_eq!(off_x(&rt_n), 300.0);
    assert_eq!(rt_n.state.snaps.last().cloned(), Some(Some("page1".into())));
    // Inner vertical page1 snaps independently to p1_r1 (100).
    rt_n.update(|_, tx| tx.scroll_to_y("page1", 75.0));
    rt_n.frame(1.0 / 60.0);
    assert_eq!(rt_n.scroll.scrolls[&node_id(&rt_n, "page1")].offset, 100.0);
}

#[test]
fn erased_handler_and_if_rebuild_suppression_and_reduced_motion() {
    let seen = Rc::new(std::cell::RefCell::new(Vec::<Option<String>>::new()));
    let seen_c = Rc::clone(&seen);
    let h = ScrollSnapHandler::any(move |k| {
        seen_c.borrow_mut().push(k.map(str::to_string));
        false
    });
    let h_clone = h.clone();
    assert!(h.ptr_eq(&h_clone));

    let mut s = vertical_state(ScrollSnapType::y_mandatory(), 3, 200.0, ScrollSnapAlign::Start);
    s.use_erased_handler = true;
    s.erased_handler = Some(h);
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(*seen.borrow(), vec![Some("s0".into())]);
    let builds_after_init = rt.state.builds.get();

    // Reduced motion lands fling immediately in one shot without extra view rebuilds (handler returns false).
    rt.reduced_motion = true;
    rt.fling(100.0, 100.0, -400.0);
    assert_eq!(off_y(&rt), 200.0);
    run_frames(&mut rt, 3);
    assert_eq!(*seen.borrow(), vec![Some("s0".into()), Some("s1".into())]);
    assert_eq!(rt.state.builds.get(), builds_after_init, "returning false skips view rebuilds");
}

#[test]
fn non_snap_scroller_is_unchanged_and_has_zero_snap_list_entries() {
    let s = vertical_state(ScrollSnapType::None, 4, 200.0, ScrollSnapAlign::None);
    let mut rt = Runtime::new(s, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core_mut().node_lists().scroll_snaps.is_empty(), "non-snap viewport excluded from scroll_snaps");
    assert!(rt.tree.walk_nodes().all(|(_, n)| n.cold.get().and_then(|c| c.scroll_snap.as_ref()).is_none()));

    // Programmatic scroll stops at exact arbitrary offset 137.0 without snapping.
    rt.update(|_, tx| tx.scroll_to_y("vp", 137.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(off_y(&rt), 137.0);

    // Fling enters plain exponential Momentum (not GlideTo::Snap).
    rt.fling(100.0, 100.0, -300.0);
    assert!(matches!(rt.scroll.scrolls[&vp_id(&rt)].mode, ScrollMode::Momentum { .. }));
    run_frames(&mut rt, 5);
    assert!(off_y(&rt) > 137.0);
}

pub(super) fn item_xy(key: Option<&str>, w: f32, h: f32, align_x: ScrollSnapAlign, align_y: ScrollSnapAlign, stop: ScrollSnapStop) -> ItemCfg {
    ItemCfg { key: key.map(str::to_string), w, h, align_x, align_y, stop, margin: [0.0; 4] }
}

#[test]
fn cross_overlaps_filters_adjacent_and_offscreen_lanes_and_handles_edges() {
    let port = (0.0, 200.0);
    assert!(cross_overlaps(port, 0.0, (0.0, 200.0)));
    assert!(cross_overlaps(port, 0.0, (150.0, 350.0)));
    assert!(cross_overlaps(port, 0.0, (199.0, 399.0)));
    assert!(cross_overlaps(port, 100.0, (0.0, 600.0)));

    // Adjacent grid lanes touching at a shared boundary (including sub-TIE_EPS rounding noise).
    assert!(!cross_overlaps(port, 0.0, (200.0, 400.0)));
    assert!(!cross_overlaps(port, 0.0, (199.9995, 400.0)));
    assert!(!cross_overlaps(port, 200.0, (0.0, 200.0)));
    assert!(cross_overlaps(port, 200.0, (200.0, 400.0)));
    assert!(!cross_overlaps(port, 400.0, (0.0, 200.0)));
    assert!(!cross_overlaps(port, 0.0, (400.0, 600.0)));

    // Padded snapport excludes items lying solely inside scroll_padding insets.
    let padded = (20.0, 180.0);
    assert!(!cross_overlaps(padded, 0.0, (0.0, 20.0)));
    assert!(!cross_overlaps(padded, 0.0, (180.0, 380.0)));
    assert!(cross_overlaps(padded, 0.0, (170.0, 380.0)));

    // Zero-extent snap areas, collapsed snapports, and non-finite inputs.
    assert!(cross_overlaps(port, 0.0, (100.0, 100.0)));
    assert!(!cross_overlaps(port, 0.0, (200.0, 200.0)));
    assert!(!cross_overlaps(port, 0.0, (300.0, 300.0)));
    assert!(cross_overlaps((100.0, 100.0), 0.0, (0.0, 200.0)));
    assert!(!cross_overlaps((100.0, 100.0), 0.0, (200.0, 400.0)));
    assert!(!cross_overlaps(port, 0.0, (f64::NAN, 100.0)));
    assert!(!cross_overlaps(port, f64::NAN, (0.0, 200.0)));
}

#[test]
fn scroll_xy_vertical_snap_ignores_offscreen_columns_and_always_stops() {
    for snap_type in [ScrollSnapType::both_mandatory(), ScrollSnapType::y_mandatory()] {
        let ax = if snap_type.snaps_x() { ScrollSnapAlign::Start } else { ScrollSnapAlign::None };
        let col0 = vec![
            item_xy(Some("c0_0"), 200.0, 200.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
            item_xy(Some("c0_1"), 200.0, 200.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
            item_xy(Some("c0_2"), 200.0, 200.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
        ];
        // Offscreen column 1 (x = [200, 400]) has an Always stop at y = 100 and a 2pt closer item at y = 198.
        let col1 = vec![
            item_xy(Some("c1_0"), 200.0, 100.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
            item_xy(Some("c1_stop"), 200.0, 98.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Always),
            item_xy(Some("c1_close"), 200.0, 202.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
            item_xy(Some("c1_3"), 200.0, 200.0, ax, ScrollSnapAlign::Start, ScrollSnapStop::Normal),
        ];
        let s = State { kind: LayoutKind::LaneCols, vp_w: 200.0, vp_h: 200.0, snap_type, lanes: vec![col0, col1], ..State::default() };
        let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let st = &rt.scroll.scrolls[&vp_id(&rt)];
        assert_eq!((st.x.max, st.max), (200.0, 400.0));
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c0_0".into())));

        // Offscreen c1_close (198) must NOT beat visible c0_1 (200); offscreen Always (100) must NOT arrest fling.
        rt.update(|_, tx| tx.scroll_to_y("vp", 198.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 200.0, "snap_type={snap_type:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c0_1".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        run_frames(&mut rt, 2);
        rt.fling(100.0, 100.0, -800.0);
        run_frames(&mut rt, 90);
        assert_eq!(off_y(&rt), 400.0, "snap_type={snap_type:?}");

        // Scroll horizontally into column 1: now column 1's y = 198 and Always at y = 100 take effect.
        rt.update(|_, tx| tx.scroll_to_x("vp", 200.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_x(&rt), 200.0);
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c1_3".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 198.0));
        run_frames(&mut rt, 2);
        assert_eq!(off_y(&rt), 198.0, "snap_type={snap_type:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c1_close".into())));

        rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
        run_frames(&mut rt, 2);
        rt.fling(100.0, 100.0, -800.0);
        run_frames(&mut rt, 90);
        assert_eq!(off_y(&rt), 100.0, "snap_type={snap_type:?}");
        assert_eq!(rt.state.snaps.last().cloned(), Some(Some("c1_stop".into())));
    }
}

#[test]
fn scroll_xy_horizontal_snap_ignores_offscreen_rows_and_always_stops() {
    let row0 = vec![
        item_xy(Some("r0_0"), 200.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
        item_xy(Some("r0_1"), 200.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
        item_xy(Some("r0_2"), 200.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
    ];
    let row1 = vec![
        item_xy(Some("r1_0"), 100.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
        item_xy(Some("r1_stop"), 98.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Always),
        item_xy(Some("r1_close"), 202.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
        item_xy(Some("r1_3"), 200.0, 200.0, ScrollSnapAlign::Start, ScrollSnapAlign::None, ScrollSnapStop::Normal),
    ];
    let s = State {
        kind: LayoutKind::LaneRows, vp_w: 200.0, vp_h: 200.0,
        snap_type: ScrollSnapType::x_mandatory(), lanes: vec![row0, row1], ..State::default()
    };
    let mut rt = Runtime::new(s, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let st = &rt.scroll.scrolls[&vp_id(&rt)];
    assert_eq!((st.x.max, st.max), (400.0, 200.0));

    // At y = 0, offscreen row1's x = 198 and Always stop at x = 100 must NOT hijack row0.
    rt.update(|_, tx| tx.scroll_to_x("vp", 198.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_x(&rt), 200.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("r0_1".into())));

    rt.update(|_, tx| tx.scroll_to_x("vp", 0.0));
    run_frames(&mut rt, 2);
    rt.fling_xy(100.0, 100.0, -800.0, 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 400.0);

    // Scroll vertically to row1 (y = 200): now row1's x = 198 and Always stop at x = 100 apply.
    rt.update(|_, tx| tx.scroll_to_y("vp", 200.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_y(&rt), 200.0);

    rt.update(|_, tx| tx.scroll_to_x("vp", 198.0));
    run_frames(&mut rt, 2);
    assert_eq!(off_x(&rt), 198.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("r1_close".into())));

    rt.update(|_, tx| tx.scroll_to_x("vp", 0.0));
    run_frames(&mut rt, 2);
    rt.fling_xy(100.0, 100.0, -800.0, 0.0);
    run_frames(&mut rt, 90);
    assert_eq!(off_x(&rt), 100.0);
    assert_eq!(rt.state.snaps.last().cloned(), Some(Some("r1_stop".into())));
}

#[test]
fn scroll_xy_proximity_partial_overlap_and_directional_end_of_lane() {
    let gap = |h| item_xy(None, 200.0, h, ScrollSnapAlign::None, ScrollSnapAlign::None, ScrollSnapStop::Normal);
    let card = |k| item_xy(Some(k), 200.0, 200.0, ScrollSnapAlign::None, ScrollSnapAlign::Start, ScrollSnapStop::Normal);

    // Proximity: offscreen col1 at y = 200 must NOT capture y = 180 when x = 0, but straddling
    // col0/col1 at x = 100 makes col1 visible along X so y = 180 snaps to 200.
    let prox = State {
        kind: LayoutKind::LaneCols, vp_w: 200.0, vp_h: 200.0,
        snap_type: ScrollSnapType::y_proximity(),
        lanes: vec![vec![card("c0_0"), gap(200.0), card("c0_2")], vec![gap(200.0), card("c1_mid"), gap(200.0)]],
        ..State::default()
    };
    let mut rt_p = Runtime::new(prox, view, (200.0, 200.0), Env::new(true, 1.0));
    rt_p.frame(0.0);
    rt_p.frame(1.0 / 60.0);

    rt_p.update(|_, tx| tx.scroll_to_y("vp", 180.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 180.0, "offscreen col1 must not capture proximity snap");

    rt_p.update(|_, tx| tx.scroll_to_x("vp", 100.0));
    run_frames(&mut rt_p, 2);
    rt_p.update(|_, tx| tx.scroll_to_y("vp", 180.0));
    run_frames(&mut rt_p, 2);
    assert_eq!(off_y(&rt_p), 200.0, "partially visible col1 participates in proximity snap");
    assert_eq!(rt_p.state.snaps.last().cloned(), Some(Some("c1_mid".into())));

    // Directional fling past col0's last visible snap point must NOT jump to deeper offscreen col1.
    let end_lane = State {
        kind: LayoutKind::LaneCols, vp_w: 200.0, vp_h: 200.0,
        snap_type: ScrollSnapType::y_mandatory(),
        lanes: vec![vec![card("c0_0"), card("c0_1"), gap(200.0)], vec![gap(400.0), card("c1_deep")]],
        ..State::default()
    };
    let mut rt_e = Runtime::new(end_lane, view, (200.0, 200.0), Env::new(true, 1.0));
    rt_e.frame(0.0);
    rt_e.update(|_, tx| tx.scroll_to_y("vp", 200.0));
    run_frames(&mut rt_e, 2);
    rt_e.fling(100.0, 100.0, -800.0);
    run_frames(&mut rt_e, 90);
    assert_eq!(off_y(&rt_e), 200.0, "directional fling must stay on col0's last visible snap point");
}