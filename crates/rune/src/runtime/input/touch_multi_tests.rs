use super::*;
use super::touch_machine::{PAN_SLOP, ROTATE_SLOP_DEG};
use crate::{GesturePhase, Live, MagnifyEvent, Phase, RotateEvent, ScrollSpec, WheelEvent, col, el};

#[derive(Clone, Debug, PartialEq)]
enum EvKind {
    Wheel(WheelEvent),
    Magnify(MagnifyEvent),
    Rotate(RotateEvent),
}

struct CanvasState {
    log: Vec<EvKind>,
    sibling_log: Vec<EvKind>,
    pan: [f32; 2],
    zoom: f32,
    angle: f32,
    live_pan: Live<[f32; 2]>,
    live_zoom: Live<f32>,
    live_only: bool,
    accept_wheel: bool,
    accept_magnify: bool,
    accept_rotate: bool,
    enable_wheel: bool,
    enable_magnify: bool,
    enable_rotate: bool,
    taps: usize,
}

impl CanvasState {
    fn all() -> Self {
        Self {
            log: Vec::new(),
            sibling_log: Vec::new(),
            pan: [0.0, 0.0],
            zoom: 1.0,
            angle: 0.0,
            live_pan: Live::new([0.0, 0.0]),
            live_zoom: Live::new(1.0),
            live_only: false,
            accept_wheel: true,
            accept_magnify: true,
            accept_rotate: true,
            enable_wheel: true,
            enable_magnify: true,
            enable_rotate: true,
            taps: 0,
        }
    }

    /// World point under canvas-local point `q`, for `screen = world * zoom + pan`.
    fn world(&self, q: [f32; 2]) -> [f32; 2] {
        [(q[0] - self.pan[0]) / self.zoom, (q[1] - self.pan[1]) / self.zoom]
    }
}

