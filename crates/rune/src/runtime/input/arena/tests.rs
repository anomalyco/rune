use std::cell::Cell;
use std::rc::Rc;

use crate::GesturePhase;

use super::{
    ArenaDecision, ArenaEvent, ArenaMember, ArenaMemberStatus, ArenaOutput, ArenaPointerEvent,
    ArenaResolution, ArenaState, ContactTracker, DEFAULT_DOUBLE_TAP_INTERVAL,
    DEFAULT_LONG_PRESS_DELAY, DoubleTapRecognizer, GestureArena, GestureChannel, GestureDominance,
    LongPressRecognizer, PanAxis, PanRecognizer, PinchRotateRecognizer, RecognizerOutput,
    TapRecognizer,
};

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn down(id: u64, pos: (f32, f32), time: f64) -> ArenaEvent {
    ArenaEvent::Pointer(ArenaPointerEvent::down(id, pos, time))
}

fn mov(id: u64, pos: (f32, f32), time: f64) -> ArenaEvent {
    ArenaEvent::Pointer(ArenaPointerEvent::move_to(id, pos, time))
}

fn up(id: u64, pos: (f32, f32), time: f64) -> ArenaEvent {
    ArenaEvent::Pointer(ArenaPointerEvent::up(id, pos, time))
}

fn cancel(id: u64, pos: (f32, f32), time: f64) -> ArenaEvent {
    ArenaEvent::Pointer(ArenaPointerEvent::cancel(id, pos, time))
}

struct StubMember {
    label: &'static str,
    prio: i32,
    accept_on_down: bool,
    resolution: Rc<Cell<Option<ArenaResolution>>>,
}

impl StubMember {
    fn new(
        label: &'static str,
        prio: i32,
        accept_on_down: bool,
    ) -> (Self, Rc<Cell<Option<ArenaResolution>>>) {
        let resolution = Rc::new(Cell::new(None));
        (
            Self { label, prio, accept_on_down, resolution: Rc::clone(&resolution) },
            resolution,
        )
    }
}

impl ArenaMember for StubMember {
    fn name(&self) -> &'static str {
        self.label
    }

    fn priority(&self) -> i32 {
        self.prio
    }

    fn on_event(
        &mut self,
        event: &ArenaEvent,
        _contacts: &ContactTracker,
        _out: &mut Vec<RecognizerOutput>,
    ) -> ArenaDecision {
        if self.accept_on_down
            && matches!(event, ArenaEvent::Pointer(e) if e.kind == super::ArenaPointerKind::Down)
        {
            ArenaDecision::Accept
        } else {
            ArenaDecision::Pending
        }
    }

    fn on_resolve(&mut self, resolution: ArenaResolution, out: &mut Vec<RecognizerOutput>) {
        self.resolution.set(Some(resolution));
        if resolution == ArenaResolution::Accepted {
            out.push(RecognizerOutput::Tap { pos: (self.prio as f32, 0.0), time: 0.0 });
        }
    }

    fn reset(&mut self) {
        self.resolution.set(None);
    }
}

#[test]
fn exclusive_single_vs_double_tap_resolves_single_after_timeout() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let dbl = arena.add(DoubleTapRecognizer::new());

    assert!(arena.dispatch(down(1, (100.0, 100.0), 0.0)).is_empty());
    let on_up = arena.dispatch(up(1, (101.0, 100.0), 0.08));
    assert!(on_up.is_empty(), "single tap must wait for double-tap window expiry");
    assert_eq!(arena.state(), ArenaState::Held);
    assert!(arena.is_held());

    let expected_deadline = 0.08 + DEFAULT_DOUBLE_TAP_INTERVAL;
    let deadline = arena.next_deadline().expect("double-tap hold deadline armed");
    assert!((deadline - expected_deadline).abs() < 1e-9);

    // Tick just before expiry: still held, nothing emitted.
    assert!(arena.advance_clock(expected_deadline - 0.01).is_empty());
    assert_eq!(arena.state(), ArenaState::Held);
    assert_eq!(arena.winner(), None);

    // Tick at expiry: double-tap rejects, exclusive single-tap wins once.
    let expired = arena.advance_clock(expected_deadline);
    assert_eq!(
        expired,
        vec![ArenaOutput {
            member: tap,
            output: RecognizerOutput::Tap { pos: (101.0, 100.0), time: 0.08 },
        }]
    );
    assert_eq!(arena.winner(), Some(tap));
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Accepted));
    assert_eq!(arena.member_status(dbl), Some(ArenaMemberStatus::Rejected));
    assert_eq!(arena.state(), ArenaState::Resolved);
    assert!(!arena.is_held());
    assert_eq!(arena.next_deadline(), None);

    // Subsequent ticks never double-fire single tap.
    assert!(arena.advance_clock(expected_deadline + 1.0).is_empty());
}

