use rune_motion::prelude::*;
use rune_motion::{Edge, Effect, Phase, prop};

fn spec(x: f32, y: f32, w: f32, h: f32) -> NodeSpec {
    NodeSpec::new(Rect::new(x, y, w, h))
}

fn near(actual: f32, expected: f32, tol: f32, label: &str) {
    assert!(
        (actual - expected).abs() <= tol,
        "{label}: actual={actual:.5}, expected={expected:.5}, tol={tol}"
    );
}

#[test]
fn transition_struct_literal_remains_unchanged() {
    let t = Transition {
        insertion: Effect::opacity(0.0),
        removal: Effect::opacity(0.0),
        pop_layout: true,
        springs: SpringPair::new(Spring::SMOOTH, Spring::SMOOTH),
    };
    assert!(t.pop_layout);
}

#[test]
fn default_without_opacity_motion_creates_no_extra_track_and_matches_spatial() {
    let mut s = Scene::new();
    let id = NodeId(1);
    s.set_transition_motion(id, Curve::linear(0.4), Curve::linear(0.2));
    s.insert(id, spec(0.0, 0.0, 100.0, 60.0).transition(Transition::scale(0.9)), Mount::Animated);
    s.frame_at(0.0);
    assert!(!s.store().has(id, prop::PRESENCE_OPACITY));

    s.frame_at(0.2);
    let p = s.presented(id).unwrap();
    near(p.opacity, 0.5, 1e-4, "opacity follows spatial linear");
    near(p.transform.scale.x, 0.95, 1e-4, "scale follows spatial linear");
    assert_eq!(p.phase, Phase::Entering);

    s.frame_at(0.45);
    assert_eq!(s.phase(id), Some(Phase::Present));
    assert!(!s.store().has(id, prop::PRESENCE_OPACITY));
}

#[test]
fn enter_opacity_and_blur_follow_fast_ease_while_spatial_spring_overshoots() {
    let spatial = Spring::from_omega_zeta(380.0_f32.sqrt(), 0.8);
    let tr = Transition::blur_replace().springs(SpringPair::new(spatial, spatial));
    let mut s = Scene::new();
    let id = NodeId(10);
    s.set_transition_opacity_motion(
        id,
        Curve::tween(0.10, Easing::EASE_OUT),
        Curve::tween(0.08, Easing::EASE_IN),
    );
    s.insert(id, spec(0.0, 0.0, 120.0, 80.0).transition(tr), Mount::Animated);
    s.frame_at(0.0);

    // At 50 ms: opacity and blur follow 100 ms EASE_OUT (~0.6846), well ahead of the spring (~0.28).
    s.frame_at(0.05);
    let mid = s.presented(id).unwrap();
    let e_mid = Easing::EASE_OUT.eval(0.5);
    near(mid.opacity, e_mid, 1e-3, "50 ms opacity follows EASE_OUT");
    near(mid.blur, 1.5 * (1.0 - e_mid), 2e-3, "50 ms blur follows EASE_OUT");
    assert!(
        mid.transform.scale.x < 0.975,
        "50 ms scale should still follow spatial spring (~0.971), got {}",
        mid.transform.scale.x
    );
    assert_eq!(mid.phase, Phase::Entering);

    // At 100 ms: opacity (1.0) and blur (0.0) are done, while scale is still springing -> still Entering.
    s.frame_at(0.101);
    let fx_done = s.presented(id).unwrap();
    near(fx_done.opacity, 1.0, 1e-4, "opacity finished at 100 ms");
    near(fx_done.blur, 0.0, 1e-4, "blur finished at 100 ms");
    assert!(fx_done.transform.scale.x < 0.995, "scale still entering at 100 ms: {}", fx_done.transform.scale.x);
    assert_eq!(fx_done.phase, Phase::Entering, "must remain Entering until spatial track also settles");

    // Around 270 ms: underdamped spatial spring overshoots past 1.0 while opacity/blur stay clean.
    let mut saw_scale_overshoot = false;
    for step in 11..=40 {
        let t = step as f64 * 0.01;
        s.frame_at(t);
        let p = s.presented(id).unwrap();
        if p.transform.scale.x > 1.0002 {
            saw_scale_overshoot = true;
        }
        near(p.opacity, 1.0, 1e-6, "opacity must never overshoot");
        near(p.blur, 0.0, 1e-6, "blur must never overshoot");
    }
    assert!(saw_scale_overshoot, "spatial spring should overshoot past 1.0");

    // Once spatial spring settles too, phase transitions to Present.
    s.frame_at(2.0);
    assert_eq!(s.phase(id), Some(Phase::Present));
}