fn canvas_view(s: &CanvasState, _: &mut Cx<CanvasState>) -> El {
    let mut chart = el()
        .key("chart")
        .absolute(50.0, 50.0)
        .size(200.0, 200.0)
        .on_press(|s: &mut CanvasState| s.taps += 1);
    if s.enable_wheel {
        chart = chart.on_wheel(|s: &mut CanvasState, ev: WheelEvent, tx| {
            s.log.push(EvKind::Wheel(ev));
            if s.accept_wheel {
                s.pan[0] += ev.dx;
                s.pan[1] += ev.dy;
                if s.live_only {
                    s.live_pan.set(s.pan);
                    tx.live_only();
                }
            }
            s.accept_wheel
        });
    }
    if s.enable_magnify {
        chart = chart.on_magnify(|s: &mut CanvasState, ev: MagnifyEvent, tx| {
            s.log.push(EvKind::Magnify(ev));
            if s.accept_magnify {
                let w = s.world([ev.x, ev.y]);
                s.zoom *= 1.0 + ev.delta;
                s.pan = [ev.x - w[0] * s.zoom, ev.y - w[1] * s.zoom];
                if s.live_only {
                    s.live_pan.set(s.pan);
                    s.live_zoom.set(s.zoom);
                    tx.live_only();
                }
            }
            s.accept_magnify
        });
    }
    if s.enable_rotate {
        chart = chart.on_rotate(|s: &mut CanvasState, ev: RotateEvent, tx| {
            s.log.push(EvKind::Rotate(ev));
            if s.accept_rotate {
                s.angle += ev.degrees;
                if s.live_only {
                    tx.live_only();
                }
            }
            s.accept_rotate
        });
    }
    let sibling = el()
        .key("sibling")
        .absolute(270.0, 50.0)
        .size(100.0, 200.0)
        .on_wheel(|s: &mut CanvasState, ev, _| {
            s.sibling_log.push(EvKind::Wheel(ev));
            true
        })
        .on_magnify(|s: &mut CanvasState, ev, _| {
            s.sibling_log.push(EvKind::Magnify(ev));
            true
        })
        .on_rotate(|s: &mut CanvasState, ev, _| {
            s.sibling_log.push(EvKind::Rotate(ev));
            true
        });
    col()
        .key("list")
        .size(400.0, 400.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(el().w_full().h(1200.0).child(chart).child(sibling))
}

fn rig(s: CanvasState) -> Runtime<CanvasState> {
    let mut rt = Runtime::new(s, canvas_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn list_offset(rt: &Runtime<CanvasState>) -> f64 {
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rt.scroll.scrolls[&id].offset
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn two_finger_parallel_drag_delivers_touch_wheel_events_without_magnify_or_outer_scroll() {
    let mut rt = rig(CanvasState::all());
    // Two fingers 80 pt apart, initial midpoint (150, 150) -> chart local (100, 100).
    rt.touch(1, TouchPhase::Started, 110.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 190.0, 150.0, 0.01);
    // Move both fingers right by 8 pt (within PAN_SLOP = 8 pt): emits nothing.
    rt.touch(1, TouchPhase::Moved, 118.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 198.0, 150.0, 0.03);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "midpoint travel <= PAN_SLOP ({PAN_SLOP} pt) emits nothing");

    // Move both fingers right to +20 pt total (span unchanged at 80 pt): crosses 8 pt slop cleanly.
    rt.touch(1, TouchPhase::Moved, 130.0, 150.0, 0.04);
    rt.touch(2, TouchPhase::Moved, 210.0, 150.0, 0.05);
    rt.touch(2, TouchPhase::Ended, 210.0, 150.0, 0.06);
    rt.touch(1, TouchPhase::Ended, 130.0, 150.0, 0.07);
    rt.frame(1.0 / 60.0);

    let wheels: Vec<WheelEvent> = rt.state.log.iter().filter_map(|e| match *e { EvKind::Wheel(w) => Some(w), _ => None }).collect();
    assert!(!wheels.is_empty());
    assert_eq!(wheels.first().map(|w| (w.phase, w.dx, w.dy)), Some((GesturePhase::Began, 0.0, 0.0)));
    assert_eq!(wheels.last().map(|w| (w.phase, w.dx, w.dy)), Some((GesturePhase::Ended, 0.0, 0.0)));
    for w in &wheels {
        assert!(w.touch && w.precise && !w.momentum && !w.notch, "touch wheel flags: {w:?}");
    }
    // Total pan equals 20 - 8 (slop subtracted) = 12 pt right, 0 pt vertically.
    assert!(approx(rt.state.pan[0], 12.0) && approx(rt.state.pan[1], 0.0), "slop subtracted pan: {:?}", rt.state.pan);
    // Neither magnify nor rotate fired during a pure parallel drag.
    assert!(rt.state.log.iter().all(|e| matches!(e, EvKind::Wheel(_))), "no magnify/rotate: {:?}", rt.state.log);
    assert_eq!(list_offset(&rt), 0.0, "outer scroll list never moved");
    assert_eq!(rt.state.taps, 0);
}

#[test]
fn simultaneous_pinch_and_pan_emits_wheel_before_magnify_and_pins_both_finger_world_points() {
    let mut rt = rig(CanvasState::all());
    // Hold thumb at (100, 150) (local 50, 100) and spread index from (140, 150) -> (200, 150) -> (260, 150).
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 140.0, 150.0, 0.01);
    // Cross both slop thresholds so both channels are active.
    rt.touch(2, TouchPhase::Moved, 180.0, 150.0, 0.02);
    rt.frame(1.0 / 60.0);

    // Record world points under both fingers right after activation.
    let f1_local = [50.0, 100.0];
    let f2_local = [130.0, 100.0];
    let w1 = rt.state.world(f1_local);
    let w2 = rt.state.world(f2_local);

    // Now move BOTH fingers simultaneously: thumb slides right+down to (120, 170), index to (260, 170).
    rt.state.log.clear();
    rt.touch(1, TouchPhase::Moved, 120.0, 170.0, 0.03);
    rt.touch(2, TouchPhase::Moved, 260.0, 170.0, 0.04);
    rt.frame(1.0 / 60.0);

    // Every move step emits Wheel strictly before Magnify.
    assert!(matches!(rt.state.log.first(), Some(EvKind::Wheel(_))), "wheel precedes magnify: {:?}", rt.state.log);
    assert!(matches!(rt.state.log.get(1), Some(EvKind::Magnify(_))), "magnify follows wheel: {:?}", rt.state.log);

    // Both fingers' world points stay pinned 1:1 to their new local coordinates within 0.5 pt.
    let s1 = [w1[0] * rt.state.zoom + rt.state.pan[0], w1[1] * rt.state.zoom + rt.state.pan[1]];
    let s2 = [w2[0] * rt.state.zoom + rt.state.pan[0], w2[1] * rt.state.zoom + rt.state.pan[1]];
    assert!((s1[0] - 70.0).abs() < 0.5 && (s1[1] - 120.0).abs() < 0.5, "thumb world point drifted: {s1:?}");
    assert!((s2[0] - 210.0).abs() < 0.5 && (s2[1] - 120.0).abs() < 0.5, "index world point drifted: {s2:?}");
    assert_eq!(list_offset(&rt), 0.0);

    // Also verify symmetric pinch where pan did NOT cross 8 pt slop still begins pan at (0, 0) ahead of Magnify(Began).
    let mut rt2 = rig(CanvasState::all());
    rt2.touch(1, TouchPhase::Started, 110.0, 150.0, 0.0);
    rt2.touch(2, TouchPhase::Started, 190.0, 150.0, 0.01); // initial mid (150, 150), span 80
    // Spread symmetrically: mid stays (150, 150) (0 pt displacement <= 8 pt), span 80 -> 100 (> 16 pt).
    rt2.touch(1, TouchPhase::Moved, 100.0, 150.0, 0.02); // mid (145, 150) dist 5 <= 8, span 90 diff 10 <= 16
    rt2.touch(2, TouchPhase::Moved, 200.0, 150.0, 0.03); // mid (150, 150) dist 0 <= 8, span 100 diff 20 > 16!
    rt2.frame(1.0 / 60.0);
    assert_eq!(rt2.state.log.len(), 3, "Wheel(Began 0,0), Magnify(Began), Magnify(Moved): {:?}", rt2.state.log);
    assert!(matches!(rt2.state.log[0], EvKind::Wheel(w) if w.phase == GesturePhase::Began && w.dx == 0.0 && w.dy == 0.0 && w.touch));
    assert!(matches!(rt2.state.log[1], EvKind::Magnify(m) if m.phase == GesturePhase::Began && m.delta == 0.0));
    assert!(matches!(rt2.state.log[2], EvKind::Magnify(m) if m.phase == GesturePhase::Moved));
}

#[test]
fn pure_pinch_with_five_degree_twist_skips_rotate_while_twist_past_eight_degrees_fires_ccw_without_jump() {
    let mut rt = rig(CanvasState::all());
    // Start horizontal (angle 0 deg), span 100.
    rt.touch(1, TouchPhase::Started, 100.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 200.0, 150.0, 0.01);
    // Spread to span 140 with +5 deg incidental CCW twist (< 8 deg ROTATE_SLOP_DEG): no on_rotate.
    let rad5 = 5.0_f32.to_radians();
    rt.touch(2, TouchPhase::Moved, 100.0 + 140.0 * rad5.cos(), 150.0 - 140.0 * rad5.sin(), 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.iter().any(|e| matches!(e, EvKind::Magnify(_))));
    assert!(rt.state.log.iter().all(|e| !matches!(e, EvKind::Rotate(_))), "5 deg twist <= {ROTATE_SLOP_DEG} deg stays silent");

    // Twist further CCW to +20 deg total (excess past 8 deg slop = +12 deg).
    let rad20 = 20.0_f32.to_radians();
    rt.touch(2, TouchPhase::Moved, 100.0 + 140.0 * rad20.cos(), 150.0 - 140.0 * rad20.sin(), 0.03);
    // Twist further CCW to +35 deg (+15 deg step).
    let rad35 = 35.0_f32.to_radians();
    rt.touch(2, TouchPhase::Moved, 100.0 + 140.0 * rad35.cos(), 150.0 - 140.0 * rad35.sin(), 0.04);
    rt.touch(2, TouchPhase::Ended, 100.0 + 140.0 * rad35.cos(), 150.0 - 140.0 * rad35.sin(), 0.05);
    rt.touch(1, TouchPhase::Ended, 100.0, 150.0, 0.06);
    rt.frame(1.0 / 60.0);

    let rots: Vec<RotateEvent> = rt.state.log.iter().filter_map(|e| match *e { EvKind::Rotate(r) => Some(r), _ => None }).collect();
    assert_eq!(rots.len(), 4, "Began + 2 Moved + Ended: {rots:?}");
    assert_eq!((rots[0].phase, rots[0].degrees), (GesturePhase::Began, 0.0));
    assert_eq!(rots[1].phase, GesturePhase::Moved);
    assert!((rots[1].degrees - 12.0).abs() < 0.05, "slop subtracted: got {}", rots[1].degrees);
    assert_eq!(rots[2].phase, GesturePhase::Moved);
    assert!((rots[2].degrees - 15.0).abs() < 0.05, "step delta: got {}", rots[2].degrees);
    assert_eq!((rots[3].phase, rots[3].degrees), (GesturePhase::Ended, 0.0));
    assert!((rt.state.angle - 27.0).abs() < 0.05, "total angle: {}", rt.state.angle);
}

#[test]
fn two_finger_rotation_wraps_across_180_branch_cut_and_ignores_coincident_fingers_below_min_span() {
    let mut rt = rig(CanvasState { enable_wheel: false, enable_magnify: false, ..CanvasState::all() });
    // 1. Coincident start (span 0 < 16 pt MIN_SPAN): spinning within 10 pt must not fire on_rotate.
    rt.touch(1, TouchPhase::Started, 150.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 150.0, 150.0, 0.01);
    rt.touch(2, TouchPhase::Moved, 155.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 150.0, 145.0, 0.03); // 90 deg at span 5 < MIN_SPAN -> ignored
    rt.touch(2, TouchPhase::Ended, 150.0, 145.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 150.0, 150.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log.is_empty(), "fingers below MIN_SPAN never trigger rotation");

    // 2. Branch cut across +175 deg -> -170 deg (+15 deg CCW, excess 7 deg) -> -155 deg (+15 deg CCW).
    //    Also drift midpoint onto sibling to verify RotateOwner stays locked to chart until Ended.
    let pt = |cx: f32, cy: f32, deg: f32| {
        let r = deg.to_radians();
        (cx + 60.0 * r.cos(), cy - 60.0 * r.sin())
    };
    let p0 = pt(150.0, 150.0, 175.0);
    let p1 = pt(150.0, 150.0, -170.0);
    let p2 = pt(320.0, 150.0, -155.0);
    rt.touch(3, TouchPhase::Started, 150.0, 150.0, 0.10);
    rt.touch(4, TouchPhase::Started, p0.0, p0.1, 0.11);
    rt.touch(4, TouchPhase::Moved, p1.0, p1.1, 0.12);
    rt.frame(1.0 / 60.0);
    rt.touch(3, TouchPhase::Moved, 320.0, 150.0, 0.13);
    rt.touch(4, TouchPhase::Moved, p2.0, p2.1, 0.14);
    rt.touch(4, TouchPhase::Ended, p2.0, p2.1, 0.15);
    rt.touch(3, TouchPhase::Ended, 320.0, 150.0, 0.16);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.sibling_log.is_empty(), "RotateOwner stays locked to chart across bounds");
    assert!((rt.state.angle - 22.0).abs() < 0.1, "branch-cut CCW total (15-8)+15=22 deg, got {}", rt.state.angle);
    assert!(matches!(rt.state.log.last(), Some(EvKind::Rotate(r)) if r.phase == GesturePhase::Ended));
}

#[test]
fn declining_touch_wheel_and_magnify_only_canvas_never_scroll_outer_scroll_view() {
    // 1. on_wheel returns false during two-finger touch -> never falls through to outer scroll list.
    let mut rt = rig(CanvasState { accept_wheel: false, enable_magnify: false, enable_rotate: false, ..CanvasState::all() });
    rt.touch(1, TouchPhase::Started, 110.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 190.0, 150.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 110.0, 90.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 190.0, 90.0, 0.03);
    rt.touch(2, TouchPhase::Ended, 190.0, 90.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 110.0, 90.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(list_offset(&rt), 0.0, "declining touch on_wheel must never scroll outer list");
    assert_eq!(rt.state.log.len(), 1, "only Began offered; declined owner ignores Moved/Ended");

    // 2. Direct Runtime::wheel_event with touch(true) is also handler-only and never scrolls list.
    rt.state.log.clear();
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(150.0, 150.0).touch(true));
    rt.frame(1.0 / 60.0);
    assert_eq!(list_offset(&rt), 0.0, "direct touch WheelEvent never falls through to scroll view");

    // 3. on_magnify-only element inside col().scroll never scrolls outer list when midpoint moves vertically.
    let mut rt2 = rig(CanvasState { enable_wheel: false, enable_magnify: true, enable_rotate: false, ..CanvasState::all() });
    rt2.touch(1, TouchPhase::Started, 110.0, 150.0, 0.0);
    rt2.touch(2, TouchPhase::Started, 190.0, 150.0, 0.01);
    rt2.touch(1, TouchPhase::Moved, 90.0, 90.0, 0.02);
    rt2.touch(2, TouchPhase::Moved, 210.0, 90.0, 0.03);
    rt2.touch(2, TouchPhase::Ended, 210.0, 90.0, 0.04);
    rt2.touch(1, TouchPhase::Ended, 90.0, 90.0, 0.05);
    rt2.frame(1.0 / 60.0);
    assert_eq!(list_offset(&rt2), 0.0);
    assert!(rt2.state.log.iter().all(|e| matches!(e, EvKind::Magnify(_))));
}

#[test]
fn touch_pan_owner_locks_across_bounds_and_live_only_skips_commits_for_all_three_channels() {
    let mut rt = rig(CanvasState { live_only: true, ..CanvasState::all() });
    rt.touch(1, TouchPhase::Started, 110.0, 150.0, 0.0);
    rt.touch(2, TouchPhase::Started, 190.0, 150.0, 0.01);
    rt.frame(1.0 / 60.0);
    let commits_before = rt.stats.commits;

    // Cross pan, pinch, and rotate slop, then drift midpoint completely onto sibling.
    rt.touch(1, TouchPhase::Moved, 120.0, 160.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 230.0, 110.0, 0.03);
    rt.frame(1.0 / 60.0);
    rt.touch(1, TouchPhase::Moved, 280.0, 150.0, 0.04);
    rt.touch(2, TouchPhase::Moved, 370.0, 120.0, 0.05);
    rt.touch(2, TouchPhase::Ended, 370.0, 120.0, 0.06);
    rt.touch(1, TouchPhase::Ended, 280.0, 150.0, 0.07);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.stats.commits, commits_before, "live_only skips view commits across wheel, magnify, and rotate");
    assert!(rt.state.sibling_log.is_empty(), "all three channel owners stay locked to chart across bounds");
    assert!(rt.state.log.iter().any(|e| matches!(e, EvKind::Wheel(_))));
    assert!(rt.state.log.iter().any(|e| matches!(e, EvKind::Magnify(_))));
    assert!(rt.state.log.iter().any(|e| matches!(e, EvKind::Rotate(_))));
}