#[test]
fn exclusive_single_vs_double_tap_resolves_double_without_firing_single() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let dbl = arena.add(DoubleTapRecognizer::new());

    // First tap (contact id 1).
    assert!(arena.dispatch(down(1, (50.0, 60.0), 1.0)).is_empty());
    assert!(arena.dispatch(up(1, (50.0, 60.0), 1.05)).is_empty());
    assert_eq!(arena.state(), ArenaState::Held);

    // Second tap within window using a fresh touch contact id (2) and small offset (< 40 pt).
    assert!(arena.dispatch(down(2, (58.0, 64.0), 1.20)).is_empty());
    let out = arena.dispatch(up(2, (59.0, 64.0), 1.26));
    assert_eq!(
        out,
        vec![ArenaOutput {
            member: dbl,
            output: RecognizerOutput::DoubleTap { pos: (59.0, 64.0), time: 1.26 },
        }]
    );
    assert_eq!(arena.winner(), Some(dbl));
    assert_eq!(arena.member_status(dbl), Some(ArenaMemberStatus::Accepted));
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Rejected));
    assert_eq!(arena.state(), ArenaState::Resolved);

    // Advancing past the original deadline must never fire single tap.
    assert!(arena.advance_clock(2.0).is_empty());
}

#[test]
fn exclusive_single_tap_fires_immediately_when_second_tap_outside_multi_tap_slop() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let dbl = arena.add(DoubleTapRecognizer::new());

    assert!(arena.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!(arena.dispatch(up(1, (10.0, 10.0), 0.04)).is_empty());
    assert_eq!(arena.state(), ArenaState::Held);

    // Second tap 100 pt away (> 40 pt slop): double-tap rejects immediately, tap commits.
    let out = arena.dispatch(down(2, (110.0, 10.0), 0.15));
    assert_eq!(
        out,
        vec![ArenaOutput {
            member: tap,
            output: RecognizerOutput::Tap { pos: (10.0, 10.0), time: 0.04 },
        }]
    );
    assert_eq!(arena.member_status(dbl), Some(ArenaMemberStatus::Rejected));
    assert_eq!(arena.winner(), Some(tap));
}

#[test]
fn exclusive_tap_alone_and_default_immediate_tap_fire_on_release() {
    // Exclusive tap with no double-tap competitor resolves immediately via sweep on release.
    let mut solo = GestureArena::new();
    let solo_tap = solo.add(TapRecognizer::exclusive());
    assert!(solo.dispatch(down(1, (20.0, 30.0), 0.0)).is_empty());
    let solo_out = solo.dispatch(up(1, (20.0, 30.0), 0.05));
    assert_eq!(
        solo_out,
        vec![ArenaOutput {
            member: solo_tap,
            output: RecognizerOutput::Tap { pos: (20.0, 30.0), time: 0.05 },
        }]
    );

    // Default TapRecognizer::new() is immediate, preserving Rune's default on_press semantics.
    let mut imm = GestureArena::new();
    let imm_tap = imm.add(TapRecognizer::new());
    let dbl = imm.add(DoubleTapRecognizer::new());
    assert!(imm.dispatch(down(1, (20.0, 30.0), 0.0)).is_empty());
    let imm_out = imm.dispatch(up(1, (20.0, 30.0), 0.05));
    assert_eq!(imm_out.len(), 1);
    assert_eq!(imm_out[0].member, imm_tap);
    assert_eq!(imm.member_status(dbl), Some(ArenaMemberStatus::Rejected));
}

#[test]
fn double_tap_accept_on_second_down() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let dbl = arena.add(DoubleTapRecognizer::new().with_accept_on_second_down(true));

    assert!(arena.dispatch(down(1, (0.0, 0.0), 0.0)).is_empty());
    assert!(arena.dispatch(up(1, (0.0, 0.0), 0.05)).is_empty());
    let out = arena.dispatch(down(1, (2.0, 1.0), 0.18));
    assert_eq!(
        out,
        vec![ArenaOutput {
            member: dbl,
            output: RecognizerOutput::DoubleTap { pos: (2.0, 1.0), time: 0.18 },
        }]
    );
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Rejected));
}

#[test]
fn pan_rejects_tap_past_slop_and_subtracts_slop() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let dbl = arena.add(DoubleTapRecognizer::new());
    let pan = arena.add(PanRecognizer::new()); // slop = 8.0

    assert!(arena.dispatch(down(1, (100.0, 100.0), 0.0)).is_empty());
    // Within 8 pt slop: all still Pending.
    assert!(arena.dispatch(mov(1, (106.0, 100.0), 0.02)).is_empty());
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Pending));
    assert_eq!(arena.member_status(pan), Some(ArenaMemberStatus::Pending));

    // Past 8 pt slop (dx0 = 20.0 -> excess = 12.0): tap & double-tap reject, pan wins.
    let begin_out = arena.dispatch(mov(1, (120.0, 100.0), 0.04));
    assert_eq!(arena.winner(), Some(pan));
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Rejected));
    assert_eq!(arena.member_status(dbl), Some(ArenaMemberStatus::Rejected));
    assert_eq!(begin_out.len(), 2);
    assert!(matches!(
        begin_out[0].output,
        RecognizerOutput::Pan { phase: GesturePhase::Began, dx: 0.0, dy: 0.0, cancelled: false, .. }
    ));
    match begin_out[1].output {
        RecognizerOutput::Pan { phase: GesturePhase::Moved, dx, dy, total_dx, total_dy, .. } => {
            assert!(approx(dx, 12.0, 1e-4));
            assert!(approx(dy, 0.0, 1e-4));
            assert!(approx(total_dx, 12.0, 1e-4));
            assert!(approx(total_dy, 0.0, 1e-4));
        }
        other => panic!("expected Pan Moved, got {other:?}"),
    }

    let step_out = arena.dispatch(mov(1, (130.0, 105.0), 0.06));
    assert_eq!(step_out.len(), 1);
    match step_out[0].output {
        RecognizerOutput::Pan { phase: GesturePhase::Moved, dx, dy, total_dx, total_dy, .. } => {
            assert!(approx(dx, 10.0, 1e-4));
            assert!(approx(dy, 5.0, 1e-4));
            assert!(approx(total_dx, 22.0, 1e-4));
            assert!(approx(total_dy, 5.0, 1e-4));
        }
        other => panic!("expected Pan Moved, got {other:?}"),
    }

    let end_out = arena.dispatch(up(1, (130.0, 105.0), 0.08));
    assert_eq!(end_out.len(), 1);
    assert!(matches!(
        end_out[0].output,
        RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. }
    ));
}

