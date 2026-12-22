//! `Live::set_with_velocity`: a smoothed binding's spring starts at the velocity given, not
//! the one it has; an unsmoothed binding lands as with `set`.
use super::*;
use crate::Live;

struct App {
    smooth: bool,
    offset: Live<[f32; 2]>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let offset = if s.smooth { s.offset.smooth(Spring::new(0.3, 0.0)) } else { (&s.offset).into() };
    col().size(300.0, 200.0).child(el().key("bound").size(50.0, 50.0).live_offset(offset))
}

/// The bound element's offset and its velocity, a few frames after `go` sent it from 100 to 0.
fn after(smooth: bool, go: impl Fn(&Live<[f32; 2]>)) -> (f32, f32) {
    let offset = Live::new([100.0, 0.0]);
    let mut rt = Runtime::new(App { smooth, offset: offset.clone() }, view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    go(&offset);
    for _ in 0..3 {
        rt.frame(1.0 / 120.0);
    }
    let id = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.named("bound")).unwrap().id;
    let at = rt.scene.get(id, rune_motion::prop::OFFSET).unwrap().x;
    let v = rt.scene.store().velocity(id, rune_motion::prop::OFFSET).map_or(0.0, |v| v.x);
    (at, v)
}

#[test]
fn a_smoothed_binding_starts_at_the_velocity_given() {
    let (from_rest, v_rest) = after(true, |o| { o.set([0.0, 0.0]); });
    let (moving, v_moving) = after(true, |o| { o.set_with_velocity([0.0, 0.0], [-2000.0, 0.0]); });
    assert!(from_rest > 0.0 && from_rest < 100.0, "control: it springs toward 0 ({from_rest})");
    assert!(moving < from_rest - 10.0, "already moving fast, it's further along: {moving} vs {from_rest}");
    assert!(v_moving < v_rest, "and faster: {v_moving} vs {v_rest}");
    let (rising, _) = after(true, |o| { o.set_with_velocity([0.0, 0.0], [2000.0, 0.0]); });
    assert!(rising > from_rest, "moving away first, it's behind: {rising} vs {from_rest}");
}

#[test]
fn an_unsmoothed_binding_lands_as_with_set() {
    let (at, _) = after(false, |o| { o.set_with_velocity([0.0, 0.0], [-2000.0, 0.0]); });
    assert_eq!(at, 0.0);
}