#[test]
fn plain_scroll_area_without_canvas_handlers_ignores_second_finger_and_keeps_panning_and_flinging() {
    #[derive(Default)]
    struct ListOnly { taps: usize }
    fn list_view(_: &ListOnly, _: &mut Cx<ListOnly>) -> El {
        col()
            .key("list")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| {
                el().key(format!("r{i}")).w_full().h(40.0).on_press(|s: &mut ListOnly| s.taps += 1)
            }))
    }
    let mut rt = Runtime::new(ListOnly::default(), list_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let id = rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rt.touch(1, TouchPhase::Started, 100.0, 250.0, 0.0);
    for i in 1..=4 {
        rt.touch(1, TouchPhase::Moved, 100.0, 250.0 - 20.0 * i as f32, i as f64 * 0.01);
    }
    // Second finger lands and drags while finger 1 pans: ignored completely.
    rt.touch(2, TouchPhase::Started, 200.0, 200.0, 0.045);
    rt.touch(2, TouchPhase::Moved, 260.0, 120.0, 0.05);
    rt.touch(2, TouchPhase::Ended, 260.0, 120.0, 0.055);
    assert!(rt.pointer.touch.single().is_some(), "plain scroll list stays in Single");
    rt.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.06);
    rt.touch(1, TouchPhase::Ended, 100.0, 140.0, 0.065);
    let lifted = rt.scroll.scrolls[&id].offset;
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert!(rt.scroll.scrolls[&id].offset > lifted + 30.0, "single-finger pan and fling stay uninterrupted");
    assert_eq!(rt.state.taps, 0);
}