#[test]
fn directional_pan_axis_claim_and_perpendicular_rejection() {
    let mut arena = GestureArena::new();
    let horiz = arena.add(PanRecognizer::horizontal());
    let vert = arena.add(PanRecognizer::new().with_axis(PanAxis::from_horizontal(false)));

    assert!(arena.dispatch(down(1, (0.0, 0.0), 0.0)).is_empty());
    let out = arena.dispatch(mov(1, (2.0, 15.0), 0.03));
    assert_eq!(arena.winner(), Some(vert));
    assert_eq!(arena.member_status(horiz), Some(ArenaMemberStatus::Rejected));
    assert_eq!(arena.member_status(vert), Some(ArenaMemberStatus::Accepted));
    assert_eq!(out.len(), 2);
    match out[1].output {
        RecognizerOutput::Pan { phase: GesturePhase::Moved, dx, dy, .. } => {
            assert!(approx(dx, 2.0, 1e-4));
            assert!(approx(dy, 7.0, 1e-4));
        }
        other => panic!("expected vertical Pan Moved, got {other:?}"),
    }
}

#[test]
fn long_press_virtual_clock_accepts_and_rejects_tap() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::new());
    let lp = arena.add(LongPressRecognizer::new());

    assert!(arena.dispatch(down(1, (40.0, 40.0), 2.0)).is_empty());
    let deadline = arena.next_deadline().expect("long press deadline set");
    assert!((deadline - (2.0 + DEFAULT_LONG_PRESS_DELAY)).abs() < 1e-9);

    // Small jitter inside 8 pt slop keeps timer armed.
    assert!(arena.dispatch(mov(1, (43.0, 44.0), 2.2)).is_empty());
    assert!(arena.advance_clock(2.49).is_empty());

    // Exact deadline fires LongPress and rejects Tap.
    let fired = arena.advance_clock(2.50);
    assert_eq!(
        fired,
        vec![ArenaOutput {
            member: lp,
            output: RecognizerOutput::LongPress { pos: (43.0, 44.0), time: 2.50 },
        }]
    );
    assert_eq!(arena.winner(), Some(lp));
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Rejected));

    // Releasing after long press must not fire Tap.
    assert!(arena.dispatch(up(1, (43.0, 44.0), 2.7)).is_empty());

    // Reset and verify early release rejects LongPress and fires Tap.
    arena.reset();
    assert!(arena.dispatch(down(2, (40.0, 40.0), 3.0)).is_empty());
    let early = arena.dispatch(up(2, (40.0, 40.0), 3.1));
    assert_eq!(
        early,
        vec![ArenaOutput {
            member: tap,
            output: RecognizerOutput::Tap { pos: (40.0, 40.0), time: 3.1 },
        }]
    );
    assert_eq!(arena.member_status(lp), Some(ArenaMemberStatus::Rejected));
}

