use winit::dpi::PhysicalPosition;
use winit::event::{MouseScrollDelta, MouseScrollSource};

use crate::input::host_events::{
    CompactOptF32, WheelInput, WheelOutcome, line_delta_is_notch_for_source,
    to_wheel_scroll_delta, wheel_core, wheel_source_kind,
};
use crate::{
    Cx, El, Env, GesturePhase, Mods, Runtime, ScrollSnapAlign, ScrollSnapType, ScrollSpec, col, el,
    row,
};

const DT: f64 = 1.0 / 60.0;
const LINUX_LINE_POINTS: f32 = 120.0;

fn board_view(_: &(), _: &mut Cx<()>) -> El {
    col().size(200.0, 200.0).child(
        col().key("board").size(200.0, 200.0).scroll_xy().child(el().size(2000.0, 2000.0)),
    )
}

fn new_board_rt() -> Runtime<()> {
    let mut rt = Runtime::new((), board_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    rt
}

fn scroll_y(rt: &Runtime<()>) -> f64 {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("board"))
        .expect("board scroll viewport")
        .id;
    rt.core().semantic_view().scroll_state(id).expect("scroll state").offset
}

fn send_with_source(
    rt: &mut Runtime<()>,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    is_macos: bool,
    is_win_or_linux: bool,
) {
    let (dx, dy) =
        crate::runtime::wheel_delta(to_wheel_scroll_delta(delta), 1.0, false, LINUX_LINE_POINTS);
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let (ticks_x, ticks) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (CompactOptF32::some(x), CompactOptF32::some(y)),
        MouseScrollDelta::PixelDelta(_) => (CompactOptF32::NONE, CompactOptF32::NONE),
    };
    let notch = line_delta_is_notch_for_source(delta, source, is_macos, is_win_or_linux);
    assert_eq!(
        wheel_core(
            rt.core_mut(),
            WheelInput {
                dx,
                dy,
                ticks,
                ticks_x,
                unrouted_dy: None,
                page: false,
                mods: Mods::default(),
                phase: GesturePhase::Moved,
                cancelled: false,
                precise,
                notch,
                pinch: true,
                source: wheel_source_kind(source, is_macos, is_win_or_linux),
            },
        ),
        WheelOutcome::Scrolled,
    );
}

#[test]
fn line_delta_is_notch_for_source_respects_device_source_and_units() {
    let frac = MouseScrollDelta::LineDelta(0.0, -0.125);
    let whole = MouseScrollDelta::LineDelta(0.0, -1.0);
    let px = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -15.0));

    // Windows / Linux: Wheel eases fractional and whole lines; Touchpad stays 1:1 even on whole lines.
    assert!(line_delta_is_notch_for_source(frac, MouseScrollSource::Wheel, false, true));
    assert!(line_delta_is_notch_for_source(whole, MouseScrollSource::Wheel, false, true));
    assert!(!line_delta_is_notch_for_source(frac, MouseScrollSource::Touchpad, false, true));
    assert!(!line_delta_is_notch_for_source(whole, MouseScrollSource::Touchpad, false, true));

    // Windows / Linux: Unknown preserves the integrality fallback.
    assert!(!line_delta_is_notch_for_source(frac, MouseScrollSource::Unknown, false, true));
    assert!(line_delta_is_notch_for_source(whole, MouseScrollSource::Unknown, false, true));

    // PixelDelta never eases as a notch, even from a Wheel source.
    assert!(!line_delta_is_notch_for_source(px, MouseScrollSource::Wheel, false, true));

    // macOS keeps easing every LineDelta regardless of source.
    assert!(line_delta_is_notch_for_source(
        MouseScrollDelta::LineDelta(0.0, -0.3),
        MouseScrollSource::Unknown,
        true,
        false,
    ));
}