#[test]
fn active_edge_drag_ignores_second_finger_over_on_wheel_and_on_rotate_while_pending_yields() {
    #[derive(Default)]
    struct EdgeMulti {
        edge: Vec<Phase>,
        wheels: Vec<WheelEvent>,
        rotates: Vec<RotateEvent>,
    }
    fn edge_multi_view(_: &EdgeMulti, _: &mut Cx<EdgeMulti>) -> El {
        col()
            .key("root")
            .size(300.0, 300.0)
            .on_edge_drag(crate::SwipeEdge::Left, 20.0, |s: &mut EdgeMulti, d: &mut Drag, _| s.edge.push(d.phase))
            .child(
                el().key("pane")
                    .size(300.0, 300.0)
                    .on_wheel(|s: &mut EdgeMulti, ev, _| { s.wheels.push(ev); true })
                    .on_rotate(|s: &mut EdgeMulti, ev, _| { s.rotates.push(ev); true }),
            )
    }
    let mut rt = Runtime::new(EdgeMulti::default(), edge_multi_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Active Mode::Edge ignores second finger over on_wheel + on_rotate.
    rt.touch(1, TouchPhase::Started, 8.0, 150.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 30.0, 150.0, 0.01); // claims Mode::Edge
    rt.touch(2, TouchPhase::Started, 130.0, 150.0, 0.02);
    rt.touch(2, TouchPhase::Moved, 130.0, 90.0, 0.03);
    rt.touch(2, TouchPhase::Ended, 130.0, 90.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 80.0, 150.0, 0.05);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.wheels.is_empty() && rt.state.rotates.is_empty(), "active edge drag ignores second finger");
    assert_eq!(rt.state.edge.first(), Some(&Phase::Down));
    assert_eq!(rt.state.edge.last(), Some(&Phase::Up));

    // 2. While still Pending in edge band, second finger over on_wheel + on_rotate starts TwoFinger and drops edge candidate.
    rt.state.edge.clear();
    rt.touch(3, TouchPhase::Started, 8.0, 150.0, 0.10);
    rt.touch(4, TouchPhase::Started, 108.0, 150.0, 0.11);
    rt.touch(3, TouchPhase::Moved, 28.0, 150.0, 0.12);
    rt.touch(4, TouchPhase::Moved, 128.0, 110.0, 0.13);
    rt.touch(4, TouchPhase::Ended, 128.0, 110.0, 0.14);
    rt.touch(3, TouchPhase::Ended, 28.0, 150.0, 0.15);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.edge.is_empty(), "pending edge candidate discarded when two-finger pan/rotate takes over");
    assert!(!rt.state.wheels.is_empty() && !rt.state.rotates.is_empty());
}

#[test]
fn split_ancestor_owners_and_phased_trackpad_rotate_lock_independently() {
    #[derive(Default)]
    struct Split { outer_wheels: Vec<WheelEvent>, inner_magnifies: Vec<MagnifyEvent>, inner_rotates: Vec<RotateEvent> }
    fn split_view(_: &Split, _: &mut Cx<Split>) -> El {
        el().key("outer").size(300.0, 300.0)
            .on_wheel(|s: &mut Split, ev, _| { s.outer_wheels.push(ev); true })
            .child(
                el().key("inner").absolute(40.0, 40.0).size(160.0, 160.0)
                    .on_magnify(|s: &mut Split, ev, _| { s.inner_magnifies.push(ev); true })
                    .on_rotate(|s: &mut Split, ev, _| { s.inner_rotates.push(ev); true }),
            )
    }
    let mut rt = Runtime::new(Split::default(), split_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Two-finger pan+pinch+rotate over inner locks outer for wheel and inner for magnify & rotate independently.
    rt.touch(1, TouchPhase::Started, 80.0, 120.0, 0.0);
    rt.touch(2, TouchPhase::Started, 160.0, 120.0, 0.01);
    rt.touch(2, TouchPhase::Moved, 210.0, 80.0, 0.02);
    rt.touch(2, TouchPhase::Ended, 210.0, 80.0, 0.03);
    rt.touch(1, TouchPhase::Ended, 80.0, 120.0, 0.04);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.outer_wheels.is_empty());
    assert!(!rt.state.inner_magnifies.is_empty());
    assert!(!rt.state.inner_rotates.is_empty());

    // Phased trackpad RotateEvent locks inner across bounds, while unphased RotateEvent still hit-tests fresh.
    rt.state.inner_rotates.clear();
    rt.rotate_event(RotateEvent::new(0.0).at(100.0, 100.0).phase(GesturePhase::Began));
    rt.rotate_event(RotateEvent::new(12.0).at(280.0, 280.0).phase(GesturePhase::Moved));
    rt.rotate_event(RotateEvent::new(0.0).at(280.0, 280.0).phase(GesturePhase::Ended));
    rt.rotate_event(RotateEvent::new(5.0).at(280.0, 280.0)); // unphased outside inner -> ignored
    rt.rotate_event(RotateEvent::new(7.0).at(100.0, 100.0)); // unphased inside inner -> delivered
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner_rotates.len(), 4);
    assert_eq!(rt.state.inner_rotates[1].degrees, 12.0);
    assert_eq!(rt.state.inner_rotates[3].degrees, 7.0);
}

