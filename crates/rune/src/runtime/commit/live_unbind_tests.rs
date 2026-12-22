//! Tests for unbinding live transform/visual bindings mid-flight, `Live::snap` mid-flight, and
//! changing transform origin while offset/scale springs are running.

use rune_motion::{NodeId, Vec2, prop};

use crate::el::el;
use crate::runtime::AnimSource;
use crate::{Cx, El, Env, Live, Runtime, Spring};

const DT: f64 = 1.0 / 60.0;

fn node_id<S: 'static>(rt: &Runtime<S>, key: &str) -> NodeId {
    rt.tree.iter_nodes().find(|n| n.named(key)).expect("node present").id
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).expect("element present").rect
}

#[test]
fn unbinding_live_offset_and_scale_mid_flight_cancels_springs() {
    struct State {
        bound: bool,
        offset: Live<[f32; 2]>,
        scale: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut box_el = el().key("card").absolute(20.0, 30.0).size(200.0, 100.0);
        if s.bound {
            let spring = Spring::new(0.3, 0.0);
            box_el = box_el
                .origin(0.0, 0.0)
                .live_offset(s.offset.smooth(spring))
                .live_scale(s.scale.smooth(spring));
        }
        el().key("root").size(400.0, 300.0).instant_changes().child(box_el)
    }

    let offset = Live::new([120.0, 160.0]);
    let scale = Live::new(0.25);
    let mut rt = Runtime::new(
        State { bound: true, offset: offset.clone(), scale: scale.clone() },
        view,
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    // Start both springs heading toward their unbound defaults (ZERO and 1.0).
    offset.set([0.0, 0.0]);
    scale.set(1.0);
    rt.frame(DT);
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OFFSET), "offset spring should be mid-flight");
    assert!(rt.scene.store().is_animating(id, prop::SCALE), "scale spring should be mid-flight");

    // Unbind both properties mid-flight on an instant commit (`tx.instant()`, which enables
    // `keep_flights(true)`), while also dropping `.origin(0.0, 0.0)`.
    rt.update(|s, tx| {
        tx.instant();
        s.bound = false;
    });
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(!rt.scene.store().is_animating(id, prop::OFFSET), "offset spring must be cancelled on unbind");
    assert!(!rt.scene.store().is_animating(id, prop::SCALE), "scale spring must be cancelled on unbind");
    assert!(!rt.scene.store().running(), "no motion track may remain running after unbind");
    assert_eq!(rt.motion.anim_sources() & (AnimSource::TRACKS | AnimSource::LIVE), 0);
    assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(rt.scene.get(id, prop::SCALE), Some(1.0));
    assert_eq!(rect_of(&rt, "card"), [20.0, 30.0, 200.0, 100.0]);
}

#[test]
fn changing_origin_mid_flight_cancels_running_offset_and_scale_springs() {
    struct State {
        top_left_origin: bool,
        offset: Live<[f32; 2]>,
        scale: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spring = Spring::new(0.3, 0.0);
        let mut box_el = el()
            .key("card")
            .absolute(20.0, 30.0)
            .size(200.0, 100.0)
            .live_offset(s.offset.smooth(spring))
            .live_scale(s.scale.smooth(spring));
        if s.top_left_origin {
            box_el = box_el.origin(0.0, 0.0);
        }
        el().key("root").size(400.0, 300.0).instant_changes().child(box_el)
    }

    let offset = Live::new([80.0, 90.0]);
    let scale = Live::new(0.3);
    let mut rt = Runtime::new(
        State { top_left_origin: true, offset: offset.clone(), scale: scale.clone() },
        view,
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    offset.set([0.0, 0.0]);
    scale.set(1.0);
    rt.frame(DT);
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OFFSET));
    assert!(rt.scene.store().is_animating(id, prop::SCALE));

    // Change transform origin mid-flight while keeping the bindings attached.
    rt.state.top_left_origin = false;
    rt.invalidate();
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(!rt.scene.store().is_animating(id, prop::OFFSET), "origin change must cancel running offset spring");
    assert!(!rt.scene.store().is_animating(id, prop::SCALE), "origin change must cancel running scale spring");
    assert!(!rt.scene.store().running(), "no motion track may remain running after origin change");
    assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(rt.scene.get(id, prop::SCALE), Some(1.0));
    assert_eq!(rect_of(&rt, "card"), [20.0, 30.0, 200.0, 100.0]);
}

