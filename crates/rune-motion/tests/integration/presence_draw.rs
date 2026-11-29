//! The drawn-shape lane (`Transition::draw`) when a presence turns round mid-flight: an entrance
//! removed part way, or an exit brought back, keeps how much of the shape is drawn, then lands
//! exactly on the look it is heading for.

use rune_motion::prelude::*;
use rune_motion::{Phase, prop};

const HZ: f64 = 120.0;
const ID: NodeId = NodeId(1);

fn springs() -> SpringPair {
    SpringPair::new(Spring::new(0.4, 0.0), Spring::new(0.4, 0.0))
}

fn spec(transition: Transition) -> NodeSpec {
    NodeSpec::new(Rect::new(0.0, 0.0, 120.0, 40.0)).transition(transition.springs(springs()))
}

/// A scene whose first frame has passed, so the node under test animates in.
fn scene() -> Scene {
    let mut s = Scene::new();
    s.insert(NodeId(9), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    s.frame_at(0.0);
    s
}

fn shown(s: &mut Scene, t: f64) -> Presented {
    s.frame_at(t).changed.iter().find(|p| p.node == ID).copied().expect("the node presents")
}

/// Frames from just after `from` through `until`, returning the last time framed.
fn run(s: &mut Scene, from: f64, until: f64) -> f64 {
    let mut t = from;
    while t + 1.0 / HZ <= until + 1e-9 {
        t += 1.0 / HZ;
        s.frame_at(t);
    }
    t
}

fn mid_flight(s: &Scene, what: &str) {
    let p = s.store().sample(ID, prop::PRESENCE).unwrap();
    assert!(p > 0.1 && p < 0.9, "{what}: presence {p} is not mid-flight");
}

fn same_draw(before: &Presented, after: &Presented, what: &str) {
    assert!((before.draw - after.draw).abs() < 1e-4, "{what}: draw jumps {} → {}", before.draw, after.draw);
    assert!((before.opacity - after.opacity).abs() < 1e-4, "{what}: opacity jumps {} → {}", before.opacity, after.opacity);
}

/// Removed mid-entrance, it leaves from the drawing it had reached.
fn reverse(s: &mut Scene, transition: Transition, from: f64) -> f64 {
    let t = run(s, from, from + 0.1);
    mid_flight(s, "entrance");
    let before = shown(s, t);
    s.remove(ID);
    let after = shown(s, t);
    same_draw(&before, &after, &format!("{transition:?} removed mid-entrance"));
    assert!(matches!(after.phase, Phase::Exiting { .. }));
    t
}

/// Brought back mid-exit, it carries on from the drawing it had reached and lands fully drawn.
fn revive(s: &mut Scene, transition: Transition, from: f64) {
    let t = run(s, from, from + 0.1);
    mid_flight(s, "exit");
    let before = shown(s, t);
    s.insert(ID, spec(transition), Mount::Animated);
    let after = shown(s, t);
    same_draw(&before, &after, &format!("{transition:?} revived mid-exit"));
    assert_eq!(after.phase, Phase::Entering);
    run(s, t, t + 2.0);
    let rest = s.presented(ID).expect("still mounted");
    assert_eq!((rest.phase, rest.draw, rest.opacity), (Phase::Present, 1.0, 1.0));
}

#[test]
fn an_entrance_removed_mid_flight_keeps_its_drawing() {
    for transition in [
        Transition::asymmetric(Transition::draw(), Transition::opacity()),
        Transition::asymmetric(Transition::opacity(), Transition::draw()),
        // Already continuous before lane 8 was solved: the drawing enters and leaves the same way.
        Transition::draw(),
        Transition::push(Edge::Bottom).combined(Transition::draw()),
    ] {
        let mut s = scene();
        s.insert(ID, spec(transition), Mount::Animated);
        reverse(&mut s, transition, 0.0);
    }
}

#[test]
fn an_exit_from_an_entrance_that_never_played_revives_with_its_drawing() {
    for transition in [Transition::draw(), Transition::asymmetric(Transition::draw(), Transition::opacity())] {
        let mut s = scene();
        // Removed while its entrance still waits, it leaves from its undrawn insertion look.
        s.insert_delayed(ID, spec(transition), Mount::Animated, 0.5);
        s.frame_at(0.0);
        s.remove(ID);
        revive(&mut s, transition, 0.0);
    }
}

#[test]
fn an_entrance_turned_round_twice_keeps_its_drawing() {
    for transition in [
        Transition::asymmetric(Transition::draw(), Transition::opacity()),
        Transition::asymmetric(Transition::opacity(), Transition::draw()),
    ] {
        let mut s = scene();
        s.insert(ID, spec(transition), Mount::Animated);
        let t = reverse(&mut s, transition, 0.0);
        revive(&mut s, transition, t);
    }
}
