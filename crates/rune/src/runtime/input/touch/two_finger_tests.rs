use super::*;
use super::touch_machine::{PAN_SLOP, ROTATE_SLOP_DEG};
use crate::{GesturePhase, MagnifyEvent, RotateEvent, TouchEvent, WheelEvent, el};

struct MultiState {
    claim_pad: bool,
    pan: [f32; 2],
    zoom: f32,
    angle: f32,
    wheels: Vec<WheelEvent>,
    magnifies: Vec<MagnifyEvent>,
    rotates: Vec<RotateEvent>,
    raw_seen: Vec<(u64, TouchPhase)>,
}

impl MultiState {
    fn new(claim_pad: bool) -> Self {
        Self {
            claim_pad,
            pan: [0.0, 0.0],
            zoom: 1.0,
            angle: 0.0,
            wheels: Vec::new(),
            magnifies: Vec::new(),
            rotates: Vec::new(),
            raw_seen: Vec::new(),
        }
    }
}

fn view(_: &MultiState, _: &mut Cx<MultiState>) -> El {
    let chart = el()
        .key("chart")
        .absolute(50.0, 50.0)
        .size(200.0, 200.0)
        .on_wheel(|s: &mut MultiState, ev: WheelEvent, _| {
            s.pan[0] += ev.dx;
            s.pan[1] += ev.dy;
            s.wheels.push(ev);
            true
        })
        .on_magnify(|s: &mut MultiState, ev: MagnifyEvent, _| {
            s.zoom *= 1.0 + ev.delta;
            s.magnifies.push(ev);
            true
        })
        .on_rotate(|s: &mut MultiState, ev: RotateEvent, _| {
            s.angle += ev.degrees;
            s.rotates.push(ev);
            true
        });
    let pad = el()
        .key("pad")
        .absolute(280.0, 280.0)
        .size(80.0, 80.0)
        .on_touch(|s: &mut MultiState, ev: TouchEvent, _| {
            s.raw_seen.push((ev.id, ev.phase));
            s.claim_pad
        });
    el().w_full().h_full().child(chart).child(pad)
}

