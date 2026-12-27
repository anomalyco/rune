use super::*;
use WheelScrollDelta::{Line, Pixel};

fn wide_strip(s: &(f32, crate::Direction), _: &mut Cx<(f32, crate::Direction)>) -> El {
    crate::col().key("page").size(300.0, 300.0).scroll(crate::ScrollSpec { stick_bottom: false })
        .child(crate::col().w_full().h(1000.0)
            .child(crate::col().key("strip").w_full().h(100.0).dir(s.1).scroll_x()
                .child(crate::el().w(s.0).h(100.0))))
}

#[test]
fn first_diagonal_packet_needs_horizontal_intent_and_directional_room() {
    use crate::{Direction, GesturePhase, WheelEvent};
    for synth in [false, true] {
        for (width, offset, dx, dy, rtl, horizontal) in [
            (900.0, 0.0, 0.4, 0.2, false, false), // tiny outward jitter while scrolling up
            (900.0, 0.0, -0.4, 0.2, false, false), // tiny inward jitter stays undecided
            (900.0, 0.0, 4.0, 2.0, false, false), // left edge, no room that way
            (900.0, 600.0, -4.0, 2.0, false, false), // right edge
            (900.0, 0.25, 4.0, 2.0, false, false), // within edge tolerance
            (900.0, 599.75, -4.0, 2.0, false, false),
            (100.0, 0.0, -4.0, 2.0, false, false), // no overflow
            (900.0, 0.0, -4.0, 2.0, false, true), // deliberate inward pan
            (900.0, 600.0, 4.0, 2.0, false, true),
            (900.0, 100.0, 4.0, 2.0, false, true), // both directions have room
            (900.0, 100.0, -4.0, 2.0, false, true),
            (900.0, 0.0, -0.25, 0.0, false, true), // pure fine horizontal scroll
            (900.0, 0.0, -4.0, 2.0, true, false), // RTL reverses offset direction
            (900.0, 0.0, 4.0, 2.0, true, true),
        ] {
            let mut rt = Runtime::new((width, if rtl { Direction::Rtl } else { Direction::Ltr }), wide_strip, (300.0, 300.0), Env::default());
            rt.frame(0.0);
            let strip = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("strip")).unwrap().id;
            rt.scroll.scrolls.get_mut(&strip).unwrap().x.offset = offset;
            rt.core_mut().set_trackpad_momentum(synth);
            rt.wheel_event(WheelEvent::new(dx, dy).at(50.0, 50.0).precise(true).phase(GesturePhase::Began));
            assert_eq!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Horizontal(_)), horizontal,
                "synth={synth} width={width} offset={offset} delta=({dx},{dy}) rtl={rtl}");
            // Later, strongly vertical packets must not be trapped by an initial jitter packet.
            rt.wheel_event(WheelEvent::new(0.0, 20.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Moved));
            assert_eq!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Horizontal(_)), horizontal);
        }
    }
}

#[test]
fn slow_diagonal_pan_accumulates_before_latching_either_axis() {
    use crate::{Direction, GesturePhase, WheelEvent};
    for synth in [false, true] {
        for horizontal in [false, true] {
            let mut rt = Runtime::new((900.0, Direction::Ltr), wide_strip, (300.0, 300.0), Env::default());
            rt.frame(0.0);
            rt.core_mut().set_trackpad_momentum(synth);
            let strip = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("strip")).unwrap().id;
            let page = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("page")).unwrap().id;
            let (dx, dy) = if horizontal { (-0.4, -0.1) } else { (-0.1, -0.4) };
            for phase in [GesturePhase::Began, GesturePhase::Moved] {
                rt.wheel_event(WheelEvent::new(dx, dy).at(50.0, 50.0).precise(true).phase(phase));
                assert!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Unpicked { .. }));
                assert_eq!((rt.scroll.scrolls[&strip].x.offset, rt.scroll.scrolls[&page].offset), (0.0, 0.0));
            }
            rt.wheel_event(WheelEvent::new(dx, dy).at(50.0, 50.0).precise(true).phase(GesturePhase::Moved));
            assert_eq!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Horizontal(_)), horizontal);
            if !horizontal { assert_eq!(rt.scroll.wheel_lock.owner(), &WheelOwner::Vertical); }
            let (sx, sy) = (rt.scroll.scrolls[&strip].x.offset, rt.scroll.scrolls[&page].offset);
            let moved = if horizontal { sx } else { sy };
            assert!((moved - 1.2).abs() < 0.001, "synth={synth}: retain all opening motion, got {moved}");
            assert_eq!(if horizontal { sy } else { sx }, 0.0);
            rt.wheel_event(WheelEvent::new(-20.0, -20.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Moved));
            assert_eq!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Horizontal(_)), horizontal);
        }
    }
}

#[test]
fn undecided_edge_push_can_reverse_without_lifting() {
    use crate::{Direction, GesturePhase, WheelEvent};
    for synth in [false, true] {
        for rtl in [false, true] {
            let mut rt = Runtime::new((900.0, if rtl { Direction::Rtl } else { Direction::Ltr }), wide_strip, (300.0, 300.0), Env::default());
            rt.frame(0.0);
            rt.core_mut().set_trackpad_momentum(synth);
            let out = if rtl { -0.8 } else { 0.8 };
            for phase in [GesturePhase::Began, GesturePhase::Moved] {
                rt.wheel_event(WheelEvent::new(out, 0.2).at(50.0, 50.0).precise(true).phase(phase));
                assert!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Unpicked { .. }));
            }
            for _ in 0..2 {
                rt.wheel_event(WheelEvent::new(-out, 0.2).at(50.0, 50.0).precise(true).phase(GesturePhase::Moved));
            }
            let WheelOwner::Horizontal(strip) = rt.scroll.wheel_lock.owner() else { panic!("synth={synth} rtl={rtl}: reversal should pan"); };
            assert!((rt.scroll.scrolls[strip].x.offset - 1.6).abs() < 0.001);
        }
    }
}