#[test]
fn enter_waits_for_slow_opacity_after_fast_spatial_settles() {
    let mut s = Scene::new();
    let id = NodeId(11);
    s.set_transition_motion(id, Curve::linear(0.08), Curve::linear(0.08));
    s.set_transition_opacity_motion(id, Curve::linear(0.32), Curve::linear(0.32));
    s.insert(
        id,
        spec(0.0, 0.0, 100.0, 50.0).transition(Transition::offset(40.0, 0.0).combined(Transition::opacity())),
        Mount::Animated,
    );
    s.frame_at(0.0);

    // At 160 ms: spatial offset already settled at x = 0, opacity is at 0.5 -> still Entering.
    s.frame_at(0.16);
    let p = s.presented(id).unwrap();
    near(p.rect.x, 0.0, 1e-3, "spatial offset settled");
    near(p.opacity, 0.5, 1e-3, "opacity halfway through 320 ms linear");
    assert_eq!(p.phase, Phase::Entering, "phase waits for slower opacity track");

    s.frame_at(0.33);
    let done = s.presented(id).unwrap();
    near(done.opacity, 1.0, 1e-4, "opacity settled");
    assert_eq!(done.phase, Phase::Present);
}

#[test]
fn exit_waits_when_spatial_settles_before_opacity() {
    let mut s = Scene::new();
    let id = NodeId(12);
    s.set_transition_motion(id, Anim::INSTANT, Curve::linear(0.08));
    s.set_transition_opacity_motion(id, Anim::INSTANT, Curve::linear(0.32));
    s.insert(
        id,
        spec(0.0, 0.0, 100.0, 50.0).transition(Transition::scale(0.9).combined(Transition::offset(20.0, 0.0))),
        Mount::Initial,
    );
    s.frame_at(0.0);

    s.remove(id);
    s.frame_at(0.0);

    // Spatial settles at 80 ms, but opacity is still 0.75 -> MUST NOT retire!
    let out = s.frame_at(0.085);
    assert!(out.exited.is_empty(), "must not retire when only spatial settled");
    let p = s.presented(id).unwrap();
    assert!(matches!(p.phase, Phase::Exiting { .. }));
    near(p.transform.scale.x, 0.9, 1e-3, "spatial scale at removal target");
    near(p.rect.x, 20.0, 0.1, "spatial offset at removal target");
    near(p.opacity, 1.0 - 0.085 / 0.32, 2e-3, "opacity still fading");

    // Still exiting at midpoint 160 ms.
    let out = s.frame_at(0.16);
    assert!(out.exited.is_empty());
    near(s.presented(id).unwrap().opacity, 0.5, 1e-3, "opacity at 50%");

    // Retires once opacity completes.
    let out = s.frame_at(0.325);
    assert_eq!(out.exited, &[id]);
    assert!(!s.contains(id));
}

#[test]
fn exit_instant_spatial_with_delayed_opacity_waits_for_both() {
    let mut s = Scene::new();
    let id = NodeId(13);
    s.set_transition_motion(id, Anim::INSTANT, Anim::INSTANT);
    s.set_transition_opacity_motion(id, Anim::INSTANT, Curve::linear(0.20).delay(0.10));
    s.insert(id, spec(0.0, 0.0, 80.0, 40.0).transition(Transition::scale(0.9)), Mount::Initial);
    s.frame_at(0.0);

    s.remove(id);
    let out0 = s.frame_at(0.0);
    assert!(out0.exited.is_empty(), "delayed opacity keeps exit alive after instant spatial");
    let p0 = s.presented(id).unwrap();
    near(p0.transform.scale.x, 0.9, 1e-4, "spatial jumped to 0.9");
    near(p0.opacity, 1.0, 1e-4, "opacity holding during delay");

    let out_mid = s.frame_at(0.20);
    assert!(out_mid.exited.is_empty());
    near(s.presented(id).unwrap().opacity, 0.5, 2e-3, "opacity fading halfway after delay");

    let out_end = s.frame_at(0.31);
    assert_eq!(out_end.exited, &[id]);
}