#[test]
fn simultaneous_pan_pinch_rotate_via_arena_pairs() {
    let mut arena = GestureArena::new();
    let tap = arena.add(TapRecognizer::exclusive());
    let pan = arena.add(PinchRotateRecognizer::two_finger_pan_only());
    let pinch = arena.add(PinchRotateRecognizer::pinch_only());
    let rotate = arena.add(PinchRotateRecognizer::rotate_only());

    arena.allow_simultaneous(pan, pinch);
    arena.allow_simultaneous(pan, rotate);
    arena.allow_simultaneous(pinch, rotate);
    assert!(arena.are_simultaneous(pinch, pan));
    assert!(!arena.are_simultaneous(tap, pan));

    // Two contacts 100 pt apart centered at (150, 100).
    assert!(arena.dispatch(down(1, (100.0, 100.0), 0.0)).is_empty());
    assert!(arena.dispatch(down(2, (200.0, 100.0), 0.01)).is_empty());
    // 2nd contact rejects single-finger tap immediately.
    assert_eq!(arena.member_status(tap), Some(ArenaMemberStatus::Rejected));

    // Translate right by +20 pt in <=10 pt steps so transient span change stays within 16 pt slop.
    let o1a = arena.dispatch(mov(1, (110.0, 100.0), 0.02));
    let o2a = arena.dispatch(mov(2, (210.0, 100.0), 0.02));
    let o1b = arena.dispatch(mov(1, (120.0, 100.0), 0.03));
    let o2b = arena.dispatch(mov(2, (220.0, 100.0), 0.03));
    assert!(o1a.iter().chain(&o2a).chain(&o1b).chain(&o2b).any(|a| a.member == pan));
    assert_eq!(arena.member_status(pan), Some(ArenaMemberStatus::Accepted));
    assert_eq!(arena.member_status(pinch), Some(ArenaMemberStatus::Pending));
    assert_eq!(arena.member_status(rotate), Some(ArenaMemberStatus::Pending));

    // Spread from span 100 -> 140 (+40 > 16 slop): pinch also accepted simultaneously.
    let o3 = arena.dispatch(mov(1, (100.0, 100.0), 0.04));
    let o4 = arena.dispatch(mov(2, (240.0, 100.0), 0.04));
    assert!(o3.iter().chain(&o4).any(|a| a.member == pinch));
    assert_eq!(arena.member_status(pinch), Some(ArenaMemberStatus::Accepted));
    assert_eq!(arena.member_status(rotate), Some(ArenaMemberStatus::Pending));

    // Rotate 45 deg CCW around (170, 100): rotate also accepted simultaneously.
    let o5 = arena.dispatch(mov(1, (120.0, 150.0), 0.06));
    let o6 = arena.dispatch(mov(2, (220.0, 50.0), 0.06));
    assert!(o5.iter().chain(&o6).any(|a| a.member == rotate));
    assert_eq!(arena.member_status(rotate), Some(ArenaMemberStatus::Accepted));
    assert_eq!(arena.winners(), &[pan, pinch, rotate]);

    // Lift one finger -> all three emit Ended { cancelled: false }.
    let ended = arena.dispatch(up(2, (220.0, 50.0), 0.08));
    assert!(ended.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: false, .. }
    )));
    assert!(ended.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pinch { phase: GesturePhase::Ended, cancelled: false, .. }
    )));
    assert!(ended.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Rotate { phase: GesturePhase::Ended, cancelled: false, .. }
    )));
}

#[test]
fn combined_pinch_rotate_dominance_policies() {
    // 1. Default Simultaneous force-starts Pan ahead of Pinch on symmetric spread.
    let mut sim = GestureArena::new();
    let _ = sim.add(PinchRotateRecognizer::new());
    let _ = sim.dispatch(down(1, (100.0, 100.0), 0.0));
    let _ = sim.dispatch(down(2, (200.0, 100.0), 0.0));
    let _ = sim.dispatch(mov(1, (75.0, 100.0), 0.02));
    // Finger 1 alone moved -25 pt -> midpoint shifted -12.5 pt (> 8), span 125 (+25 > 16).
    let out = sim.dispatch(mov(2, (225.0, 100.0), 0.02));
    assert!(out.iter().any(|a| matches!(a.output, RecognizerOutput::Pinch { .. })));

    // Exact force-pan-on-pinch check with pan_slop larger than half spread.
    let mut force_pan = GestureArena::new();
    let _ = force_pan.add(PinchRotateRecognizer::new().with_pan_slop(30.0));
    let _ = force_pan.dispatch(down(1, (100.0, 100.0), 0.0));
    let _ = force_pan.dispatch(down(2, (200.0, 100.0), 0.0));
    let fp_out = force_pan.dispatch(mov(2, (230.0, 100.0), 0.02)); // mid +15 (<30), span +30 (>16)
    assert!(matches!(
        fp_out[0].output,
        RecognizerOutput::Pan { phase: GesturePhase::Began, .. }
    ));
    assert!(matches!(
        fp_out[1].output,
        RecognizerOutput::Pinch { phase: GesturePhase::Began, .. }
    ));

    // 2. DominantLock: pinch locks out both pan (no force-start) and rotate.
    let mut locked = GestureArena::new();
    let _ = locked.add(
        PinchRotateRecognizer::new()
            .with_pan_slop(30.0)
            .with_dominance(GestureDominance::DominantLock),
    );
    let _ = locked.dispatch(down(1, (100.0, 100.0), 0.0));
    let _ = locked.dispatch(down(2, (200.0, 100.0), 0.0));
    let lk_pinch = locked.dispatch(mov(2, (230.0, 100.0), 0.02));
    assert!(!lk_pinch.iter().any(|a| matches!(a.output, RecognizerOutput::Pan { .. })));
    assert!(lk_pinch.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pinch { phase: GesturePhase::Began, .. }
    )));
    // Huge translation + rotation afterward must remain locked out.
    let lk_move1 = locked.dispatch(mov(1, (200.0, 260.0), 0.04));
    let lk_move2 = locked.dispatch(mov(2, (360.0, 100.0), 0.04));
    for a in lk_move1.iter().chain(&lk_move2) {
        assert!(!matches!(
            a.output,
            RecognizerOutput::Pan { .. } | RecognizerOutput::Rotate { .. }
        ));
    }

    // 3. PinchRotateExclusive: pinch blocks rotate, pan remains allowed.
    assert!(GestureDominance::PinchRotateExclusive.allows(GestureChannel::Pan, GestureChannel::Pinch));
    assert!(GestureDominance::PinchRotateExclusive.allows(GestureChannel::Pan, GestureChannel::Rotate));
    assert!(!GestureDominance::PinchRotateExclusive.allows(GestureChannel::Pinch, GestureChannel::Rotate));

    // 4. Custom pairwise symmetry check.
    let custom = GestureDominance::Custom {
        pan_pinch: false,
        pan_rotate: true,
        pinch_rotate: true,
    };
    assert!(!custom.allows(GestureChannel::Pan, GestureChannel::Pinch));
    assert!(!custom.allows(GestureChannel::Pinch, GestureChannel::Pan));
    assert!(custom.allows(GestureChannel::Rotate, GestureChannel::Pan));
    assert!(custom.allows(GestureChannel::Rotate, GestureChannel::Pinch));
}