#[test]
fn eight_hires_wheel_fractions_ease_to_same_target_while_touchpad_stays_direct() {
    let mut rt_hires = new_board_rt();
    for i in 1..=8 {
        send_with_source(
            &mut rt_hires,
            MouseScrollDelta::LineDelta(0.0, -0.125),
            MouseScrollSource::Wheel,
            false,
            true,
        );
        assert!(rt_hires.frame(DT), "packet {i}/8 must keep easing on WheelCurve");
        let y = scroll_y(&rt_hires);
        let expected_target = f64::from(i) * 15.0;
        assert!(y > 0.0 && y < expected_target, "packet {i}/8 offset {y} not in (0, {expected_target})");
    }
    let mut hires_settled = false;
    for _ in 0..60 {
        if !rt_hires.frame(DT) {
            hires_settled = true;
            break;
        }
    }
    assert!(hires_settled, "high-res wheel ease must settle idle");

    let mut rt_whole = new_board_rt();
    send_with_source(
        &mut rt_whole,
        MouseScrollDelta::LineDelta(0.0, -1.0),
        MouseScrollSource::Wheel,
        false,
        true,
    );
    assert!(rt_whole.frame(DT), "whole wheel notch must ease on WheelCurve");
    let mut whole_settled = false;
    for _ in 0..60 {
        if !rt_whole.frame(DT) {
            whole_settled = true;
            break;
        }
    }
    assert!(whole_settled, "whole wheel ease must settle idle");
    assert!((scroll_y(&rt_hires) - 120.0).abs() < 1e-3, "got {}", scroll_y(&rt_hires));
    assert!(
        (scroll_y(&rt_hires) - scroll_y(&rt_whole)).abs() < 1e-3,
        "hires={} whole={}",
        scroll_y(&rt_hires),
        scroll_y(&rt_whole),
    );

    // Touchpad LineDelta stays 1:1 (preserving line units, not converted to PixelDelta) even on whole lines.
    let mut rt_pad = new_board_rt();
    send_with_source(
        &mut rt_pad,
        MouseScrollDelta::LineDelta(0.0, -0.125),
        MouseScrollSource::Touchpad,
        false,
        true,
    );
    assert!(!rt_pad.frame(DT), "fractional touchpad line delta must land 1:1");
    assert!((scroll_y(&rt_pad) - 15.0).abs() < 1e-3, "got {}", scroll_y(&rt_pad));

    send_with_source(
        &mut rt_pad,
        MouseScrollDelta::LineDelta(0.0, -1.0),
        MouseScrollSource::Touchpad,
        false,
        true,
    );
    assert!(!rt_pad.frame(DT), "whole-line touchpad delta must land 1:1");
    assert!((scroll_y(&rt_pad) - 135.0).abs() < 1e-3, "got {}", scroll_y(&rt_pad));
}

#[cfg(any(
    target_os = "windows",
    all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))),
))]
#[test]
fn wheel_from_delta_with_source_preserves_notched_run_and_ticks() {
    use crate::WheelEvent;
    use crate::input::host_events::wheel_from_delta_with_source;

    fn capture(deltas: &[(MouseScrollDelta, MouseScrollSource)]) -> Vec<WheelEvent> {
        fn view(_: &Vec<WheelEvent>, _: &mut Cx<Vec<WheelEvent>>) -> El {
            el().size(200.0, 200.0).hit().on_wheel(|seen: &mut Vec<WheelEvent>, ev, _| {
                seen.push(ev);
                true
            })
        }
        let mut rt = Runtime::new(Vec::new(), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.core_mut().set_wheel_line(Some(LINUX_LINE_POINTS));
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);
        for &(delta, source) in deltas {
            assert_eq!(
                wheel_from_delta_with_source(
                    rt.core_mut(),
                    delta,
                    source,
                    GesturePhase::Moved,
                    false,
                    1.0,
                    Mods::default(),
                ),
                WheelOutcome::Scrolled,
            );
            rt.frame(DT);
        }
        rt.state
    }

    let wheel_events = capture(&[
        (MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel),
        (MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel),
    ]);
    assert_eq!(wheel_events.len(), 2);
    for ev in wheel_events {
        assert!(ev.notch && !ev.precise);
        assert_eq!(ev.ticks, Some(-0.125));
        assert!((ev.dy - (-15.0)).abs() < 1e-3, "got {}", ev.dy);
    }

    let pad_frac = capture(&[(MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Touchpad)]);
    assert!(!pad_frac[0].notch && !pad_frac[0].precise);
    assert_eq!(pad_frac[0].ticks, Some(-0.125));
    assert!((pad_frac[0].dy - (-15.0)).abs() < 1e-3, "got {}", pad_frac[0].dy);

    let pad_whole = capture(&[(MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Touchpad)]);
    assert!(!pad_whole[0].notch && !pad_whole[0].precise);
    assert_eq!(pad_whole[0].ticks, Some(-1.0));

    let unk_frac = capture(&[(MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Unknown)]);
    assert!(!unk_frac[0].notch && !unk_frac[0].precise);

    let unk_whole = capture(&[(MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Unknown)]);
    assert!(unk_whole[0].notch && !unk_whole[0].precise);

    let switched = capture(&[
        (MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Touchpad),
        (MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel),
        (MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Touchpad),
        (MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Unknown),
    ]);
    assert!(!switched[0].notch);
    assert!(switched[1].notch && !switched[1].precise && switched[1].ticks == Some(-0.125));
    assert!(!switched[2].notch);
    assert!(!switched[3].notch && switched[3].precise && switched[3].ticks.is_none());
}