#[test]
fn exit_fast_opacity_retires_once_invisible_without_waiting_for_invisible_spatial_tail() {
    let mut s = Scene::new();
    let id = NodeId(14);
    s.set_transition_motion(id, Anim::INSTANT, Curve::linear(0.50));
    s.set_transition_opacity_motion(id, Anim::INSTANT, Curve::linear(0.10));
    s.insert(id, spec(0.0, 0.0, 100.0, 50.0).transition(Transition::scale(0.9)), Mount::Initial);
    s.frame_at(0.0);

    s.remove(id);
    s.frame_at(0.0);

    // At 50 ms: opacity is 0.50 (100 ms fade), scale is 0.99 (500 ms linear = 10% through).
    let out = s.frame_at(0.05);
    assert!(out.exited.is_empty());
    let p = s.presented(id).unwrap();
    near(p.opacity, 0.5, 1e-3, "opacity at 50% of 100 ms");
    near(p.transform.scale.x, 0.99, 1e-3, "scale at 10% of 500 ms");

    // At 101 ms: opacity < 1/255 -> invisible exit retires cleanly.
    let out = s.frame_at(0.101);
    assert_eq!(out.exited, &[id]);
}

#[test]
fn spatial_reveal_and_draw_stay_on_spatial_curve() {
    let mut s = Scene::new();
    let rev = NodeId(20);
    let drw = NodeId(21);
    s.set_transition_motion(rev, Curve::linear(0.40), Curve::linear(0.40));
    s.set_transition_opacity_motion(rev, Curve::linear(0.10), Curve::linear(0.10));
    s.insert(
        rev,
        spec(0.0, 0.0, 100.0, 40.0).transition(Transition::reveal(Edge::Leading).combined(Transition::opacity())),
        Mount::Animated,
    );
    s.set_transition_motion(drw, Curve::linear(0.40), Curve::linear(0.40));
    s.set_transition_opacity_motion(drw, Curve::linear(0.10), Curve::linear(0.10));
    s.insert(
        drw,
        spec(0.0, 50.0, 100.0, 40.0).transition(Transition::draw().combined(Transition::opacity())),
        Mount::Animated,
    );
    s.frame_at(0.0);
    s.frame_at(0.10);

    let pr = s.presented(rev).unwrap();
    near(pr.opacity, 1.0, 1e-4, "reveal opacity finished at 100 ms");
    near(pr.mask.inset.0[2], 75.0, 0.5, "reveal mask inset still at 25% progress (75% hidden)");

    let pd = s.presented(drw).unwrap();
    near(pd.opacity, 1.0, 1e-4, "draw opacity finished at 100 ms");
    near(pd.draw, 0.25, 1e-3, "draw progress stays on 400 ms spatial curve");
}