#[test]
fn second_finger_without_gesture_cancels_press_hold_payload_and_web_activation() {
    struct Guard;
    impl Guard {
        fn acquire() -> Self {
            crate::app_drag::reset_global_for_test();
            Self
        }
    }
    impl Drop for Guard {
        fn drop(&mut self) {
            crate::app_drag::reset_global_for_test();
        }
    }
    let _guard = Guard::acquire();

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct ItemId(u32);

    #[derive(Default)]
    struct HoldPressState {
        taps: usize,
        secondary: usize,
        pressing: Vec<bool>,
        starts: usize,
    }
    fn hold_press_view(_: &HoldPressState, _: &mut Cx<HoldPressState>) -> El {
        col().size(300.0, 200.0).child(
            el().key("btn")
                .size(200.0, 120.0)
                .on_press(|s: &mut HoldPressState| s.taps += 1)
                .on_secondary_press(|s: &mut HoldPressState, _, _| s.secondary += 1)
                .on_pressing_change(|s: &mut HoldPressState, on, _| s.pressing.push(on))
                .drag_payload(ItemId(7))
                .on_payload_drag_start(|s: &mut HoldPressState, _, _| s.starts += 1),
        )
    }

    // 1. DirectTimer: second finger cancels press/hold/payload and suppresses web DOM activation.
    let mut rt = Runtime::new(HoldPressState::default(), hold_press_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 80.0, 60.0, 0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.pointer.touch.hold_deadline().is_some());
    assert!(!rt.core().touch_suppresses_activation());

    rt.touch(2, TouchPhase::Started, 140.0, 60.0, 0.05);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::MultiPending { scroll: None }));
    assert_eq!(rt.pointer.touch.hold_deadline(), None);
    assert!(rt.core().touch_suppresses_activation());
    assert!(rt.pointer.app_drag.is_idle());
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true, false], "second finger emits paired pressing(false)");

    // Hold both fingers > 1.6 s: 0 taps, 0 context menus, 0 payload lifts.
    rt.frame(0.6);
    rt.frame(1.1);
    assert_eq!((rt.state.taps, rt.state.secondary, rt.state.starts), (0, 0, 0));
    assert!(!rt.is_app_dragging());
    assert!(!rt.core().touch_in_menu());

    rt.touch(2, TouchPhase::Ended, 140.0, 60.0, 1.75);
    rt.touch(1, TouchPhase::Ended, 80.0, 60.0, 1.8);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.taps, rt.state.secondary, rt.state.starts), (0, 0, 0));
    assert_eq!(rt.state.pressing, [true, false], "lifting cancelled press emits no extra pressing change");
    assert!(!rt.touching());

    // 2. ConfirmingTimer: second finger during Confirming cancels confirmation cleanly.
    let mut rt_conf = Runtime::new(HoldPressState::default(), hold_press_view, (300.0, 200.0), Env::default());
    rt_conf.core_mut().set_touch_hold_policy(TouchHoldPolicy::ConfirmingTimer);
    rt_conf.frame(0.0);
    rt_conf.touch(1, TouchPhase::Started, 80.0, 60.0, 0.0);
    rt_conf.frame(LONG_PRESS + 0.05);
    let Some(TouchHoldCommand::Confirm(attempt)) = rt_conf.core_mut().take_touch_hold_command() else {
        panic!("expected ConfirmHold");
    };
    rt_conf.touch(2, TouchPhase::Started, 140.0, 60.0, 0.6);
    assert_eq!(rt_conf.core_mut().take_touch_hold_command(), Some(TouchHoldCommand::Cancel));
    let stale_fired = {
        let (core, app) = rt_conf.split_mut();
        core.confirm_touch_hold(&app, attempt)
    };
    assert!(!stale_fired, "stale ConfirmHold must not fire after second finger cancels press");
    rt_conf.touch(2, TouchPhase::Ended, 140.0, 60.0, 0.65);
    rt_conf.touch(1, TouchPhase::Ended, 80.0, 60.0, 0.7);
    rt_conf.frame(1.0 / 60.0);
    assert_eq!((rt_conf.state.taps, rt_conf.state.secondary, rt_conf.state.starts), (0, 0, 0));

    // 3. HostContextMenu: browser contextmenu after second finger must be rejected.
    let mut rt_host = Runtime::new(HoldPressState::default(), hold_press_view, (300.0, 200.0), Env::default());
    rt_host.core_mut().set_touch_hold_policy(TouchHoldPolicy::HostContextMenu);
    rt_host.frame(0.0);
    rt_host.touch(1, TouchPhase::Started, 80.0, 60.0, 0.0);
    rt_host.touch(2, TouchPhase::Started, 140.0, 60.0, 0.05);
    let host_fired = {
        let (core, app) = rt_host.split_mut();
        core.host_touch_hold(&app, 1)
    };
    assert!(!host_fired, "host_touch_hold must return false in Mode::MultiPending");
    rt_host.touch(1, TouchPhase::Ended, 80.0, 60.0, 0.1);
    rt_host.touch(2, TouchPhase::Ended, 140.0, 60.0, 0.12);
    rt_host.frame(1.0 / 60.0);
    assert_eq!((rt_host.state.taps, rt_host.state.secondary, rt_host.state.starts), (0, 0, 0));
}