#[test]
fn tracks_more_than_two_simultaneous_contacts_without_dropping_fingers() {
    let mut arena = GestureArena::new();
    let multi = arena.add(PinchRotateRecognizer::pinch_only());

    // Land 4 simultaneous fingers — none may be dropped.
    assert!(arena.dispatch(down(1, (0.0, 0.0), 0.0)).is_empty());
    assert!(arena.dispatch(down(2, (100.0, 0.0), 0.01)).is_empty());
    assert!(arena.dispatch(down(3, (100.0, 100.0), 0.02)).is_empty());
    assert!(arena.dispatch(down(4, (0.0, 100.0), 0.03)).is_empty());

    assert_eq!(arena.contacts().len(), 4);
    let ids: Vec<u64> = arena.contacts().contacts().iter().map(|c| c.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4]);
    let centroid = arena.contacts().centroid().expect("4-finger centroid");
    assert!(approx(centroid.0, 50.0, 1e-4));
    assert!(approx(centroid.1, 50.0, 1e-4));
    let radius = arena.contacts().mean_radius().expect("4-finger mean radius");
    assert!(approx(radius, 50.0_f32.hypot(50.0), 1e-3));

    // Move 3rd and 4th fingers; tracker updates them without dropping.
    assert!(arena.dispatch(mov(3, (120.0, 100.0), 0.04)).is_empty());
    assert!(arena.dispatch(mov(4, (0.0, 120.0), 0.04)).is_empty());
    assert_eq!(arena.contacts().get(3).expect("finger 3 present").pos, (120.0, 100.0));
    assert_eq!(arena.contacts().get(4).expect("finger 4 present").pos, (0.0, 120.0));

    // Spread primary pair (1, 2) from span 100 -> 140 while all 4 fingers remain down.
    let spread = arena.dispatch(mov(2, (140.0, 0.0), 0.05));
    assert_eq!(arena.winner(), Some(multi));
    assert!(spread.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pinch { phase: GesturePhase::Moved, contact_count: 4, .. }
    )));

    // Lift finger 1 -> smoothly re-anchors to surviving fingers (2, 3) without ending pinch!
    let lift1 = arena.dispatch(up(1, (0.0, 0.0), 0.06));
    assert!(lift1.is_empty(), "pinch stays alive with 3 remaining contacts");
    assert_eq!(arena.contacts().len(), 3);

    // Move finger 3 further away from finger 2 -> continues streaming with contact_count == 3.
    let cont = arena.dispatch(mov(3, (120.0, 140.0), 0.07));
    assert!(cont.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pinch { phase: GesturePhase::Moved, contact_count: 3, delta, .. }
            if delta > 0.0 && delta.is_finite()
    )));

    // Lift finger 2 -> smoothly re-anchors to fingers (3, 4).
    assert!(arena.dispatch(up(2, (140.0, 0.0), 0.08)).is_empty());
    assert_eq!(arena.contacts().len(), 2);

    // Lift finger 3 -> drops to 1 contact, ends pinch cleanly.
    let end = arena.dispatch(up(3, (120.0, 140.0), 0.09));
    assert!(end.iter().any(|a| matches!(
        a.output,
        RecognizerOutput::Pinch { phase: GesturePhase::Ended, contact_count: 1, cancelled: false, .. }
    )));
    assert_eq!(arena.contacts().len(), 1);
    assert_eq!(arena.contacts().get(4).expect("finger 4 still down").id, 4);
}

#[test]
fn explicit_reject_hands_victory_to_last_surviving_member() {
    let mut arena = GestureArena::new();
    let (m1, r1) = StubMember::new("first", 10, false);
    let (m2, r2) = StubMember::new("second", 1, false);
    let (m3, r3) = StubMember::new("third", 5, false);
    let id1 = arena.add(m1);
    let id2 = arena.add(m2);
    let id3 = arena.add(m3);

    // Rejecting one of three leaves two pending: no winner yet.
    assert!(arena.resolve(id1, ArenaDecision::Reject).is_empty());
    assert_eq!(r1.get(), Some(ArenaResolution::Rejected));
    assert_eq!(arena.winner(), None);
    assert_eq!(r2.get(), None);
    assert_eq!(r3.get(), None);

    // Rejecting the second hands immediate victory to the last survivor (id2).
    let win_out = arena.resolve(id3, ArenaDecision::Reject);
    assert_eq!(r3.get(), Some(ArenaResolution::Rejected));
    assert_eq!(r2.get(), Some(ArenaResolution::Accepted));
    assert_eq!(arena.winner(), Some(id2));
    assert_eq!(arena.state(), ArenaState::Resolved);
    assert_eq!(win_out.len(), 1);
    assert_eq!(win_out[0].member, id2);
}