#[test]
fn opacity_window_and_fade_last_sample_effects_track() {
    let mut s = Scene::new();
    let id = NodeId(30);
    // Spatial takes 0.40s, effects takes 0.20s with roll's insertion opacity_window (0.45, 1.0).
    s.set_transition_motion(id, Curve::linear(0.40), Curve::linear(0.40));
    s.set_transition_opacity_motion(id, Curve::linear(0.20), Curve::linear(0.20));
    s.insert(id, spec(0.0, 0.0, 100.0, 40.0).transition(Transition::roll(Edge::Top)), Mount::Animated);
    s.frame_at(0.0);

    // At t = 0.08: p_fx = 0.40 (< 0.45 window start) -> opacity still 0.0; spatial moved 20%.
    s.frame_at(0.08);
    let p1 = s.presented(id).unwrap();
    near(p1.opacity, 0.0, 1e-5, "still below roll opacity_window start");
    near(p1.rect.y, -32.0, 0.2, "spatial offset at 20%");

    // At t = 0.145: p_fx = 0.725 (midpoint of 0.45..1.0 -> smoothstep(0.5) = 0.5); spatial only at 0.3625.
    s.frame_at(0.145);
    let p2 = s.presented(id).unwrap();
    near(p2.opacity, 0.5, 2e-3, "roll opacity_window sampled from effects track");

    // fade_last on exit: fast spatial (0.10s), slow effects (0.40s) with fade_last(0.10).
    let pane = NodeId(31);
    s.set_transition_motion(pane, Anim::INSTANT, Curve::linear(0.10));
    s.set_transition_opacity_motion(pane, Anim::INSTANT, Curve::linear(0.40));
    s.insert(
        pane,
        spec(0.0, 0.0, 200.0, 100.0).transition(Transition::move_edge(Edge::Leading).fade_last(0.10)),
        Mount::Initial,
    );
    s.frame_at(0.5);
    s.remove(pane);
    s.frame_at(0.5);

    // At +0.20s: spatial already finished (-200), p_fx = 0.50 (> 0.10) -> opacity still 1.0!
    let out = s.frame_at(0.70);
    assert!(out.exited.is_empty());
    let pp = s.presented(pane).unwrap();
    near(pp.rect.x, -200.0, 0.5, "pane finished sliding");
    near(pp.opacity, 1.0, 1e-5, "fade_last stays opaque while p_fx > 0.10");

    // At +0.38s: p_fx = 0.05 (midpoint of 0.0..0.10 -> smoothstep(0.5) = 0.5).
    let out = s.frame_at(0.88);
    assert!(out.exited.is_empty());
    near(s.presented(pane).unwrap().opacity, 0.5, 2e-3, "fade_last fading inside final sliver of effects track");

    let out = s.frame_at(0.905);
    assert_eq!(out.exited, &[pane]);
}

#[test]
fn clear_transition_opacity_motion_and_insert_delayed_and_compact() {
    let mut s = Scene::new();
    let id = NodeId(40);
    s.set_transition_motion(id, Curve::linear(0.20), Curve::linear(0.20));
    s.set_transition_opacity_motion(id, Curve::linear(0.10), Curve::linear(0.50));
    s.insert_delayed(id, spec(0.0, 0.0, 60.0, 40.0).transition(Transition::scale(0.9)), Mount::Animated, 0.10);
    s.frame_at(0.0);

    // During insert_delayed hold (t = 0.05): both tracks wait at absent pose.
    s.frame_at(0.05);
    let held = s.presented(id).unwrap();
    near(held.opacity, 0.0, 1e-5, "opacity held during enter_delay");
    near(held.transform.scale.x, 0.9, 1e-5, "scale held during enter_delay");

    // At t = 0.15 (50 ms past delay): opacity = 0.5, scale = 0.925.
    s.frame_at(0.15);
    let active = s.presented(id).unwrap();
    near(active.opacity, 0.5, 2e-3, "opacity 50% after delay");
    near(active.transform.scale.x, 0.925, 2e-3, "scale 25% after delay");

    // Settle, compact, clear override, and verify exit falls back to 200 ms spatial curve (not 500 ms).
    s.frame_at(0.50);
    assert_eq!(s.phase(id), Some(Phase::Present));
    s.shrink_to_live();
    s.clear_transition_opacity_motion(id);
    s.remove(id);
    s.frame_at(0.50);
    s.frame_at(0.60);
    near(s.presented(id).unwrap().opacity, 0.5, 2e-3, "cleared override falls back to 200 ms spatial exit");
    let out = s.frame_at(0.71);
    assert_eq!(out.exited, &[id]);
}