#[test]
fn two_finger_tap_cancels_press_in_both_lift_orders_preserves_textbox_and_ignores_third_finger() {
    #[derive(Default)]
    struct TapState {
        taps: usize,
        pressing: Vec<bool>,
        field: crate::TextEdit,
    }
    fn tap_view(s: &TapState, _: &mut Cx<TapState>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .size(300.0, 240.0)
            .child(
                el().key("btn")
                    .size(200.0, 60.0)
                    .on_press(|s: &mut TapState| s.taps += 1)
                    .on_pressing_change(|s: &mut TapState, on, _| s.pressing.push(on)),
            )
            .child(
                crate::text_input(&s.field, style)
                    .key("field")
                    .label("Field")
                    .size(200.0, 40.0)
                    .on_edit(|s: &mut TapState| &mut s.field),
            )
            .child(el().key("empty").size(300.0, 140.0))
    }

    let mut state = TapState { field: crate::TextEdit::new("hello world"), ..Default::default() };
    state.field.set_caret(5);
    let mut rt = Runtime::new(state, tap_view, (300.0, 240.0), Env::default());
    rt.frame(0.0);

    // Focus textbox with a normal single-finger tap first.
    let (fx, fy) = rt.find("field").unwrap();
    rt.touch(1, TouchPhase::Started, fx, fy, 0.0);
    rt.touch(1, TouchPhase::Ended, fx, fy, 0.02);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field.focused);
    let saved_sel = (rt.state.field.anchor, rt.state.field.focus);

    // 1. Two-finger tap on button: lift finger 2 then finger 1 (also with 3rd finger ignored).
    let (bx, by) = rt.find("btn").unwrap();
    rt.touch(10, TouchPhase::Started, bx, by, 0.1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing, [true]);
    rt.touch(11, TouchPhase::Started, bx + 20.0, by, 0.11);
    rt.touch(12, TouchPhase::Started, bx + 40.0, by, 0.12); // 3rd finger: no duplicate cancel
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressing, [true, false]);
    rt.touch(12, TouchPhase::Ended, bx + 40.0, by, 0.13);
    rt.touch(11, TouchPhase::Ended, bx + 20.0, by, 0.14);
    rt.touch(10, TouchPhase::Ended, bx, by, 0.15);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(rt.state.field.focused && (rt.state.field.anchor, rt.state.field.focus) == saved_sel);
    assert!(!rt.touching());

    // 2. Reverse lift order (finger 1 lifts while finger 2 stays down): state drains remaining
    //    contacts, suppresses web activation on final lift, and ignores a 3rd finger landing
    //    while finger 2 is still on the glass.
    rt.state.pressing.clear();
    rt.touch(20, TouchPhase::Started, bx, by, 0.2);
    rt.frame(1.0 / 60.0);
    rt.touch(21, TouchPhase::Started, bx + 20.0, by, 0.21);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().touch_suppresses_activation());
    rt.touch(20, TouchPhase::Ended, bx, by, 0.22);
    assert!(rt.touching(), "finger 2 is still down in TouchState::Draining");
    assert!(rt.core().touch_suppresses_activation(), "Draining keeps web activation suppressed");
    // Landing a 3rd finger while finger 2 is still down must not start a fresh press or hold.
    rt.touch(22, TouchPhase::Started, bx + 40.0, by, 0.225);
    rt.frame(LONG_PRESS + 0.1);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.pressing, [true, false], "3rd finger during Draining starts no press");
    rt.touch(21, TouchPhase::Ended, bx + 20.0, by, 0.85);
    assert!(rt.touching(), "finger 3 is still down until final lift");
    assert!(rt.core().touch_suppresses_activation(), "final lift must suppress web DOM activation");
    rt.touch(22, TouchPhase::Ended, bx + 40.0, by, 0.86);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert!(rt.state.field.focused && (rt.state.field.anchor, rt.state.field.focus) == saved_sel);
    assert!(!rt.touching());
    assert!(!rt.core().touch_suppresses_activation());

    // 3. Two-finger tap over the focused textbox (both orders) and over empty background: no blur/caret shift.
    for (base_id, (tx, ty), lift_first_first) in [
        (30u64, (fx, fy), false),
        (40u64, (fx, fy), true),
        (50u64, rt.find("empty").unwrap(), false),
    ] {
        rt.touch(base_id, TouchPhase::Started, tx, ty, 0.3);
        rt.touch(base_id + 1, TouchPhase::Started, tx + 20.0, ty, 0.31);
        if lift_first_first {
            rt.touch(base_id, TouchPhase::Ended, tx, ty, 0.32);
            rt.touch(base_id + 1, TouchPhase::Ended, tx + 20.0, ty, 0.33);
        } else {
            rt.touch(base_id + 1, TouchPhase::Ended, tx + 20.0, ty, 0.32);
            rt.touch(base_id, TouchPhase::Ended, tx, ty, 0.33);
        }
        rt.frame(1.0 / 60.0);
        assert!(rt.state.field.focused, "two-finger tap must not blur textbox");
        assert_eq!((rt.state.field.anchor, rt.state.field.focus), saved_sel);
        assert!(!rt.touching());
    }

    // 4. Pure state-machine checks for Mode::MultiPending predicates, 3rd finger no-op, and TwoFinger handoff.
    let vp = NodeId(99);
    let mp = Mode::MultiPending { scroll: Some(vp) };
    assert_eq!(mp.scroll(), Some(vp));
    assert!(!mp.horizontal());
    assert!(!mp.hold_eligible());
    assert!(!mp.has_press());
    assert!(mp.pinch_eligible());

    let mut st = TouchState::Idle;
    let _ = step_touch(
        &mut st,
        TouchInput::StartSingle {
            id: 1,
            pos: (50.0, 50.0),
            time: 0.0,
            mode: Mode::Pending { scroll: Some(vp), edge: [None; 4], tap_focus: true },
        },
    );
    let second_no_target: Vec<TouchEffect> = step_touch(
        &mut st,
        TouchInput::SecondDown { id: 2, pos: (90.0, 50.0), targets: TwoFingerTargets::default() },
    )
    .into_iter()
    .collect();
    assert_eq!(second_no_target, vec![TouchEffect::CancelHold, TouchEffect::CancelPointer]);
    assert_eq!(st.single().map(|f| f.mode), Some(mp));

    // 3rd finger with no targets emits nothing (no duplicate CancelPointer).
    assert!(
        step_touch(
            &mut st,
            TouchInput::SecondDown { id: 3, pos: (120.0, 50.0), targets: TwoFingerTargets::default() },
        )
        .is_empty()
    );
    // Subsequent finger with a two-finger target hands off to TwoFinger with PointerLeave (not CancelPointer).
    let handoff: Vec<TouchEffect> = step_touch(
        &mut st,
        TouchInput::SecondDown {
            id: 4,
            pos: (150.0, 50.0),
            targets: TwoFingerTargets { magnify: true, ..TwoFingerTargets::default() },
        },
    )
    .into_iter()
    .collect();
    assert_eq!(
        handoff,
        vec![
            TouchEffect::CancelHold,
            TouchEffect::EndScroll { scroll: Some(vp), velocity: 0.0 },
            TouchEffect::PointerLeave,
        ]
    );
    assert!(matches!(st, TouchState::TwoFinger(_)));
}