#[test]
fn horizontal_edge_chains_before_synthesized_rubber_band() {
    use crate::{GesturePhase, WheelEvent};
    fn nested(_: &(), _: &mut Cx<()>) -> El {
        crate::row().key("outer").size(300.0, 100.0).scroll_x().child(
            crate::row().key("inner").size(900.0, 100.0).scroll_x()
                .child(crate::el().w(1200.0).h(100.0)),
        )
    }
    let mut rt = Runtime::new((), nested, (300.0, 100.0), Env::default());
    rt.frame(0.0);
    let id = |rt: &Runtime<()>, k: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(k)).unwrap().id;
    let (outer, inner) = (id(&rt, "outer"), id(&rt, "inner"));
    rt.core_mut().set_trackpad_momentum(true);

    // Inner at left edge, outer has room: chains horizontally to outer instead of rubber-banding inner.
    rt.scroll.scrolls.get_mut(&outer).unwrap().x.offset = 100.0;
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(40.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Began));
    assert_eq!(rt.scroll.wheel_lock.owner(), &WheelOwner::Horizontal(outer));
    assert_eq!(rt.scroll.scrolls[&inner].x.offset, 0.0);
    assert!((rt.scroll.scrolls[&outer].x.offset - 60.0).abs() < 0.01);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Ended));

    // Both at right edge with no vertical scroller: falls back to inner for rubber-banding.
    let (omax, imax) = (rt.scroll.scrolls[&outer].x.max, rt.scroll.scrolls[&inner].x.max);
    rt.scroll.scrolls.get_mut(&outer).unwrap().x.offset = omax;
    rt.scroll.scrolls.get_mut(&inner).unwrap().x.offset = imax;
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(-50.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Began));
    assert_eq!(rt.scroll.wheel_lock.owner(), &WheelOwner::Horizontal(inner));
    assert!(rt.scroll.scrolls[&inner].x.offset > imax);
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Ended));

    // Without synthesized trackpad momentum, an outward push at the edge stays undecided.
    rt.core_mut().set_trackpad_momentum(false);
    rt.scroll.scrolls.get_mut(&outer).unwrap().x.offset = 0.0;
    rt.scroll.scrolls.get_mut(&inner).unwrap().x.offset = 0.0;
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(50.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Began));
    assert!(matches!(rt.scroll.wheel_lock.owner(), WheelOwner::Unpicked { .. }));
    assert_eq!(rt.scroll.scrolls[&inner].x.offset, 0.0);
}

#[test]
fn opening_slop_belongs_to_its_gesture_even_while_queued() {
    let mut lock = WheelLock::default();
    let first = lock.gesture;
    lock.set_owner(first, WheelOwner::Unpicked { dx: -0.8, dy: 0.2 });
    lock.restart(Some(first));
    let next = lock.gesture;
    assert_eq!(lock.owner(), &WheelOwner::default());
    lock.set_owner(next, WheelOwner::Unpicked { dx: 0.1, dy: -0.4 });
    lock.sync_gesture(first);
    assert_eq!(lock.owner_of(first), Some(&WheelOwner::Unpicked { dx: -0.8, dy: 0.2 }));
    assert_eq!(lock.owner_of(next), Some(&WheelOwner::Unpicked { dx: 0.1, dy: -0.4 }));
    lock.lost(None);
    assert_eq!(lock.owner(), &WheelOwner::default());
    assert_eq!(lock.owner_of(first), None);
}

#[test]
fn a_gesture_begun_as_one_ends_is_its_momentum_once() {
    use crate::{GesturePhase, WheelEvent};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().h_full().child(crate::col().w_full().h(300.0)
            .scroll(crate::ScrollSpec { stick_bottom: false }).child(crate::el().w_full().h(2000.0)))
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let wheel = |rt: &mut Runtime<()>, phase| rt.wheel_event(WheelEvent::new(0.0, -10.0).at(100.0, 100.0).phase(phase));
    wheel(&mut rt, GesturePhase::Began);
    let first = rt.scroll.wheel_lock.gesture;
    assert_eq!((rt.scroll.wheel_lock.owner().clone(), rt.scroll.wheel_lock.momentum()), (WheelOwner::Vertical, false));
    wheel(&mut rt, GesturePhase::Ended);
    wheel(&mut rt, GesturePhase::Began);
    assert!(rt.scroll.wheel_lock.momentum(), "began right as one ended: its momentum");
    assert_eq!((rt.scroll.wheel_lock.gesture, rt.scroll.wheel_lock.owner().clone()), (first, WheelOwner::Vertical), "keeping the gesture");
    wheel(&mut rt, GesturePhase::Ended);
    wheel(&mut rt, GesturePhase::Began);
    assert!(!rt.scroll.wheel_lock.momentum(), "a finger caught the momentum: a new gesture");
    let second = rt.scroll.wheel_lock.gesture;
    assert_ne!(second, first);

    rt.wheel_lost();
    assert_ne!(rt.scroll.wheel_lock.gesture, second);
    assert_eq!((rt.scroll.wheel_lock.owner().clone(), rt.scroll.wheel_lock.momentum()), (WheelOwner::default(), false));
    rt.wheel_xy(100.0, 100.0, 0.0, -10.0);
    let wheel_gesture = rt.scroll.wheel_lock.gesture;
    rt.wheel_xy(100.0, 100.0, -10.0, 0.0);
    assert_ne!(rt.scroll.wheel_lock.gesture, wheel_gesture, "without phases, a delta wholly on the other axis starts another");
}