fn settle_frames(rt: &mut Runtime<()>, max_frames: usize) -> bool {
    for _ in 0..max_frames {
        if !rt.frame(DT) {
            return true;
        }
    }
    false
}

fn scroll_xy(rt: &Runtime<()>, key: &str) -> (f64, f64) {
    let id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("snap scroll viewport")
        .id;
    let st = rt.core().semantic_view().scroll_state(id).expect("scroll state");
    (st.offset, st.x.offset)
}

#[test]
fn eight_hires_wheel_fractions_advance_one_mandatory_snap_slide() {
    fn snap_y_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .child(col().w_full().children((0..10).map(|_| {
                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    fn new_snap_y() -> Runtime<()> {
        let mut rt = Runtime::new((), snap_y_view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.pointer_move(100.0, 100.0);
        rt
    }

    let mut rt_whole = new_snap_y();
    send_with_source(&mut rt_whole, MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Wheel, false, true);
    assert!(rt_whole.frame(DT));
    assert!(settle_frames(&mut rt_whole, 60));
    assert!((scroll_xy(&rt_whole, "snap").0 - 200.0).abs() < 1e-3);

    // 8 x 0.125 detents advance 1 slide (200 pt), not 8 slides (1600 pt).
    let mut rt_hires = new_snap_y();
    for i in 1..=7 {
        send_with_source(&mut rt_hires, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt_hires.frame(DT);
        assert_eq!(scroll_xy(&rt_hires, "snap").0, 0.0, "packet {i}/8 must not advance slide early");
    }
    send_with_source(&mut rt_hires, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    assert!(rt_hires.frame(DT), "8th fractional packet must ease to next snap stop");
    assert!(settle_frames(&mut rt_hires, 60));
    assert!((scroll_xy(&rt_hires, "snap").0 - scroll_xy(&rt_whole, "snap").0).abs() < 1e-3);

    // 8 more packets advance to slide 2 (400 pt).
    for _ in 0..8 {
        send_with_source(&mut rt_hires, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt_hires.frame(DT);
    }
    assert!(settle_frames(&mut rt_hires, 60));
    assert!((scroll_xy(&rt_hires, "snap").0 - 400.0).abs() < 1e-3);

    // Direction reversal clears prior partial accumulation before stepping back to slide 1 (200 pt).
    for _ in 0..3 {
        send_with_source(&mut rt_hires, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt_hires.frame(DT);
    }
    assert!((scroll_xy(&rt_hires, "snap").0 - 400.0).abs() < 1e-3);
    for _ in 0..8 {
        send_with_source(&mut rt_hires, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
        rt_hires.frame(DT);
    }
    assert!(settle_frames(&mut rt_hires, 60));
    assert!((scroll_xy(&rt_hires, "snap").0 - 200.0).abs() < 1e-3);

    // Non-gliding mode (wheel_glide(false)) also advances 1 slide per 8 sub-detent packets.
    let mut rt_noglide = new_snap_y();
    rt_noglide.set_wheel_glide(false);
    for _ in 0..7 {
        send_with_source(&mut rt_noglide, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        assert!(!rt_noglide.frame(DT));
        assert_eq!(scroll_xy(&rt_noglide, "snap").0, 0.0);
    }
    send_with_source(&mut rt_noglide, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    assert!(!rt_noglide.frame(DT));
    assert!((scroll_xy(&rt_noglide, "snap").0 - 200.0).abs() < 1e-3);

    // Horizontal mandatory snap (direct horizontal tilt wheel and vertical scroll_x_wheel).
    fn snap_x_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll_x()
                .scroll_x_wheel(true)
                .scroll_snap_type(ScrollSnapType::x_mandatory())
                .child(row().h_full().children((0..10).map(|_| {
                    el().w(200.0).h_full().scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt_x = Runtime::new((), snap_x_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    rt_x.pointer_move(100.0, 100.0);
    for _ in 0..8 {
        send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(-0.125, 0.0), MouseScrollSource::Wheel, false, true);
        rt_x.frame(DT);
    }
    assert!(settle_frames(&mut rt_x, 60));
    assert!((scroll_xy(&rt_x, "snap").1 - 200.0).abs() < 1e-3);

    for _ in 0..8 {
        send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt_x.frame(DT);
    }
    assert!(settle_frames(&mut rt_x, 60));
    assert!((scroll_xy(&rt_x, "snap").1 - 400.0).abs() < 1e-3);
}

#[test]
fn known_source_overrides_wheel_lock_latch_while_unknown_stays_latched() {
    let mut rt = new_board_rt();
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Touchpad, false, true);
    assert!(!rt.frame(DT));
    assert!((scroll_y(&rt) - 15.0).abs() < 1e-3);

    // 50 ms later (well within RUN_IDLE = 500 ms), a known Wheel packet must ease rather than stay latched Precise.
    rt.frame(0.05);
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    assert!(rt.frame(DT), "known Wheel must break Precise latch within 500 ms");
    let mid = scroll_y(&rt);
    assert!(mid > 15.0 && mid < 30.0, "expected mid-ease offset in (15, 30), got {mid}");
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_y(&rt) - 30.0).abs() < 1e-3);

    // Switching back to a known Touchpad stays direct 1:1 immediately.
    rt.frame(0.05);
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Touchpad, false, true);
    assert!(!rt.frame(DT), "known Touchpad must stay direct 1:1");
    assert!((scroll_y(&rt) - 150.0).abs() < 1e-3);

    // An Unknown whole-line delta within 500 ms of a Touchpad stays latched Precise (1:1).
    rt.frame(0.05);
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Unknown, false, true);
    assert!(!rt.frame(DT), "unknown whole-line delta must stay latched Precise within 500 ms");
    assert!((scroll_y(&rt) - 270.0).abs() < 1e-3);
}

#[test]
fn proximity_snap_moves_immediately_on_fractional_wheel_packet() {
    fn snap_prox_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(300.0, 300.0).child(
            col()
                .key("snap")
                .size(300.0, 300.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_proximity())
                .child(col().w_full().children((0..3).map(|_| {
                    el().w_full().h(400.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt = Runtime::new((), snap_prox_view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);

    // Single 0.125 detent (15 pt) must move immediately on Proximity (not wait for 8 packets).
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    assert!(rt.frame(DT), "proximity snap must ease immediately on first fractional packet");
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_xy(&rt, "snap").0 - 15.0).abs() < 1e-3, "got {}", scroll_xy(&rt, "snap").0);
}

#[test]
fn macos_slow_fractional_click_advances_mandatory_snap_immediately() {
    fn snap_y_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .child(col().w_full().children((0..5).map(|_| {
                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt = Runtime::new((), snap_y_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    // macOS AppKit sends fractional accelerated deltas (e.g. -0.1) for a single slow physical click.
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.1), MouseScrollSource::Unknown, true, false);
    assert!(rt.frame(DT), "macOS slow fractional click must ease immediately to next slide");
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_xy(&rt, "snap").0 - 200.0).abs() < 1e-3, "got {}", scroll_xy(&rt, "snap").0);

    // Queued via a declined on_wheel handler (Action::Wheel) preserves sub_detent for both macOS and hi-res.
    fn snap_y_declined(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .on_wheel(|_: &mut (), _, _| false)
                .child(col().w_full().children((0..5).map(|_| {
                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt_mac_q = Runtime::new((), snap_y_declined, (200.0, 200.0), Env::new(true, 1.0));
    rt_mac_q.frame(0.0);
    rt_mac_q.pointer_move(100.0, 100.0);
    send_with_source(&mut rt_mac_q, MouseScrollDelta::LineDelta(0.0, -0.1), MouseScrollSource::Unknown, true, false);
    rt_mac_q.frame(DT);
    assert!(settle_frames(&mut rt_mac_q, 60));
    assert!((scroll_xy(&rt_mac_q, "snap").0 - 200.0).abs() < 1e-3);

    let mut rt_hires_q = Runtime::new((), snap_y_declined, (200.0, 200.0), Env::new(true, 1.0));
    rt_hires_q.frame(0.0);
    rt_hires_q.pointer_move(100.0, 100.0);
    for _ in 0..7 {
        send_with_source(&mut rt_hires_q, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt_hires_q.frame(DT);
        assert_eq!(scroll_xy(&rt_hires_q, "snap").0, 0.0);
    }
    send_with_source(&mut rt_hires_q, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    rt_hires_q.frame(DT);
    assert!(settle_frames(&mut rt_hires_q, 60));
    assert!((scroll_xy(&rt_hires_q, "snap").0 - 200.0).abs() < 1e-3);
}

#[test]
fn mandatory_snap_accumulator_resets_after_run_idle() {
    fn snap_y_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .child(col().w_full().children((0..5).map(|_| {
                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt = Runtime::new((), snap_y_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert_eq!(scroll_xy(&rt, "snap").0, 0.0);

    // Advance past RUN_IDLE (0.5 s); prior 0.5 detent expires.
    rt.frame(1.0);
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert_eq!(scroll_xy(&rt, "snap").0, 0.0, "expired partial detent must not carry over past RUN_IDLE");

    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_xy(&rt, "snap").0 - 200.0).abs() < 1e-3);
}

#[test]
fn mandatory_snap_clears_opposite_ticks_on_blocked_edge_and_chaining() {
    fn snap_y_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_snap_type(ScrollSnapType::y_mandatory())
                .child(col().w_full().children((0..5).map(|_| {
                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    // 1. Vertical blocked top edge: 4 down, 1 up into wall, 4 down must not sum to 1.0.
    let mut rt = Runtime::new((), snap_y_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
    rt.frame(DT);
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert_eq!(scroll_xy(&rt, "snap").0, 0.0, "reversing into blocked top edge must clear prior ticks");
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_xy(&rt, "snap").0 - 200.0).abs() < 1e-3);

    // 2. Horizontal blocked left edge (past WHEEL_IDLE so wheel_scroll_pick runs, within RUN_IDLE).
    fn snap_x_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("snap")
                .size(200.0, 200.0)
                .scroll_x()
                .scroll_snap_type(ScrollSnapType::x_mandatory())
                .child(row().h_full().children((0..5).map(|_| {
                    el().w(200.0).h_full().scroll_snap_align(ScrollSnapAlign::Start)
                }))),
        )
    }
    let mut rt_x = Runtime::new((), snap_x_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_x.frame(0.0);
    rt_x.pointer_move(100.0, 100.0);
    for _ in 0..4 {
        send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(-0.125, 0.0), MouseScrollSource::Wheel, false, true);
        rt_x.frame(DT);
    }
    rt_x.frame(0.15);
    send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(0.125, 0.0), MouseScrollSource::Wheel, false, true);
    rt_x.frame(DT);
    for _ in 0..4 {
        send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(-0.125, 0.0), MouseScrollSource::Wheel, false, true);
        rt_x.frame(DT);
    }
    assert_eq!(scroll_xy(&rt_x, "snap").1, 0.0, "reversing into blocked left edge must clear prior ticks");
    for _ in 0..4 {
        send_with_source(&mut rt_x, MouseScrollDelta::LineDelta(-0.125, 0.0), MouseScrollSource::Wheel, false, true);
        rt_x.frame(DT);
    }
    assert!(settle_frames(&mut rt_x, 60));
    assert!((scroll_xy(&rt_x, "snap").1 - 200.0).abs() < 1e-3);

    // 3. Nested chaining: inner mandatory container at bottom (200) accumulates 4 up, then 1 down
    //    chains to outer; inner's upward remainder is cleared even while staying within RUN_IDLE.
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(
            col()
                .key("outer")
                .size(200.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .w_full()
                        .child(
                            col()
                                .key("inner")
                                .size(200.0, 200.0)
                                .scroll(ScrollSpec { stick_bottom: false })
                                .scroll_snap_type(ScrollSnapType::y_mandatory())
                                .child(col().w_full().children((0..2).map(|_| {
                                    el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
                                }))),
                        )
                        .child(el().w_full().h(600.0)),
                ),
        )
    }
    let mut rt_c = Runtime::new((), nested_view, (200.0, 200.0), Env::new(true, 1.0));
    rt_c.frame(0.0);
    rt_c.pointer_move(100.0, 100.0);
    send_with_source(&mut rt_c, MouseScrollDelta::LineDelta(0.0, -1.0), MouseScrollSource::Wheel, false, true);
    assert!(settle_frames(&mut rt_c, 60));
    assert!((scroll_xy(&rt_c, "inner").0 - 200.0).abs() < 1e-3);
    assert_eq!(scroll_xy(&rt_c, "outer").0, 0.0);
    rt_c.frame(1.0);

    for _ in 0..4 {
        send_with_source(&mut rt_c, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
        rt_c.frame(DT);
    }
    send_with_source(&mut rt_c, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
    rt_c.frame(DT);
    assert!(scroll_xy(&rt_c, "outer").0 > 0.0, "downward tick at inner bottom must chain to outer");
    assert!((scroll_xy(&rt_c, "inner").0 - 200.0).abs() < 1e-3);

    // Move pointer past RUN_SLOP (10 pt) to release outer's vertical run without waiting RUN_IDLE.
    rt_c.pointer_move(120.0, 120.0);
    for _ in 0..4 {
        send_with_source(&mut rt_c, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
        rt_c.frame(DT);
    }
    assert!((scroll_xy(&rt_c, "inner").0 - 200.0).abs() < 1e-3, "chaining down must clear inner's upward remainder");
    for _ in 0..4 {
        send_with_source(&mut rt_c, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
        rt_c.frame(DT);
    }
    assert!(settle_frames(&mut rt_c, 60));
    assert!(scroll_xy(&rt_c, "inner").0.abs() < 1e-3);
}

#[test]
fn cross_axis_scroll_x_wheel_chain_clears_vertical_snap_ticks() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let inner = col()
            .key("inner")
            .size(200.0, 200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_snap_type(ScrollSnapType::y_mandatory())
            .child(col().w_full().children((0..3).map(|_| {
                el().w_full().h(200.0).scroll_snap_align(ScrollSnapAlign::Start)
            })));
        col().size(200.0, 200.0).child(
            col()
                .key("outer")
                .size(200.0, 200.0)
                .scroll_x()
                .scroll_x_wheel(true)
                .child(
                    row()
                        .h_full()
                        .child(el().w(200.0).h_full())
                        .child(inner)
                        .child(el().w(200.0).h_full()),
                ),
        )
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_x("outer", 200.0));
    assert!(settle_frames(&mut rt, 10));
    rt.pointer_move(100.0, 100.0);
    assert!((scroll_xy(&rt, "outer").1 - 200.0).abs() < 1e-3);
    assert_eq!(scroll_xy(&rt, "inner").0, 0.0);

    // Accumulate 4 x 0.125 down on inner mandatory vertical container at top edge 0.
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert_eq!(scroll_xy(&rt, "inner").0, 0.0);

    // Reverse up into inner's blocked top edge: chains horizontally to scroll_x_wheel outer.
    send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, 0.125), MouseScrollSource::Wheel, false, true);
    rt.frame(DT);
    assert!(scroll_xy(&rt, "outer").1 < 200.0, "upward tick at blocked top edge must chain to outer scroll_x_wheel");
    assert_eq!(scroll_xy(&rt, "inner").0, 0.0);

    // Advance past WHEEL_IDLE (0.1 s) to release horizontal axis lock while staying within RUN_IDLE (0.5 s).
    rt.frame(0.15);
    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert_eq!(scroll_xy(&rt, "inner").0, 0.0, "cross-axis chain must clear inner's prior vertical remainder");

    for _ in 0..4 {
        send_with_source(&mut rt, MouseScrollDelta::LineDelta(0.0, -0.125), MouseScrollSource::Wheel, false, true);
        rt.frame(DT);
    }
    assert!(settle_frames(&mut rt, 60));
    assert!((scroll_xy(&rt, "inner").0 - 200.0).abs() < 1e-3);
}