#[test]
fn changing_origin_from_rest_preserves_new_static_scale_animation() {
    struct State {
        top_left_origin: bool,
        scaled: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut box_el = el().key("card").absolute(50.0, 50.0).size(120.0, 80.0);
        if s.top_left_origin {
            box_el = box_el.origin(0.0, 0.0);
        }
        if s.scaled {
            box_el = box_el.scale(0.8);
        }
        el().key("root").size(400.0, 300.0).child(box_el)
    }

    let mut rt = Runtime::new(
        State { top_left_origin: true, scaled: false },
        view,
        (400.0, 300.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    // At rest (scale == 1.0), change origin and start a new static scale animation.
    rt.state.top_left_origin = false;
    rt.state.scaled = true;
    rt.invalidate();
    rt.frame(DT);

    assert!(rt.scene.store().running(), "brand-new static scale animation after origin change from rest must run");
    let rect = rect_of(&rt, "card");
    assert!(rect[2] > 120.0 * 0.8 + 1.0 && rect[2] < 120.0, "expected mid-flight scale width, got {rect:?}");
}

#[test]
fn unbinding_live_opacity_and_rotation_mid_flight_cancels_springs() {
    struct State {
        bound: bool,
        opacity: Live<f32>,
        rotation: Live<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut box_el = el().key("card").absolute(10.0, 10.0).size(100.0, 100.0);
        if s.bound {
            let spring = Spring::new(0.3, 0.0);
            box_el = box_el
                .live_opacity(s.opacity.smooth(spring))
                .live_rotation(s.rotation.smooth(spring));
        }
        el().key("root").size(200.0, 200.0).instant_changes().child(box_el)
    }

    let opacity = Live::new(0.1);
    let rotation = Live::new(1.5);
    let mut rt = Runtime::new(
        State { bound: true, opacity: opacity.clone(), rotation: rotation.clone() },
        view,
        (200.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    opacity.set(1.0);
    rotation.set(0.0);
    rt.frame(DT);
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OPACITY));
    assert!(rt.scene.store().is_animating(id, prop::ROTATION));

    rt.state.bound = false;
    rt.invalidate();
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(!rt.scene.store().is_animating(id, prop::OPACITY));
    assert!(!rt.scene.store().is_animating(id, prop::ROTATION));
    assert!(!rt.scene.store().running());
    assert_eq!(rt.scene.get(id, prop::OPACITY), Some(1.0));
    assert_eq!(rt.scene.get(id, prop::ROTATION), Some(0.0));
}

#[test]
fn live_snap_mid_flight_to_same_target_cancels_spring() {
    struct State {
        offset: Live<[f32; 2]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spring = Spring::new(0.3, 0.0);
        el().key("root").size(300.0, 200.0).child(
            el().key("card").absolute(20.0, 20.0).size(100.0, 80.0).live_offset(s.offset.smooth(spring)),
        )
    }

    let offset = Live::new([100.0, 50.0]);
    let mut rt = Runtime::new(State { offset: offset.clone() }, view, (300.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Start a spring heading to [0, 0], then explicitly snap to [0, 0] mid-flight.
    offset.set([0.0, 0.0]);
    rt.frame(DT);
    rt.frame(DT);
    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OFFSET));

    offset.snap([0.0, 0.0]);
    rt.frame(DT);
    assert!(!rt.scene.store().is_animating(id, prop::OFFSET), "Live::snap must cancel in-flight spring even to same target");
    assert_eq!(rt.scene.get(id, prop::OFFSET), Some(Vec2::ZERO));
    assert_eq!(rect_of(&rt, "card"), [20.0, 20.0, 100.0, 80.0]);
}

#[test]
fn memo_reused_node_with_non_default_origin_keeps_running_springs() {
    struct State {
        version: u64,
        sibling_tick: u64,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let v = s.version;
        let wrap = crate::memo("origin-wrap", v, move || {
            let x = if v == 0 { 0.0 } else { 120.0 };
            let sc = if v == 0 { 1.0 } else { 0.75 };
            el().size(300.0, 200.0)
                .child(el().key("card").absolute(20.0, 20.0).size(100.0, 80.0).offset(x, 0.0).origin(0.0, 0.0).scale(sc))
        });
        el().key("root")
            .size(400.0, 300.0)
            .child(wrap)
            .child(el().key(format!("sib-{}", s.sibling_tick)).size(10.0, 10.0))
    }

    let mut rt = Runtime::new(State { version: 0, sibling_tick: 0 }, view, (400.0, 300.0), Env::new(false, 1.0));
    rt.frame(0.0);

    // Start offset and static scale springs on the memoized node with .origin(0.0, 0.0).
    rt.update(|s, _| s.version = 1);
    rt.frame(DT);
    rt.frame(DT);
    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OFFSET), "offset spring should be running");
    let before = rect_of(&rt, "card");
    assert!(before[2] > 76.0 && before[2] < 99.0, "expected mid-flight scale width, got {before:?}");

    // Trigger a sibling rebuild while the memoized card is reused via same_path moved_stub.
    rt.update(|s, _| s.sibling_tick = 1);
    rt.frame(DT);

    let id = node_id(&rt, "card");
    assert!(rt.scene.store().is_animating(id, prop::OFFSET), "memo reuse must not snap offset spring");
    let after = rect_of(&rt, "card");
    assert!(after[2] > 76.0, "memo reuse must not snap scale spring to final width 75.0: {after:?}");
}