#[test]
fn priority_ordering_breaks_same_step_accept_and_sweep_ties() {
    // Same-step accept: higher priority wins, lower priority never emits.
    let mut arena = GestureArena::new();
    let (low, r_low) = StubMember::new("low", 1, true);
    let (high, r_high) = StubMember::new("high", 20, true);
    let id_low = arena.add(low);
    let id_high = arena.add(high);

    let out = arena.dispatch(down(1, (0.0, 0.0), 0.0));
    assert_eq!(arena.winner(), Some(id_high));
    assert_eq!(r_high.get(), Some(ArenaResolution::Accepted));
    assert_eq!(r_low.get(), Some(ArenaResolution::Rejected));
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].member, id_high);
    assert_eq!(arena.member_status(id_low), Some(ArenaMemberStatus::Rejected));

    // Equal priority during sweep breaks deterministically by earlier registration id.
    let mut tie = GestureArena::new();
    let (a, ra) = StubMember::new("a", 5, false);
    let (b, rb) = StubMember::new("b", 5, false);
    let id_a = tie.add(a);
    let id_b = tie.add(b);
    let swept = tie.sweep();
    assert_eq!(tie.winner(), Some(id_a));
    assert_eq!(ra.get(), Some(ArenaResolution::Accepted));
    assert_eq!(rb.get(), Some(ArenaResolution::Rejected));
    assert_eq!(swept.len(), 1);
    assert_eq!(tie.member_status(id_b), Some(ArenaMemberStatus::Rejected));

    // Explicit add_with_priority override beats member.priority().
    let mut overridden = GestureArena::new();
    let (x, _) = StubMember::new("x", 100, true);
    let (y, _) = StubMember::new("y", 1, true);
    let _id_x = overridden.add(x);
    let id_y = overridden.add_with_priority(y, 200);
    let _ = overridden.dispatch(down(1, (0.0, 0.0), 0.0));
    assert_eq!(overridden.winner(), Some(id_y));
}

#[test]
fn explicit_hold_and_release_defers_sweep() {
    let mut arena = GestureArena::new();
    let (a, ra) = StubMember::new("a", 1, false);
    let (b, rb) = StubMember::new("b", 10, false);
    let id_a = arena.add(a);
    let id_b = arena.add(b);

    assert!(arena.hold(id_a));
    assert!(arena.is_held());
    assert!(arena.sweep().is_empty());
    assert_eq!(arena.state(), ArenaState::Held);
    assert_eq!(ra.get(), None);
    assert_eq!(rb.get(), None);

    // Releasing the hold resolves the deferred sweep by priority (id_b = 10 > id_a = 1).
    let out = arena.release(id_a);
    assert_eq!(arena.winner(), Some(id_b));
    assert_eq!(rb.get(), Some(ArenaResolution::Accepted));
    assert_eq!(ra.get(), Some(ArenaResolution::Rejected));
    assert_eq!(out.len(), 1);
    assert!(!arena.is_held());
}

#[test]
fn cancel_and_blur_clear_all_members_without_ghost_taps_or_duplicates() {
    // 1. Pointer cancel during double-tap hold must NEVER emit a ghost single tap.
    let mut held = GestureArena::new();
    let tap = held.add(TapRecognizer::exclusive());
    let dbl = held.add(DoubleTapRecognizer::new());
    assert!(held.dispatch(down(1, (50.0, 50.0), 0.0)).is_empty());
    assert!(held.dispatch(up(1, (50.0, 50.0), 0.04)).is_empty());
    assert_eq!(held.state(), ArenaState::Held);

    let cancelled = held.dispatch(cancel(1, (50.0, 50.0), 0.10));
    assert!(cancelled.is_empty(), "cancel during hold must emit zero ghost taps");
    assert!(!held.is_held());
    assert!(held.contacts().is_empty());
    assert_eq!(held.member_status(tap), Some(ArenaMemberStatus::Cancelled));
    assert_eq!(held.member_status(dbl), Some(ArenaMemberStatus::Rejected));
    assert!(held.advance_clock(1.0).is_empty());

    // 2. Pointer cancel on active Pan emits Ended { cancelled: true } exactly once.
    let mut panning = GestureArena::new();
    let pan = panning.add(PanRecognizer::new());
    let _ = panning.dispatch(down(1, (0.0, 0.0), 0.0));
    let _ = panning.dispatch(mov(1, (25.0, 0.0), 0.02));
    let cancel_out = panning.dispatch(cancel(1, (25.0, 0.0), 0.04));
    assert_eq!(cancel_out.len(), 1);
    assert!(matches!(
        cancel_out[0].output,
        RecognizerOutput::Pan { phase: GesturePhase::Ended, cancelled: true, .. }
    ));
    assert_eq!(panning.member_status(pan), Some(ArenaMemberStatus::Cancelled));
    assert!(panning.contacts().is_empty());

    // 3. Window blur cancels active PinchRotate and emits Ended { cancelled: true } once.
    let mut zooming = GestureArena::new();
    let pinch = zooming.add(PinchRotateRecognizer::pinch_only());
    let _ = zooming.dispatch(down(1, (0.0, 0.0), 0.0));
    let _ = zooming.dispatch(down(2, (100.0, 0.0), 0.0));
    let _ = zooming.dispatch(mov(2, (140.0, 0.0), 0.02));
    let blur_out = zooming.blur(0.05);
    assert_eq!(blur_out.len(), 1);
    assert!(matches!(
        blur_out[0].output,
        RecognizerOutput::Pinch { phase: GesturePhase::Ended, cancelled: true, .. }
    ));
    assert_eq!(zooming.member_status(pinch), Some(ArenaMemberStatus::Cancelled));
    assert!(zooming.contacts().is_empty());
    assert!(zooming.winners().is_empty());
}