/// A viewport whose content fits is passed over: the wheel over a section that is its own
/// viewport, as tall as its rows, scrolls the list around it, on either axis.
#[test]
fn the_wheel_over_a_viewport_with_nothing_to_scroll_scrolls_the_one_around_it() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let fits = crate::col().key("section").w_full().h(200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(crate::el().w_full().h(200.0));
        let fits_x = crate::row().key("chips").w_full().h(40.0).scroll_x().child(crate::el().w(100.0).h(40.0));
        let list = crate::col().w_full().child(fits_x).child(fits).child(crate::el().w_full().h(2000.0));
        crate::col().key("list").w_full().h(300.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(list)
    }
    let mut rt = Runtime::new((), view, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    let id = |rt: &Runtime<()>, key: &str| rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).unwrap().id;
    let (list, section) = (id(&rt, "list"), id(&rt, "section"));
    // The strip that fits sideways is no horizontal viewport for the wheel, and over it the list scrolls.
    assert_eq!(rt.scroll_at_axis(100.0, 20.0, true), None);
    assert_eq!(rt.scroll_at(100.0, 20.0), Some(list));
    rt.wheel_xy(100.0, 100.0, 0.0, -30.0);
    assert_eq!((rt.scroll.scrolls[&list].offset, rt.scroll.scrolls[&section].offset), (30.0, 0.0));
}

#[test]
fn the_phase_carries_when_the_gesture_last_moved_and_when_it_ended() {
    let mut lock = WheelLock::default();
    let plain = crate::Mods::default();
    lock.delta(1.0, 0.0, -10.0, plain, None);
    assert_eq!(lock.phase, WheelPhase::Unphased { at: Some(1.0) }, "a delta starts it, timed");
    lock.delta(1.05, 0.0, -10.0, plain, None);
    assert_eq!(lock.phase, WheelPhase::Unphased { at: Some(1.05) }, "a pause under the idle keeps the gesture");
    let gesture = lock.gesture;
    lock.delta(1.05 + WHEEL_IDLE + 0.01, 0.0, -10.0, plain, None);
    assert_ne!(lock.gesture, gesture, "a longer pause starts another");
    assert_eq!(lock.phase, WheelPhase::Unphased { at: Some(1.05 + WHEEL_IDLE + 0.01) }, "timed from the new delta");
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(2.0, false);
    assert_eq!(lock.phase, WheelPhase::Ended { at: 2.0, from: GestureKind::Unphased, cancelled: false }, "an unphased end keeps its phase");
    let ended = lock.gesture;
    lock.delta(2.001, 0.0, -10.0, plain, None);
    assert_ne!(lock.gesture, ended, "a delta after the end starts another gesture at once");
    lock.lost(None);
    assert_eq!(lock.phase, WheelPhase::Unphased { at: None }, "the loss forgets when it last moved");
}

#[test]
fn an_ended_gestures_momentum_has_the_gap_its_end_time_measures() {
    let plain = crate::Mods::default();
    let mut lock = WheelLock::default();
    lock.delta(0.0, 0.0, -10.0, plain, None);
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(1.0, false);
    let gesture = lock.gesture;
    let soon = 1.0 + MOMENTUM_GAP * 0.5;
    lock.began(soon, true, false, None, true);
    assert_eq!(lock.phase, WheelPhase::Momentum { at: soon }, "within the gap: its momentum");
    assert_eq!(lock.gesture, gesture, "keeping the gesture");
    assert!(lock.momentum());
    lock.ended_at(2.0, false);
    assert_eq!(lock.phase, WheelPhase::Ended { at: 2.0, from: GestureKind::Momentum, cancelled: false });
    lock.began(2.0 + MOMENTUM_GAP * 0.5, true, false, None, true);
    assert!(matches!(lock.phase, WheelPhase::Phased { .. }), "one that ended as momentum is a new touch");
    assert!(!lock.momentum());

    let mut lock = WheelLock::default();
    lock.delta(0.0, 0.0, -10.0, plain, None);
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(1.0, false);
    let gesture = lock.gesture;
    lock.began(1.0 + MOMENTUM_GAP + 0.01, true, false, None, true);
    assert_ne!(lock.gesture, gesture, "after the gap it is its own gesture");
}

#[test]
fn explicit_momentum_overrides_gap_and_controls_axis_lock() {
    let plain = crate::Mods::default();

    // Late explicit momentum keeps the ended gesture and its axis owner past MOMENTUM_GAP.
    let mut lock = WheelLock::default();
    lock.delta(0.0, 0.0, -10.0, plain, None);
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(1.0, false);
    let first = lock.gesture;
    let late = 1.0 + MOMENTUM_GAP + 0.2;
    lock.began_with_momentum(late, true, false, None, true, Some(true));
    assert_eq!(lock.phase, WheelPhase::Momentum { at: late });
    assert_eq!(lock.gesture, first);
    assert_eq!(lock.owner(), &WheelOwner::Vertical);

    // Quick explicit non-momentum restarts the gesture and clears the axis lock within MOMENTUM_GAP.
    let mut lock = WheelLock::default();
    lock.delta(0.0, 0.0, -10.0, plain, None);
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(1.0, false);
    let first = lock.gesture;
    let soon = 1.0 + MOMENTUM_GAP * 0.2;
    lock.began_with_momentum(soon, true, false, None, true, Some(false));
    assert_eq!(lock.phase, WheelPhase::Phased { at: soon });
    assert_ne!(lock.gesture, first);
    assert_eq!(lock.owner(), &WheelOwner::default());

    // Explicit momentum after a cancelled gesture still reports momentum, on a fresh run.
    let mut lock = WheelLock::default();
    lock.delta(0.0, 0.0, -10.0, plain, None);
    lock.set_owner(lock.gesture, WheelOwner::Vertical);
    lock.ended_at(1.0, true);
    let first = lock.gesture;
    lock.began_with_momentum(soon, true, false, None, true, Some(true));
    assert_eq!(lock.phase, WheelPhase::Momentum { at: soon });
    assert_ne!(lock.gesture, first);
    assert_eq!(lock.owner(), &WheelOwner::default());

    // Standalone explicit momentum with no prior ended gesture starts a fresh momentum run.
    let mut lock = WheelLock::default();
    let initial = lock.gesture;
    lock.began_with_momentum(1.0, false, false, None, true, Some(true));
    assert_eq!(lock.phase, WheelPhase::Momentum { at: 1.0 });
    assert_ne!(lock.gesture, initial);
}