fn rig(claim_pad: bool) -> Runtime<MultiState> {
    let mut rt = Runtime::new(MultiState::new(claim_pad), view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn approx(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-3
}

#[test]
fn same_timestamp_parallel_slide_keeps_zero_rotation_and_unit_scale_in_both_orders() {
    for reverse in [false, true] {
        // 1. Parallel slides (40 pt, then 80 pt, span 160 pt) would cross ROTATE_SLOP_DEG (~14 deg)
        //    and SPAN_SLOP (~18.9 pt) if stepped separately; shared timestamp yields pan only.
        let mut rt = rig(false);
        rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        rt.frame(0.016);
        let pair = if reverse { [(2, 230.0), (1, 70.0)] } else { [(1, 70.0), (2, 230.0)] };
        for (phase, y, t) in [
            (TouchPhase::Moved, 160.0, 0.016),
            (TouchPhase::Moved, 80.0, 0.032),
            (TouchPhase::Ended, 80.0, 0.048),
        ] {
            rt.touch(pair[0].0, phase, pair[0].1, y, t);
            if phase == TouchPhase::Moved {
                assert!(rt.has_pending_input());
            }
            rt.touch(pair[1].0, phase, pair[1].1, y, t);
            rt.frame(0.016);
            assert_eq!((rt.state.angle, rt.state.zoom, rt.has_pending_input()), (0.0, 1.0, false), "reverse={reverse} y={y}");
        }
        assert!(approx(rt.state.pan[0], 0.0) && approx(rt.state.pan[1], -(120.0 - PAN_SLOP)) && !rt.touching());
        assert!(rt.state.magnifies.is_empty() && rt.state.rotates.is_empty());

        // 2. Genuine symmetric +30 deg CCW twist at a shared timestamp rotates without pan or zoom.
        let mut rot = rig(false);
        let (dx, dy) = (60.0 * 30.0_f32.to_radians().cos(), 60.0 * 30.0_f32.to_radians().sin());
        rot.touch(1, TouchPhase::Started, 90.0, 150.0, 0.0);
        rot.touch(2, TouchPhase::Started, 210.0, 150.0, 0.0);
        let pts = if reverse {
            [(2, 150.0 + dx, 150.0 - dy), (1, 150.0 - dx, 150.0 + dy)]
        } else {
            [(1, 150.0 - dx, 150.0 + dy), (2, 150.0 + dx, 150.0 - dy)]
        };
        for (phase, t) in [(TouchPhase::Moved, 0.016), (TouchPhase::Ended, 0.032)] {
            for (id, x, y) in pts {
                rot.touch(id, phase, x, y, t);
            }
        }
        rot.frame(0.016);
        assert!((rot.state.angle - (30.0 - ROTATE_SLOP_DEG)).abs() < 0.05, "reverse={reverse}: {}", rot.state.angle);
        assert!(approx(rot.state.zoom, 1.0) && approx(rot.state.pan[0], 0.0) && approx(rot.state.pan[1], 0.0));
        assert_eq!(rot.state.rotates.len(), 3);
        assert!(rot.state.wheels.is_empty() && rot.state.magnifies.is_empty());
    }

    // 3. Same-timestamp Moved + Ended at the shifted parallel position stays at 0 deg and 1.0 scale.
    let mut end = rig(false);
    for (id, p, x, y, t) in [
        (1, TouchPhase::Started, 70.0, 200.0, 0.0),
        (2, TouchPhase::Started, 230.0, 200.0, 0.0),
        (1, TouchPhase::Moved, 70.0, 160.0, 0.016),
        (2, TouchPhase::Ended, 230.0, 160.0, 0.016),
        (1, TouchPhase::Ended, 70.0, 160.0, 0.016),
    ] {
        end.touch(id, p, x, y, t);
    }
    end.frame(0.016);
    assert_eq!((end.state.angle, end.state.zoom), (0.0, 1.0));
    assert!(approx(end.state.pan[1], -(40.0 - PAN_SLOP)));
}

#[test]
fn same_timestamp_move_then_cancelled_discards_half_sample_without_activating_gestures() {
    // 1. Armed channels: same-timestamp Cancelled (either finger) and non-finite Cancelled drop the
    //    buffered half-sample instead of emitting Began/Moved + cancelled Ended.
    for (cancel_id, cancel_time) in [(2u64, 0.016), (1, 0.016), (2, f64::NAN)] {
        let mut rt = rig(false);
        rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        rt.touch(1, TouchPhase::Moved, 70.0, 160.0, 0.016);
        rt.touch(cancel_id, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        rt.touch(3 - cancel_id, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        rt.frame(0.016);
        assert!(rt.state.wheels.is_empty(), "cancel_id={cancel_id} t={cancel_time}");
        assert!(rt.state.magnifies.is_empty(), "cancel_id={cancel_id} t={cancel_time}");
        assert!(rt.state.rotates.is_empty(), "cancel_id={cancel_id} t={cancel_time}");
        assert_eq!((rt.state.angle, rt.state.zoom, rt.touching(), rt.has_pending_input()), (0.0, 1.0, false, false));
    }

    // 2. Active pan from an earlier completed sample closes cleanly with cancelled Ended, while the
    //    subsequent same-timestamp half-sample is discarded without activating rotate or adding pan.
    let mut rt = rig(false);
    rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
    rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
    rt.touch(1, TouchPhase::Moved, 70.0, 160.0, 0.016);
    rt.touch(2, TouchPhase::Moved, 230.0, 160.0, 0.016);
    rt.touch(1, TouchPhase::Moved, 70.0, 120.0, 0.032);
    rt.touch(2, TouchPhase::Cancelled, 0.0, 0.0, 0.032);
    rt.touch(1, TouchPhase::Cancelled, 0.0, 0.0, 0.032);
    rt.frame(0.016);
    assert_eq!(rt.state.wheels.last().map(|w| (w.phase, w.cancelled)), Some((GesturePhase::Ended, true)));
    assert!(approx(rt.state.pan[1], -(40.0 - PAN_SLOP)));
    assert!(rt.state.rotates.is_empty() && rt.state.magnifies.is_empty());
    assert_eq!((rt.state.angle, rt.state.zoom, rt.touching()), (0.0, 1.0, false));
}

#[test]
fn raw_touch_third_contact_interleave_defers_flush_until_partner_replays() {
    for claim_pad in [true, false] {
        // 1. Third contact over an on_touch pad queues the second same-timestamp move behind it in
        //    FIFO order; frame start must defer flushing until replay pairs both contacts.
        let mut rt = rig(claim_pad);
        rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        rt.frame(0.016);
        rt.touch(1, TouchPhase::Moved, 70.0, 160.0, 0.016);
        rt.touch(3, TouchPhase::Started, 320.0, 320.0, 0.016);
        rt.touch(2, TouchPhase::Moved, 230.0, 160.0, 0.016);
        rt.frame(0.016);
        assert_eq!(rt.state.raw_seen, [(3, TouchPhase::Started)], "claim_pad={claim_pad}");
        assert_eq!((rt.state.angle, rt.state.zoom, rt.has_pending_input()), (0.0, 1.0, false), "claim_pad={claim_pad}");
        assert!(rt.state.rotates.is_empty() && rt.state.magnifies.is_empty(), "claim_pad={claim_pad}");
        assert!(approx(rt.state.pan[1], -(40.0 - PAN_SLOP)), "claim_pad={claim_pad}");
        for (id, x, y) in [(3, 320.0, 320.0), (2, 230.0, 160.0), (1, 70.0, 160.0)] {
            rt.touch(id, TouchPhase::Ended, x, y, 0.032);
        }
        rt.frame(0.016);
        assert_eq!((rt.state.angle, rt.state.zoom, rt.touching()), (0.0, 1.0, false));

        // 2. When no partner arrives behind the third contact (claimed or declined), the buffered
        //    single-finger move still flushes in the same frame after raw-touch replay finishes.
        let mut lone = rig(claim_pad);
        lone.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        lone.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        lone.frame(0.016);
        lone.touch(2, TouchPhase::Moved, 270.0, 200.0, 0.016);
        lone.touch(3, TouchPhase::Started, 320.0, 320.0, 0.016);
        lone.frame(0.016);
        assert!(!lone.state.magnifies.is_empty() && lone.state.zoom > 1.0, "claim_pad={claim_pad}");
        assert!(!lone.has_pending_input(), "claim_pad={claim_pad}");
    }
}

#[test]
fn raw_touch_replay_preserves_non_finite_cancel_timestamp_when_clock_advanced() {
    for cancel_time in [f64::NAN, f64::INFINITY] {
        // 1. token == 0 replay: third contact over on_touch pad queues Cancelled behind it after
        //    input_clock() advances past the buffered 0.016 half-sample.
        let mut rt = rig(true);
        rt.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        rt.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        rt.frame(1.0);
        assert!(rt.core().input_clock() > 0.5);
        rt.touch(1, TouchPhase::Moved, 70.0, 160.0, 0.016);
        rt.touch(3, TouchPhase::Started, 320.0, 320.0, 0.016);
        rt.touch(2, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        rt.touch(1, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        rt.frame(0.016);
        assert!(rt.state.wheels.is_empty(), "token=0 t={cancel_time}");
        assert!(rt.state.magnifies.is_empty(), "token=0 t={cancel_time}");
        assert!(rt.state.rotates.is_empty(), "token=0 t={cancel_time}");
        assert_eq!((rt.state.angle, rt.state.zoom, rt.has_pending_input()), (0.0, 1.0, false));

        // 2. ContactRoute::Declined replay: second contact enters via the declined branch after an
        //    interleaved third contact on the pad (midpoint (195, 260) lies outside chart).
        let mut dec = rig(false);
        dec.frame(1.0);
        dec.touch(1, TouchPhase::Started, 70.0, 200.0, 0.0);
        dec.touch(3, TouchPhase::Started, 320.0, 320.0, 0.0);
        dec.touch(2, TouchPhase::Started, 230.0, 200.0, 0.0);
        dec.touch(1, TouchPhase::Moved, 70.0, 160.0, 0.016);
        dec.touch(2, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        dec.touch(1, TouchPhase::Cancelled, 0.0, 0.0, cancel_time);
        dec.frame(0.016);
        assert!(dec.state.wheels.is_empty(), "declined t={cancel_time}");
        assert!(dec.state.magnifies.is_empty(), "declined t={cancel_time}");
        assert!(dec.state.rotates.is_empty(), "declined t={cancel_time}");
        assert_eq!((dec.state.angle, dec.state.zoom, dec.has_pending_input()), (0.0, 1.0, false));
    }
}