#[test]
fn two_finger_swipe_scrolls_vertical_and_horizontal_lists_without_tap_selection_or_window_drag() {
    // 1. Vertical ScrollSpec list: second finger while Pending cancels press, moving finger 1 still pans & flings.
    #[derive(Default)]
    struct ListState {
        taps: usize,
        pressing: Vec<bool>,
    }
    fn list_view(_: &ListState, _: &mut Cx<ListState>) -> El {
        col()
            .key("list")
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..30).map(|i| {
                el().key(format!("r{i}"))
                    .w_full()
                    .h(40.0)
                    .on_press(|s: &mut ListState| s.taps += 1)
                    .on_pressing_change(|s: &mut ListState, on, _| s.pressing.push(on))
            }))
    }
    let mut rt_v = Runtime::new(ListState::default(), list_view, (300.0, 300.0), Env::default());
    rt_v.frame(0.0);
    let list_id = rt_v.tree.nodes.iter().find(|n| n.key.as_deref() == Some("list")).unwrap().id;
    rt_v.touch(1, TouchPhase::Started, 100.0, 220.0, 0.0);
    rt_v.frame(0.0);
    rt_v.touch(2, TouchPhase::Started, 180.0, 220.0, 0.01);
    assert_eq!(rt_v.pointer.touch.single().map(|f| f.mode), Some(Mode::MultiPending { scroll: Some(list_id) }));
    rt_v.frame(0.0);
    assert_eq!(rt_v.state.pressing, [true, false]);
    for i in 1..=4 {
        rt_v.touch(1, TouchPhase::Moved, 100.0, 220.0 - 20.0 * i as f32, 0.01 + i as f64 * 0.01);
    }
    assert_eq!(
        rt_v.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { scroll: list_id, horizontal: false, origin: PanOrigin::Caught(None) })
    );
    assert!((rt_v.scroll.scrolls[&list_id].offset - 80.0).abs() < 1.0, "1:1 vertical pan from MultiPending");
    rt_v.touch(2, TouchPhase::Ended, 180.0, 220.0, 0.055);
    rt_v.touch(1, TouchPhase::Ended, 100.0, 140.0, 0.06);
    let lifted_v = rt_v.scroll.scrolls[&list_id].offset;
    for _ in 0..30 { rt_v.frame(1.0 / 60.0); }
    assert!(rt_v.scroll.scrolls[&list_id].offset > lifted_v + 30.0, "vertical pan from MultiPending flings");
    assert_eq!(rt_v.state.taps, 0);

    // 2. Horizontal scroll_x strip: second finger while Pending cancels press, horizontal swipe pans & flings.
    fn strip_view(_: &ListState, _: &mut Cx<ListState>) -> El {
        crate::row().key("strip").size(240.0, 120.0).scroll_x().children((0..15).map(|i| {
            el().key(format!("c{i}"))
                .size(80.0, 120.0)
                .on_press(|s: &mut ListState| s.taps += 1)
        }))
    }
    let mut rt_h = Runtime::new(ListState::default(), strip_view, (240.0, 120.0), Env::default());
    rt_h.frame(0.0);
    let strip_id = rt_h.tree.nodes.iter().find(|n| n.key.as_deref() == Some("strip")).unwrap().id;
    rt_h.touch(1, TouchPhase::Started, 180.0, 60.0, 0.0);
    rt_h.touch(2, TouchPhase::Started, 180.0, 90.0, 0.01);
    assert_eq!(rt_h.pointer.touch.single().map(|f| f.mode), Some(Mode::MultiPending { scroll: None }));
    for i in 1..=4 {
        rt_h.touch(1, TouchPhase::Moved, 180.0 - 20.0 * i as f32, 60.0, 0.01 + i as f64 * 0.01);
    }
    assert_eq!(
        rt_h.pointer.touch.single().map(|f| f.mode),
        Some(Mode::Pan { scroll: strip_id, horizontal: true, origin: PanOrigin::Caught(None) })
    );
    assert!((rt_h.scroll.scrolls[&strip_id].x.offset - 80.0).abs() < 1.0, "1:1 horizontal pan from MultiPending");
    rt_h.touch(2, TouchPhase::Ended, 180.0, 90.0, 0.055);
    rt_h.touch(1, TouchPhase::Ended, 100.0, 60.0, 0.06);
    let lifted_h = rt_h.scroll.scrolls[&strip_id].x.offset;
    for _ in 0..30 { rt_h.frame(1.0 / 60.0); }
    assert!(rt_h.scroll.scrolls[&strip_id].x.offset > lifted_h + 20.0, "horizontal pan from MultiPending flings");
    assert_eq!(rt_h.state.taps, 0);

    // 3. Selectable text outside any scroll viewport: two-finger swipe enters Mode::Absorbed with zero selection.
    fn selectable_view(_: &(), _: &mut Cx<()>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(300.0, 120.0).child(
            crate::text("selectable transcript line for two-finger test")
                .key("copy")
                .font(style)
                .size(300.0, 40.0)
                .selectable(true),
        )
    }
    let mut rt_sel = Runtime::new((), selectable_view, (300.0, 120.0), Env::default());
    rt_sel.frame(0.0);
    rt_sel.touch(1, TouchPhase::Started, 20.0, 16.0, 0.0);
    rt_sel.touch(2, TouchPhase::Started, 120.0, 16.0, 0.01);
    rt_sel.touch(1, TouchPhase::Moved, 140.0, 16.0, 0.02);
    assert_eq!(rt_sel.pointer.touch.single().map(|f| f.mode), Some(Mode::Absorbed));
    rt_sel.touch(2, TouchPhase::Ended, 120.0, 16.0, 0.03);
    rt_sel.touch(1, TouchPhase::Ended, 140.0, 16.0, 0.04);
    rt_sel.frame(1.0 / 60.0);
    assert_eq!(rt_sel.selected_text(), None, "two-finger swipe over selectable text must not start selection drag");
    assert!(!rt_sel.touching());

    // 4. Bare .window_drag() region: second finger enters Mode::Absorbed -> zero drag, zero window menu, zero blur.
    fn bar_view(_: &(), _: &mut Cx<()>) -> El {
        crate::row().key("bar").size(400.0, 44.0).window_drag()
    }
    let mut rt_bar = Runtime::new((), bar_view, (400.0, 120.0), Env::default());
    rt_bar.set_window_menu_trigger(WindowMenuTrigger::OnRelease);
    rt_bar.frame(0.0);
    rt_bar.touch(1, TouchPhase::Started, 100.0, 20.0, 0.0);
    assert_eq!(rt_bar.pointer.touch.single().map(|f| f.mode), Some(Mode::WindowDragPending));
    rt_bar.touch(2, TouchPhase::Started, 220.0, 20.0, 0.01);
    assert_eq!(rt_bar.pointer.touch.single().map(|f| f.mode), Some(Mode::Absorbed));
    assert_eq!(rt_bar.pointer.touch.hold_deadline(), None);
    // Holding past LONG_PRESS opens no window menu; moving past slop starts no window drag.
    rt_bar.frame(LONG_PRESS + 0.2);
    assert_eq!(rt_bar.take_window_menu(), None);
    rt_bar.touch(1, TouchPhase::Moved, 180.0, 20.0, 0.75);
    assert_eq!(rt_bar.take_titlebar_action(), None);
    rt_bar.touch(2, TouchPhase::Ended, 220.0, 20.0, 0.76);
    rt_bar.touch(1, TouchPhase::Ended, 180.0, 20.0, 0.77);
    rt_bar.frame(1.0 / 60.0);
    assert_eq!(rt_bar.take_titlebar_action(), None);
    assert_eq!(rt_bar.take_window_menu(), None);
    assert!(!rt_bar.touching());
}