/// The queued deltas of an unphased gesture that ended before the frame drained them still
/// pick each axis as they arrive: the end doesn't make the gesture phased.
#[test]
fn a_queued_cross_axis_delta_after_an_unphased_end_picks_its_axis() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().size(200.0, 200.0)
            .child(crate::col().key("xy").size(200.0, 200.0).scroll_xy()
                .on_wheel(|_: &mut (), _: crate::WheelEvent, _: &mut Tx| false)
                .child(crate::el().key("content").w(1000.0).h(1000.0)))
    }
    use crate::WheelEvent;
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(-10.0, 0.0).at(100.0, 100.0));
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 100.0));
    rt.wheel_ended();
    rt.frame(1.0 / 60.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("xy")).unwrap().id;
    assert_eq!((rt.scroll.scrolls[&id].x.offset, rt.scroll.scrolls[&id].offset), (10.0, 20.0), "each queued delta scrolls the axis it picks");
}

/// A phased gesture beginning while an unphased one's deltas wait keeps each delta's own
/// axis policy: the cross-axis one still picks its axis, rather than the successor's
/// phases holding the earlier gesture to its first axis.
#[test]
fn a_delta_queued_before_a_phased_gesture_began_keeps_its_own_axis_policy() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().size(200.0, 200.0)
            .child(crate::col().key("xy").size(200.0, 200.0).scroll_xy()
                .on_wheel(|_: &mut (), _: crate::WheelEvent, _: &mut Tx| false)
                .child(crate::el().key("content").w(1000.0).h(1000.0)))
    }
    use crate::WheelEvent;
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.wheel_event(WheelEvent::new(-10.0, 0.0).at(100.0, 100.0));
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(100.0, 100.0));
    rt.wheel_began();
    rt.frame(1.0 / 60.0);
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("xy")).unwrap().id;
    assert_eq!((rt.scroll.scrolls[&id].x.offset, rt.scroll.scrolls[&id].offset), (10.0, 20.0), "the queued cross-axis delta keeps its own policy");
}

/// origin/dev's wheel lock, transcribed from this file: when its last delta came (`at`),
/// whether the gesture was phased and momentum, and when the platform ended it (`ended`),
/// beside the owner, in place of the phase that carries them.
#[derive(Default)]
struct DevLock {
    gesture: u32,
    run_gesture: u32,
    owner: DevOwner,
    at: Option<f64>,
    phased: bool,
    momentum: bool,
    ended: Option<f64>,
}

#[derive(Clone, Copy, Default, PartialEq, Debug)]
enum DevOwner {
    #[default]
    Unpicked,
    Vertical,
    Horizontal,
}

impl DevLock {
    fn restart(&mut self, queued: bool) {
        self.gesture += 1;
        self.phased = false;
        self.momentum = false;
        self.ended = None;
        if !queued {
            self.run_gesture = self.gesture;
            self.owner = DevOwner::Unpicked;
        }
    }

    fn delta(&mut self, now: f64, dx: f32, dy: f32, queued: bool) {
        let idle = if self.phased { PHASED_IDLE } else { WHEEL_IDLE };
        let flipped = !self.phased && self.run_gesture == self.gesture && match self.owner {
            DevOwner::Horizontal => dx == 0.0,
            DevOwner::Vertical => dy == 0.0,
            DevOwner::Unpicked => false,
        };
        let stale = self.ended.is_some() || self.at.is_none_or(|a| now - a > idle) || flipped;
        if stale { self.restart(queued); }
        self.at = Some(now);
    }

    fn began(&mut self, now: f64, active: bool, queued: bool, any_queued: bool) {
        let momentum = !self.momentum && (active || queued) && self.ended.is_some_and(|e| now - e <= MOMENTUM_GAP);
        if !momentum { self.restart(any_queued); }
        self.phased = true;
        self.momentum = momentum;
        self.ended = None;
        self.at = Some(now);
    }

    fn lost(&mut self, queued: bool) {
        self.restart(queued);
        self.at = None;
    }

    fn horizontal(&self) -> Option<bool> {
        match self.owner {
            DevOwner::Unpicked => None,
            DevOwner::Vertical => Some(false),
            DevOwner::Horizontal => Some(true),
        }
    }

    fn scroll(&mut self, dx: f32, dy: f32, across: bool) -> bool {
        match self.horizontal() {
            Some(h) if self.phased || if h { dx != 0.0 } else { dy != 0.0 } => h,
            _ => {
                self.owner = if across { DevOwner::Horizontal } else { DevOwner::Vertical };
                across
            }
        }
    }
}

/// The gesture dev's `run_gesture` mirrors: the older one whose queued deltas still wait,
/// else the arriving one.
fn running(lock: &WheelLock) -> Attempt {
    match &lock.run {
        WheelRun::Waiting { gesture, .. } => *gesture,
        WheelRun::Arriving(_) => lock.gesture,
    }
}