#[test]
fn partial_cancel_of_third_finger_preserves_two_finger_gesture() {
    let mut arena = GestureArena::new();
    let pinch = arena.add(PinchRotateRecognizer::pinch_only());

    let _ = arena.dispatch(down(1, (0.0, 0.0), 0.0));
    let _ = arena.dispatch(down(2, (100.0, 0.0), 0.0));
    let _ = arena.dispatch(down(3, (50.0, 80.0), 0.01));
    let _ = arena.dispatch(mov(2, (140.0, 0.0), 0.02));
    assert_eq!(arena.winner(), Some(pinch));

    // Palm-rejecting finger 3 leaves fingers 1 & 2 active.
    let out = arena.dispatch(cancel(3, (50.0, 80.0), 0.03));
    assert!(out.is_empty());
    assert_eq!(arena.contacts().len(), 2);
    assert_eq!(arena.member_status(pinch), Some(ArenaMemberStatus::Accepted));
}

#[test]
fn reset_preserves_simultaneous_pairs_and_ignores_non_finite_input() {
    let mut arena = GestureArena::new();
    let pan = arena.add(PinchRotateRecognizer::two_finger_pan_only());
    let pinch = arena.add(PinchRotateRecognizer::pinch_only());
    arena.allow_simultaneous(pan, pinch);

    // Non-finite inputs are safely ignored.
    assert!(arena.dispatch(down(1, (f32::NAN, 0.0), 0.0)).is_empty());
    assert!(arena.dispatch(down(1, (0.0, 0.0), f64::INFINITY)).is_empty());
    assert!(arena.advance_clock(f64::NAN).is_empty());
    assert!(arena.contacts().is_empty());

    // First cycle + cancel + reset.
    let _ = arena.dispatch(down(1, (0.0, 0.0), 0.0));
    let _ = arena.cancel();
    arena.reset();
    assert_eq!(arena.state(), ArenaState::Open);
    assert_eq!(arena.member_status(pan), Some(ArenaMemberStatus::Pending));
    assert_eq!(arena.member_status(pinch), Some(ArenaMemberStatus::Pending));
    assert!(arena.are_simultaneous(pan, pinch));
    assert!(arena.contacts().is_empty());
}