#[test]
fn declined_raw_on_touch_second_finger_at_hold_deadline_cancels_menu_while_claimed_coexists() {
    #[derive(Default)]
    struct RawHoldState {
        claim_pad: bool,
        taps: usize,
        secondary: usize,
        pressing: Vec<bool>,
        raw_seen: Vec<(u64, TouchPhase)>,
    }
    fn raw_hold_view(s: &RawHoldState, _: &mut Cx<RawHoldState>) -> El {
        let claim = s.claim_pad;
        col()
            .size(300.0, 200.0)
            .child(
                el().key("btn")
                    .size(200.0, 80.0)
                    .on_press(|s: &mut RawHoldState| s.taps += 1)
                    .on_secondary_press(|s: &mut RawHoldState, _, _| s.secondary += 1)
                    .on_pressing_change(|s: &mut RawHoldState, on, _| s.pressing.push(on)),
            )
            .child(
                el().key("pad")
                    .size(200.0, 80.0)
                    .on_touch(move |s: &mut RawHoldState, ev: crate::TouchEvent, _| {
                        s.raw_seen.push((ev.id, ev.phase));
                        claim
                    }),
            )
    }

    // 1. Declining on_touch second finger arrives right before the hold deadline frame:
    //    must defer fire_touch_hold until raw dispatch runs so finger 2 cancels finger 1's hold.
    let mut rt = Runtime::new(RawHoldState::default(), raw_hold_view, (300.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 80.0, 40.0, 0.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pressing, [true]);
    assert!(rt.pointer.touch.hold_deadline().is_some());

    // Finger 2 lands on declining on_touch pad (queued in frame.queue); next frame crosses LONG_PRESS.
    rt.frame(0.49);
    rt.touch(2, TouchPhase::Started, 80.0, 120.0, 0.49);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.secondary, 0, "declined raw second finger must cancel pending hold before menu fires");
    assert_eq!(rt.state.taps, 0);
    assert_eq!(rt.state.pressing, [true, false]);
    assert_eq!(rt.pointer.touch.single().map(|f| f.mode), Some(Mode::MultiPending { scroll: None }));
    assert!(!rt.core().touch_in_menu());
    assert_eq!(rt.state.raw_seen, [(2, TouchPhase::Started)]);

    // Reverse lift order drains finger 2 cleanly with zero tap.
    rt.touch(1, TouchPhase::Ended, 80.0, 40.0, 0.6);
    assert!(rt.touching() && rt.core().touch_suppresses_activation());
    rt.touch(2, TouchPhase::Ended, 80.0, 120.0, 0.61);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.taps, rt.state.secondary), (0, 0));
    assert!(!rt.touching());

    // 2. Claiming on_touch pad on finger 2 right at the hold deadline still lets finger 1's
    //    long-press context menu fire on that same frame.
    let mut rt_claim = Runtime::new(
        RawHoldState { claim_pad: true, ..Default::default() },
        raw_hold_view,
        (300.0, 200.0),
        Env::default(),
    );
    rt_claim.frame(0.0);
    rt_claim.touch(1, TouchPhase::Started, 80.0, 40.0, 0.0);
    rt_claim.frame(0.0);
    rt_claim.frame(0.49);
    rt_claim.touch(2, TouchPhase::Started, 80.0, 120.0, 0.49);
    rt_claim.frame(1.0 / 60.0);
    assert_eq!(rt_claim.state.secondary, 1, "claimed raw on_touch finger must not block unrelated long-press");
    assert!(rt_claim.core().touch_in_menu());
    rt_claim.touch(1, TouchPhase::Ended, 80.0, 40.0, 0.6);
    rt_claim.touch(2, TouchPhase::Ended, 80.0, 120.0, 0.61);
    rt_claim.frame(1.0 / 60.0);
    assert_eq!(rt_claim.state.taps, 0);
    assert!(!rt_claim.touching());
}

#[test]
fn same_timestamp_parallel_slide_keeps_zero_rotation_and_unit_scale_in_both_orders() {
    for reverse in [false, true] {
        // 1. Parallel slides (40 pt, then 80 pt, span 160 pt) would cross ROTATE_SLOP_DEG (~14 deg)
        //    and SPAN_SLOP (~18.9 pt) if stepped separately; shared timestamp yields pan only.
        let mut rt = rig(CanvasState::all());
        rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        rt.frame(0.016);
        let pair = if reverse { [(2, 230.0), (1, 70.0)] } else { [(1, 70.0), (2, 230.0)] };
        for (phase, y, t) in [(TouchPhase::Moved, 160.0, 0.016), (TouchPhase::Moved, 80.0, 0.032), (TouchPhase::Ended, 80.0, 0.048)] {
            rt.touch(pair[0].0, phase, pair[0].1, y, t);
            if phase == TouchPhase::Moved { assert!(rt.has_pending_input()); }
            rt.touch(pair[1].0, phase, pair[1].1, y, t);
            rt.frame(0.016);
            assert_eq!((rt.state.angle, rt.state.zoom, rt.has_pending_input()), (0.0, 1.0, false), "reverse={reverse} y={y}");
        }
        assert!(approx(rt.state.pan[0], 0.0) && approx(rt.state.pan[1], -(120.0 - PAN_SLOP)) && !rt.touching());
        assert!(rt.state.log.iter().all(|e| matches!(e, EvKind::Wheel(_))), "reverse={reverse}: {:?}", rt.state.log);

        // 2. Genuine symmetric +30 deg CCW twist at a shared timestamp rotates without pan or zoom.
        let mut rot = rig(CanvasState::all());
        let (dx, dy) = (60.0 * 30.0_f32.to_radians().cos(), 60.0 * 30.0_f32.to_radians().sin());
        rot.touch(1, TouchPhase::Started, 90.0, 150.0, 0.0);
        rot.touch(2, TouchPhase::Started, 210.0, 150.0, 0.0);
        let pts = if reverse { [(2, 150.0 + dx, 150.0 - dy), (1, 150.0 - dx, 150.0 + dy)] } else { [(1, 150.0 - dx, 150.0 + dy), (2, 150.0 + dx, 150.0 - dy)] };
        for (phase, t) in [(TouchPhase::Moved, 0.016), (TouchPhase::Ended, 0.032)] {
            for (id, x, y) in pts { rot.touch(id, phase, x, y, t); }
        }
        rot.frame(0.016);
        assert!((rot.state.angle - (30.0 - ROTATE_SLOP_DEG)).abs() < 0.05, "reverse={reverse}: {}", rot.state.angle);
        assert!(approx(rot.state.zoom, 1.0) && approx(rot.state.pan[0], 0.0) && approx(rot.state.pan[1], 0.0));
        assert_eq!(rot.state.log.len(), 3);
        assert!(rot.state.log.iter().all(|e| matches!(e, EvKind::Rotate(_))), "reverse={reverse}: {:?}", rot.state.log);
    }
    // 3. Same-timestamp Moved + Ended at the shifted parallel position stays at 0 deg and 1.0 scale.
    let mut end = rig(CanvasState::all());
    for (id, p, x, y, t) in [(1, TouchPhase::Started, 70.0, 200.0, 0.0), (2, TouchPhase::Started, 230.0, 200.0, 0.0), (1, TouchPhase::Moved, 70.0, 160.0, 0.016), (2, TouchPhase::Ended, 230.0, 160.0, 0.016), (1, TouchPhase::Ended, 70.0, 160.0, 0.016)] {
        end.touch(id, p, x, y, t);
    }
    end.frame(0.016);
    assert_eq!((end.state.angle, end.state.zoom), (0.0, 1.0));
    assert!(approx(end.state.pan[1], -(40.0 - PAN_SLOP)));
}