/// Who dev's single `owner` mirrors: the owner of the gesture it runs.
fn running_owner(lock: &WheelLock) -> &WheelOwner {
    match &lock.run {
        WheelRun::Waiting { owner, .. } => owner,
        WheelRun::Arriving(owner) => owner,
    }
}

fn owner_kind(owner: &WheelOwner) -> Option<DevOwner> {
    match owner {
        WheelOwner::Unpicked { .. } => Some(DevOwner::Unpicked),
        WheelOwner::Vertical => Some(DevOwner::Vertical),
        WheelOwner::Horizontal(_) => Some(DevOwner::Horizontal),
        // A handler owns the gesture only after `run_wheel` took a delta, which this walk
        // never drives.
        WheelOwner::Handler(_) => None,
    }
}

#[derive(Clone, Copy, Debug)]
enum WAct {
    Delta { dx: f32, dy: f32, gap: f64, queued: bool },
    Began { gap: f64, queued: bool },
    Ended { gap: f64 },
    Lost { queued: bool },
    Scroll { dx: f32, dy: f32, across: bool },
}

/// Drives every sequence through the lock and through dev's fields, one event at a time,
/// comparing the phase's facts, the owner and the axis each delta scrolls after every event.
fn wheel_walk(acts: &[WAct]) {
    let (mut lock, mut dev, mut now) = (WheelLock::default(), DevLock::default(), 0.0);
    for (i, act) in acts.iter().enumerate() {
        let before = lock.gesture;
        let dev_before = dev.gesture;
        match act {
            WAct::Delta { dx, dy, gap, queued } => {
                now += gap;
                let pending = (*queued).then_some(running(&lock));
                lock.delta(now, *dx, *dy, crate::Mods::default(), pending);
                dev.delta(now, *dx, *dy, *queued);
            }
            WAct::Began { gap, queued } => {
                now += gap;
                let active = !matches!(lock.owner(), WheelOwner::Unpicked { .. });
                let pending = (*queued).then_some(running(&lock));
                lock.began(now, active, *queued, pending, true);
                let dev_active = dev.run_gesture == dev.gesture && dev.owner != DevOwner::Unpicked;
                dev.began(now, dev_active, *queued, *queued);
            }
            WAct::Ended { gap } => {
                now += gap;
                lock.ended_at(now, false);
                if dev.ended.is_none() { dev.ended = Some(now); }
            }
            WAct::Lost { queued } => {
                let pending = (*queued).then_some(running(&lock));
                lock.lost(pending);
                dev.lost(*queued);
            }
            WAct::Scroll { dx, dy, across } => {
                // A delta of the gesture dev runs: the older one while its deltas wait, else
                // the arriving one. It carries that gesture's own policy.
                let gesture = running(&lock);
                let h = match lock.keeps_axis(gesture, *dx, *dy, lock.phased()) {
                    Some(h) => h,
                    None => lock.repick(gesture, across.then_some(NodeId(1))),
                };
                assert_eq!(h, dev.scroll(*dx, *dy, *across), "{acts:?}, event {i}: axis");
            }
        }
        let at = format!("{acts:?}, event {i} ({act:?})");
        assert_eq!((lock.gesture != before), (dev.gesture != dev_before), "gesture: {at}");
        assert_eq!(lock.phase.phased(), dev.phased, "phased: {at}");
        assert_eq!(lock.phase.momentum(), dev.momentum, "momentum: {at}");
        // An ended phase keeps its end time where dev kept a separate `ended`: the last
        // delta's time is no longer read, so only a live phase's is compared.
        if dev.ended.is_none() {
            assert_eq!(lock.phase.at(), dev.at, "at: {at}");
        }
        assert_eq!(lock.phase.ended(), dev.ended, "ended: {at}");
        assert_eq!(owner_kind(running_owner(&lock)), Some(dev.owner), "owner: {at}");
    }
}

/// Every order of deltas, platform phases, losses and the deltas that later scroll, up to
/// five long, including an unphased gesture that ends with a cross-axis delta queued.
#[test]
fn the_phase_matches_devs_fields_over_every_order() {
    let acts = [
        WAct::Delta { dx: -10.0, dy: 0.0, gap: 0.0, queued: false },
        WAct::Delta { dx: -10.0, dy: 0.0, gap: 0.0, queued: true },
        WAct::Delta { dx: 0.0, dy: -20.0, gap: 0.0, queued: false },
        WAct::Delta { dx: 0.0, dy: -20.0, gap: 0.0, queued: true },
        WAct::Delta { dx: -10.0, dy: 0.0, gap: 0.2, queued: false },
        WAct::Ended { gap: 0.0 },
        WAct::Ended { gap: 0.2 },
        WAct::Began { gap: 0.02, queued: false },
        WAct::Began { gap: 0.02, queued: true },
        WAct::Lost { queued: false },
        WAct::Lost { queued: true },
        WAct::Scroll { dx: -10.0, dy: 0.0, across: true },
        WAct::Scroll { dx: 0.0, dy: -20.0, across: true },
        WAct::Scroll { dx: 0.0, dy: -20.0, across: false },
    ];
    for len in 0..=5 {
        wheel_walk_all(&acts, len, &mut Vec::new());
    }
}

fn wheel_walk_all(acts: &[WAct], len: usize, prefix: &mut Vec<WAct>) {
    if prefix.len() == len {
        wheel_walk(prefix);
        return;
    }
    for &act in acts {
        prefix.push(act);
        wheel_walk_all(acts, len, prefix);
        prefix.pop();
    }
}