#[test]
fn double_tap_max_duration_enforces_first_and_second_down_hold_limits() {
    // 1. FirstDown exceeding default interval (0.35s) rejects on Tick and on Move/Up.
    let mut a1 = GestureArena::new();
    let dbl1 = a1.add(DoubleTapRecognizer::new());
    assert!(a1.dispatch(down(1, (20.0, 20.0), 0.0)).is_empty());
    let d1 = a1.next_deadline().expect("FirstDown must arm hold deadline");
    assert!((d1 - DEFAULT_DOUBLE_TAP_INTERVAL).abs() < 1e-9);
    assert!(a1.advance_clock(d1).is_empty());
    assert_eq!(a1.member_status(dbl1), Some(ArenaMemberStatus::Rejected));
    assert!(a1.dispatch(up(1, (20.0, 20.0), d1 + 0.01)).is_empty());
    assert!(!a1.is_held());

    let mut a1_move = GestureArena::new();
    let dbl1_move = a1_move.add(DoubleTapRecognizer::new());
    assert!(a1_move.dispatch(down(1, (20.0, 20.0), 0.0)).is_empty());
    assert!(a1_move.dispatch(mov(1, (21.0, 20.0), DEFAULT_DOUBLE_TAP_INTERVAL + 0.01)).is_empty());
    assert_eq!(a1_move.member_status(dbl1_move), Some(ArenaMemberStatus::Rejected));

    // 2. SecondDown exceeding default interval rejects on Tick, committing waiting exclusive Tap 1.
    let mut a2 = GestureArena::new();
    let tap2 = a2.add(TapRecognizer::exclusive());
    let dbl2 = a2.add(DoubleTapRecognizer::new());
    assert!(a2.dispatch(down(1, (30.0, 30.0), 0.0)).is_empty());
    assert!(a2.dispatch(up(1, (30.0, 30.0), 0.05)).is_empty());
    assert_eq!(a2.state(), ArenaState::Held);
    assert!(a2.dispatch(down(2, (32.0, 30.0), 0.15)).is_empty());
    let d2 = a2.next_deadline().expect("SecondDown must arm hold deadline");
    assert!((d2 - (0.15 + DEFAULT_DOUBLE_TAP_INTERVAL)).abs() < 1e-9);
    let out = a2.advance_clock(d2);
    assert_eq!(
        out,
        vec![ArenaOutput { member: tap2, output: RecognizerOutput::Tap { pos: (30.0, 30.0), time: 0.05 } }]
    );
    assert_eq!(a2.member_status(dbl2), Some(ArenaMemberStatus::Rejected));
    assert!(a2.dispatch(up(2, (32.0, 30.0), d2 + 0.05)).is_empty());

    // 3. SecondDown Up past deadline without intermediate Tick also rejects and commits Tap 1.
    let mut a2_up = GestureArena::new();
    let tap2_up = a2_up.add(TapRecognizer::exclusive());
    let dbl2_up = a2_up.add(DoubleTapRecognizer::new());
    assert!(a2_up.dispatch(down(1, (30.0, 30.0), 0.0)).is_empty());
    assert!(a2_up.dispatch(up(1, (30.0, 30.0), 0.05)).is_empty());
    assert!(a2_up.dispatch(down(2, (31.0, 30.0), 0.15)).is_empty());
    let out_up = a2_up.dispatch(up(2, (31.0, 30.0), 0.15 + DEFAULT_DOUBLE_TAP_INTERVAL + 0.02));
    assert_eq!(
        out_up,
        vec![ArenaOutput { member: tap2_up, output: RecognizerOutput::Tap { pos: (30.0, 30.0), time: 0.05 } }]
    );
    assert_eq!(a2_up.member_status(dbl2_up), Some(ArenaMemberStatus::Rejected));

    // 4. Custom with_max_duration(Some(0.15)) bounds hold time independently of interval (0.35s).
    let mut a3 = GestureArena::new();
    let dbl3 = a3.add(DoubleTapRecognizer::new().with_max_duration(Some(0.15)));
    assert!(a3.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!((a3.next_deadline().unwrap() - 0.15).abs() < 1e-9);
    assert!(a3.dispatch(up(1, (10.0, 10.0), 0.16)).is_empty());
    assert_eq!(a3.member_status(dbl3), Some(ArenaMemberStatus::Rejected));

    let mut a3_ok = GestureArena::new();
    let dbl3_ok = a3_ok.add(DoubleTapRecognizer::new().with_max_duration(Some(0.15)));
    assert!(a3_ok.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!(a3_ok.dispatch(up(1, (10.0, 10.0), 0.05)).is_empty());
    // 0.25s inter-tap gap exceeds max_duration (0.15s) but stays inside interval (0.35s).
    assert!(a3_ok.dispatch(down(2, (12.0, 10.0), 0.30)).is_empty());
    assert!((a3_ok.next_deadline().unwrap() - 0.45).abs() < 1e-9);
    let ok_out = a3_ok.dispatch(up(2, (12.0, 10.0), 0.40));
    assert_eq!(
        ok_out,
        vec![ArenaOutput { member: dbl3_ok, output: RecognizerOutput::DoubleTap { pos: (12.0, 10.0), time: 0.40 } }]
    );

    // 5. with_max_duration(None) disables the hold limit on both FirstDown and SecondDown.
    let mut a4 = GestureArena::new();
    let dbl4 = a4.add(DoubleTapRecognizer::new().with_max_duration(None));
    assert!(a4.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert_eq!(a4.next_deadline(), None);
    assert!(a4.dispatch(up(1, (10.0, 10.0), 1.0)).is_empty());
    assert!(a4.is_held());
    assert!(a4.dispatch(down(2, (12.0, 10.0), 1.1)).is_empty());
    assert_eq!(a4.next_deadline(), None);
    let out4 = a4.dispatch(up(2, (12.0, 10.0), 2.1));
    assert_eq!(
        out4,
        vec![ArenaOutput { member: dbl4, output: RecognizerOutput::DoubleTap { pos: (12.0, 10.0), time: 2.1 } }]
    );

    // 6. Exact deadline boundary (t == deadline) rejects identically on Tick-then-Up and direct Up.
    let mut a5_tick = GestureArena::new();
    let d5_tick = a5_tick.add(DoubleTapRecognizer::new().with_max_duration(Some(0.20)));
    assert!(a5_tick.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!(a5_tick.advance_clock(0.20).is_empty());
    assert_eq!(a5_tick.member_status(d5_tick), Some(ArenaMemberStatus::Rejected));
    assert!(a5_tick.dispatch(up(1, (10.0, 10.0), 0.20)).is_empty());

    let mut a5_up = GestureArena::new();
    let d5_up = a5_up.add(DoubleTapRecognizer::new().with_max_duration(Some(0.20)));
    assert!(a5_up.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!(a5_up.dispatch(up(1, (10.0, 10.0), 0.20)).is_empty());
    assert_eq!(a5_up.member_status(d5_up), Some(ArenaMemberStatus::Rejected));

    let mut a6_up = GestureArena::new();
    let tap6 = a6_up.add(TapRecognizer::exclusive());
    let d6_up = a6_up.add(DoubleTapRecognizer::new().with_max_duration(Some(0.20)));
    assert!(a6_up.dispatch(down(1, (10.0, 10.0), 0.0)).is_empty());
    assert!(a6_up.dispatch(up(1, (10.0, 10.0), 0.05)).is_empty());
    assert!(a6_up.dispatch(down(2, (10.0, 10.0), 0.15)).is_empty());
    let exact_out = a6_up.dispatch(up(2, (10.0, 10.0), 0.35));
    assert_eq!(
        exact_out,
        vec![ArenaOutput { member: tap6, output: RecognizerOutput::Tap { pos: (10.0, 10.0), time: 0.05 } }]
    );
    assert_eq!(a6_up.member_status(d6_up), Some(ArenaMemberStatus::Rejected));
}

#[test]
fn el_and_tx_size_guardrails() {
    assert_eq!(std::mem::size_of::<crate::El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<crate::Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<crate::Tx>()
    );
}