#[test]
fn reduced_motion_suppresses_spatial_and_caps_opacity_curve() {
    let mut s = Scene::new();
    s.set_reduced_motion(true);
    let long_id = NodeId(50);
    let short_id = NodeId(51);

    s.set_transition_opacity_motion(long_id, Curve::linear(0.80), Curve::linear(0.80));
    s.insert(long_id, spec(0.0, 0.0, 80.0, 40.0).transition(Transition::blur_replace()), Mount::Animated);

    s.set_transition_opacity_motion(short_id, Curve::linear(0.10), Curve::linear(0.10));
    s.insert(short_id, spec(100.0, 0.0, 80.0, 40.0).transition(Transition::scale(0.9)), Mount::Animated);

    s.frame_at(0.0);
    s.frame_at(0.05);
    let ps = s.presented(short_id).unwrap();
    near(ps.opacity, Easing::EASE_IN_OUT.eval(0.5), 2e-3, "short reduced fade keeps 0.10s duration");
    near(ps.transform.scale.x, 1.0, 1e-6, "scale suppressed under Reduce Motion");

    let pl = s.presented(long_id).unwrap();
    near(pl.blur, 0.0, 1e-6, "blur suppressed under Reduce Motion");
    near(pl.transform.scale.x, 1.0, 1e-6, "scale suppressed under Reduce Motion");

    // At 0.185s: long 0.80s enter capped to REDUCED_FADE (0.18s) has reached full opacity and Present.
    s.frame_at(0.185);
    near(s.presented(long_id).unwrap().opacity, 1.0, 1e-4, "long enter capped at 0.18s REDUCED_FADE");
    assert_eq!(s.phase(long_id), Some(Phase::Present));

    // Exit of short_id finishes at 0.10s under Reduce Motion.
    s.remove(short_id);
    s.frame_at(0.185);
    let out = s.frame_at(0.29);
    assert_eq!(out.exited, &[short_id]);

    // Exit of long_id capped to REDUCED_FADE (0.18s).
    s.remove(long_id);
    s.frame_at(0.29);
    let out = s.frame_at(0.48);
    assert_eq!(out.exited, &[long_id]);
}

#[test]
fn mid_entrance_exit_and_mid_exit_revive_on_scene_are_continuous() {
    let mut s = Scene::new();
    let id = NodeId(60);
    s.set_transition_motion(id, Curve::linear(0.40), Curve::linear(0.40));
    s.set_transition_opacity_motion(id, Curve::linear(0.10), Curve::linear(0.20));
    s.insert(id, spec(0.0, 0.0, 100.0, 50.0).transition(Transition::blur_replace()), Mount::Animated);
    s.frame_at(0.0);

    // At t = 0.06: p_spatial = 0.15, p_fx = 0.60.
    s.frame_at(0.06);
    let before_exit = s.presented(id).unwrap();
    s.remove(id);
    s.frame_at(0.06);
    let at_exit = s.presented(id).unwrap();
    near(at_exit.opacity, before_exit.opacity, 1e-3, "exit opacity continuous");
    near(at_exit.blur, before_exit.blur, 1e-3, "exit blur continuous");
    near(at_exit.transform.scale.x, before_exit.transform.scale.x, 1e-3, "exit scale continuous");

    // Step partially into exit, then revive.
    s.frame_at(0.11);
    let before_revive = s.presented(id).unwrap();
    assert!(matches!(before_revive.phase, Phase::Exiting { .. }));
    s.insert(id, spec(0.0, 0.0, 100.0, 50.0).transition(Transition::blur_replace()), Mount::Animated);
    s.frame_at(0.11);
    let at_revive = s.presented(id).unwrap();
    assert_eq!(at_revive.phase, Phase::Entering);
    near(at_revive.opacity, before_revive.opacity, 1e-3, "revive opacity continuous");
    near(at_revive.blur, before_revive.blur, 1e-3, "revive blur continuous");
    near(at_revive.transform.scale.x, before_revive.transform.scale.x, 1e-3, "revive scale continuous");

    s.frame_at(1.0);
    let landed = s.presented(id).unwrap();
    assert_eq!(landed.phase, Phase::Present);
    near(landed.opacity, 1.0, 1e-5, "landed opacity");
    near(landed.blur, 0.0, 1e-5, "landed blur");
    near(landed.transform.scale.x, 1.0, 1e-5, "landed scale");
}