#[test]
fn shift_turns_only_a_purely_vertical_wheel() {
    let wheel_delta = |delta, scale, shift| wheel_delta(delta, scale, shift, LINE_POINTS);
    assert_eq!(wheel_delta(Line(0.0, -1.0), 2.0, false), (0.0, -LINE_POINTS));
    assert_eq!(wheel_delta(Line(0.0, -1.0), 2.0, true), (-LINE_POINTS, 0.0), "Shift + mouse wheel");
    assert_eq!(wheel_delta(Line(0.5, 0.0), 2.0, false), (LINE_POINTS / 2.0, 0.0), "a fractional horizontal scroll increment");
    let trackpad = Pixel(-8.0, 20.0);
    assert_eq!(wheel_delta(trackpad, 2.0, true), (-4.0, 10.0), "a delta with a horizontal part stays as it is");
    assert!(SHIFT_TURNS_WHEEL != cfg!(target_os = "macos"));
    assert_eq!(wheel_delta_routed(Line(0.0, -1.0), 2.0, false, LINE_POINTS), (0.0, -LINE_POINTS, None));
    assert_eq!(wheel_delta_routed(Line(0.0, -1.0), 2.0, true, LINE_POINTS), (-LINE_POINTS, 0.0, Some(-LINE_POINTS)));
    assert_eq!(wheel_delta_routed(Line(-1.0, 0.0), 2.0, true, LINE_POINTS), (-LINE_POINTS, 0.0, None));
    assert_eq!(wheel_delta_routed(Line(0.0, 0.0), 2.0, true, LINE_POINTS), (0.0, 0.0, None));
    assert_eq!(wheel_delta_routed(trackpad, 2.0, true, LINE_POINTS), (-4.0, 10.0, None));
}

#[derive(Clone, Copy)]
struct XWheelCfg {
    width: f32,
    dir: crate::Direction,
    x_wheel: bool,
    two_axis: bool,
    inner_y: bool,
}

fn x_wheel_scene(s: &XWheelCfg, _: &mut Cx<XWheelCfg>) -> El {
    let inner = if s.inner_y {
        crate::col().key("inner_y").size(s.width, 100.0).scroll(crate::ScrollSpec::default())
            .child(crate::el().w(s.width).h(400.0))
    } else {
        crate::el().w(s.width).h(if s.two_axis { 400.0 } else { 100.0 })
    };
    let strip = crate::col().key("strip").w_full().h(100.0).dir(s.dir);
    let strip = if s.two_axis { strip.scroll_xy() } else { strip.scroll_x() };
    let strip = strip.scroll_x_wheel(s.x_wheel).child(inner);
    crate::col().key("page").size(300.0, 300.0).scroll(crate::ScrollSpec::default())
        .child(crate::col().w_full().h(1000.0).child(strip))
}

fn node_id_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).expect(key).id
}

#[test]
fn plain_scroll_x_defaults_to_false_and_chains_vertical_wheel() {
    use crate::{Direction, WheelEvent};
    let cfg = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: false, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(50.0, 50.0).notch(true));
    for _ in 0..40 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0, "default El::scroll_x() must not consume vertical wheel");
    assert!((rt.scroll.scrolls[&page].offset - 60.0).abs() < 0.1, "parent vertical scroller takes vertical wheel");
}

#[test]
fn scroll_x_wheel_glides_horizontally_on_notched_vertical_wheel() {
    use crate::{Direction, WheelEvent};
    let cfg = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: true, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(50.0, 50.0).notch(true));
    assert!(matches!(rt.scroll.scrolls[&strip].x.motion, XMotion::Wheel(_)), "notched vertical wheel starts XMotion::Wheel glide");
    for _ in 0..3 { rt.frame(1.0 / 60.0); }
    let mid = rt.scroll.scrolls[&strip].x.offset;
    assert!(mid > 0.0 && mid < 60.0, "expected mid-glide offset in (0, 60), got {mid}");
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);

    // Consecutive notch within WHEEL_IDLE accumulates smoothly onto the glide target.
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(50.0, 50.0).notch(true));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert!((rt.scroll.scrolls[&strip].x.offset - 120.0).abs() < 0.1, "got {}", rt.scroll.scrolls[&strip].x.offset);
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);

    // Wheel up scrolls back toward start.
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(50.0, 50.0).notch(true));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert!((rt.scroll.scrolls[&strip].x.offset - 80.0).abs() < 0.1, "got {}", rt.scroll.scrolls[&strip].x.offset);
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);
}

#[test]
fn scroll_x_wheel_rtl_advances_logically_toward_end_while_shift_keeps_physical() {
    use crate::{Direction, Mods, WheelEvent};
    let cfg = XWheelCfg { width: 900.0, dir: Direction::Rtl, x_wheel: true, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));

    // Plain wheel-down (dy < 0) in RTL advances offset from 0 toward max (later items/tabs).
    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(50.0, 50.0).notch(true));
    for _ in 0..60 { rt.frame(1.0 / 60.0); }
    assert!((rt.scroll.scrolls[&strip].x.offset - 80.0).abs() < 0.1, "RTL wheel-down should increase logical offset, got {}", rt.scroll.scrolls[&strip].x.offset);
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);

    // Shift+wheel-down keeps physical Chromium direction (decreasing offset in RTL).
    let shift = Mods { shift: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0).mods(shift));
    assert!((rt.scroll.scrolls[&strip].x.offset - 50.0).abs() < 0.1, "Shift+wheel should keep physical direction in RTL, got {}", rt.scroll.scrolls[&strip].x.offset);

    // Plain wheel-up (dy > 0) returns logically toward start (0).
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(0.0, 50.0).at(50.0, 50.0));
    assert!((rt.scroll.scrolls[&strip].x.offset - 0.0).abs() < 0.1);
}

#[test]
fn scroll_x_wheel_chains_when_non_overflowing_at_ends_and_yields_to_inner_vertical() {
    use crate::{Direction, WheelEvent};

    // Non-overflowing strip (max == 0) hands off immediately to parent vertical scroller.
    let fit = XWheelCfg { width: 200.0, dir: Direction::Ltr, x_wheel: true, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(fit, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(50.0, 50.0));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);
    assert!((rt.scroll.scrolls[&page].offset - 50.0).abs() < 0.1);

    // At either end in LTR and RTL, wheel chains to parent vertical scroller.
    for dir in [Direction::Ltr, Direction::Rtl] {
        let cfg = XWheelCfg { width: 900.0, dir, x_wheel: true, two_axis: false, inner_y: false };
        let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
        rt.frame(0.0);
        let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));

        // At start (offset = 0), wheel-up chains to parent vertical scroller.
        rt.scroll.scrolls.get_mut(&page).unwrap().offset = 100.0;
        rt.wheel_event(WheelEvent::new(0.0, 40.0).at(50.0, 50.0));
        assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);
        assert!((rt.scroll.scrolls[&page].offset - 60.0).abs() < 0.1, "{dir:?}: start wheel-up should chain");

        // At end (offset = max = 600), wheel-down chains to parent vertical scroller.
        rt.frame(1.0);
        rt.scroll.scrolls.get_mut(&strip).unwrap().x.offset = 600.0;
        rt.wheel_event(WheelEvent::new(0.0, -40.0).at(50.0, 50.0));
        assert_eq!(rt.scroll.scrolls[&strip].x.offset, 600.0);
        assert!((rt.scroll.scrolls[&page].offset - 100.0).abs() < 0.1, "{dir:?}: end wheel-down should chain");
    }

    // Immediate reversal after an unmoved wheel-up at start (0) must still scroll the strip right.
    let cfg = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: true, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));
    rt.wheel_event(WheelEvent::new(0.0, 40.0).at(50.0, 50.0));
    rt.frame(0.02);
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(50.0, 50.0));
    assert!((rt.scroll.scrolls[&strip].x.offset - 40.0).abs() < 0.1, "reversal after unmoved edge wheel should scroll strip");
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);

    // Closer inner vertical scroller takes vertical wheel while it has room, then chains to strip.
    let nested = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: true, two_axis: false, inner_y: true };
    let mut rt = Runtime::new(nested, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (inner_y, strip, page) = (node_id_by_key(&rt, "inner_y"), node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(50.0, 50.0));
    assert!((rt.scroll.scrolls[&inner_y].offset - 50.0).abs() < 0.1);
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);

    rt.frame(1.0);
    rt.scroll.scrolls.get_mut(&inner_y).unwrap().offset = rt.scroll.scrolls[&inner_y].max;
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(50.0, 50.0));
    assert!((rt.scroll.scrolls[&strip].x.offset - 50.0).abs() < 0.1, "exhausted inner vertical chains to opted-in strip");
    assert_eq!(rt.scroll.scrolls[&page].offset, 0.0);
}

#[test]
fn scroll_x_wheel_ignores_precise_ctrl_two_axis_and_consumed_on_wheel() {
    use crate::{Direction, GesturePhase, Mods, WheelEvent};

    // Precise trackpad (phased and unphased) and Ctrl+wheel do not remap to horizontal.
    let cfg = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: true, two_axis: false, inner_y: false };
    let mut rt = Runtime::new(cfg, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let (strip, page) = (node_id_by_key(&rt, "strip"), node_id_by_key(&rt, "page"));

    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Began));
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(50.0, 50.0).precise(true).phase(GesturePhase::Ended));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0, "phased precise trackpad must not remap");
    assert!((rt.scroll.scrolls[&page].offset - 40.0).abs() < 0.1);

    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(0.0, -25.0).at(50.0, 50.0).precise(true));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0, "unphased precise wheel must not remap");
    assert!((rt.scroll.scrolls[&page].offset - 65.0).abs() < 0.1);

    rt.frame(1.0);
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(50.0, 50.0).mods(ctrl));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0, "Ctrl+wheel must not remap");

    // Two-axis (scroll_xy) viewport does not remap vertical wheel even with scroll_x_wheel(true).
    let xy = XWheelCfg { width: 900.0, dir: Direction::Ltr, x_wheel: true, two_axis: true, inner_y: false };
    let mut rt = Runtime::new(xy, x_wheel_scene, (300.0, 300.0), Env::default());
    rt.frame(0.0);
    let strip = node_id_by_key(&rt, "strip");
    rt.wheel_event(WheelEvent::new(0.0, -45.0).at(50.0, 50.0));
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0, "scroll_xy must never remap vertical wheel");
    assert!((rt.scroll.scrolls[&strip].offset - 45.0).abs() < 0.1);

    // Consumed on_wheel blocks remapping; declined on_wheel sees raw vertical delta then scrolls X.
    #[derive(Default)]
    struct H { consume: bool, seen: Vec<(f32, f32)> }
    fn handled_view(_: &H, _: &mut Cx<H>) -> El {
        crate::col().key("strip").size(300.0, 100.0).scroll_x().scroll_x_wheel(true)
            .on_wheel(|s: &mut H, ev, _| { s.seen.push((ev.dx, ev.dy)); s.consume })
            .child(crate::el().w(900.0).h(100.0))
    }
    let mut rt = Runtime::new(H { consume: true, seen: Vec::new() }, handled_view, (300.0, 100.0), Env::default());
    rt.frame(0.0);
    let strip = node_id_by_key(&rt, "strip");
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(50.0, 50.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, [(0.0, -50.0)]);
    assert_eq!(rt.scroll.scrolls[&strip].x.offset, 0.0);

    rt.state.consume = false;
    rt.frame(1.0);
    rt.wheel_event(WheelEvent::new(0.0, -50.0).at(50.0, 50.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.seen, [(0.0, -50.0), (0.0, -50.0)]);
    assert!((rt.scroll.scrolls[&strip].x.offset - 50.0).abs() < 0.1);
}

#[test]
fn phased_hover_hold_slack_releases_within_one_microsecond_of_due() {
    let vid = NodeId(7);
    let hid = NodeId(11);
    let plain = crate::Mods::default();

    // 1. Vertical phased trackpad gesture + finger-lift MOMENTUM_GAP bridge.
    let mut vlock = WheelLock::default();
    vlock.began(1.0, false, false, None, true);
    vlock.delta(1.0, 0.0, -12.0, plain, None);
    vlock.set_owner(vlock.gesture, WheelOwner::Vertical);
    vlock.ran_vertical(vid, 1.0, 50.0, 50.0, -12.0, plain, true, true, false);
    let active_due = vlock
        .phased_hover_hold_due(1.0)
        .expect("active phased vertical scroll arms hold deadline");
    assert_eq!(
        vlock.phased_hover_hold_due(active_due - 2e-6),
        Some(active_due),
        "2 us before due stays outside 1e-6 slack"
    );
    assert!(vlock.phased_carrying(active_due - 2e-6));
    assert!(vlock.phased_carries_viewport(vid, active_due - 2e-6));
    assert_eq!(
        vlock.phased_hover_hold_due(active_due - 1e-9),
        None,
        "1 ns before due (within 1e-6 slack) must release cleanly"
    );
    assert!(!vlock.phased_carrying(active_due - 1e-9));
    assert!(!vlock.phased_carries_viewport(vid, active_due - 1e-9));

    // Normal finger lift arms MOMENTUM_GAP bridge with the same 1e-6 slack.
    vlock.ended_at(1.05, false);
    let gap_due = vlock
        .phased_hover_hold_due(1.05)
        .expect("finger lift arms MOMENTUM_GAP bridge");
    assert_eq!(vlock.phased_hover_hold_due(gap_due - 2e-6), Some(gap_due));
    assert!(vlock.phased_carrying(gap_due - 2e-6));
    assert_eq!(vlock.phased_hover_hold_due(gap_due - 1e-9), None);
    assert!(!vlock.phased_carrying(gap_due - 1e-9));
    assert!(!vlock.phased_carries_viewport(vid, gap_due - 1e-9));

    // 2. Horizontal phased trackpad gesture.
    let mut hlock = WheelLock::default();
    hlock.began(3.3, false, false, None, true);
    hlock.delta(3.3, -16.0, 0.0, plain, None);
    hlock.set_owner(hlock.gesture, WheelOwner::Horizontal(hid));
    let h_due = hlock
        .phased_hover_hold_due(3.3)
        .expect("active phased horizontal scroll arms hold deadline");
    assert_eq!(hlock.phased_hover_hold_due(h_due - 2e-6), Some(h_due));
    assert!(hlock.phased_carrying(h_due - 2e-6));
    assert!(hlock.phased_carries_viewport(hid, h_due - 2e-6));
    assert_eq!(hlock.phased_hover_hold_due(h_due - 1e-9), None);
    assert!(!hlock.phased_carrying(h_due - 1e-9));
    assert!(!hlock.phased_carries_viewport(hid, h_due - 1e-9));
}
#[test]
fn windows_wheel_spi_cache_hits_preserves_page_scroll_and_invalidates() {
    let cache = WindowsWheelSpiCache::new();
    let mut queries = 0usize;

    // 1. Cold vertical query runs once on success, then hits cache with zero queries.
    let v1 = cache.get_or_query(false, 3, || { queries += 1; Some(5) });
    let v2 = cache.get_or_query(false, 3, || { queries += 1; Some(9) });
    assert_eq!((v1, v2, queries), (5, 5, 1));

    // 2. Horizontal slot is independent and queries once.
    let h1 = cache.get_or_query(true, 1, || { queries += 1; Some(2) });
    let h2 = cache.get_or_query(true, 1, || { queries += 1; Some(7) });
    assert_eq!((h1, h2, queries), (2, 2, 2));

    // 3. Explicit invalidation forces an immediate fresh query, and u32::MAX (WHEEL_PAGESCROLL) caches cleanly.
    cache.invalidate();
    let p1 = cache.get_or_query(false, 3, || { queries += 1; Some(u32::MAX) });
    let p2 = cache.get_or_query(false, 3, || { queries += 1; Some(3) });
    assert_eq!((p1, p2, queries), (u32::MAX, u32::MAX, 3));

    // 4. Failed SystemParametersInfoW (`None`) returns default without poisoning the cache.
    cache.invalidate();
    let f1 = cache.get_or_query(false, 3, || { queries += 1; None });
    let f2 = cache.get_or_query(false, 3, || { queries += 1; Some(6) });
    let f3 = cache.get_or_query(false, 3, || { queries += 1; Some(9) });
    assert_eq!((f1, f2, f3, queries), (3, 6, 6, 5));

    // 5. Concurrent `invalidate()` during an in-flight query prevents caching the stale result.
    cache.invalidate();
    let r1 = cache.get_or_query(false, 3, || {
        queries += 1;
        cache.invalidate();
        Some(4)
    });
    let r2 = cache.get_or_query(false, 3, || { queries += 1; Some(8) });
    let r3 = cache.get_or_query(false, 3, || { queries += 1; Some(1) });
    assert_eq!((r1, r2, r3, queries), (4, 8, 8, 7));
}
