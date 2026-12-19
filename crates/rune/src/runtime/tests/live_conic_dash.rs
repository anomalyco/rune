//! Headless `Runtime` tests proving conic-gradient start angle and border dash phase advance
//! cleanly via `Live<f32>` bindings (`El::live_conic_angle`, `El::live_dash_phase`) and animation
//! loops (`LoopSpec::conic_angle`, `LoopSpec::dash_phase`) with zero `view()` rebuilds.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::time::Duration;

use super::*;
use crate::{Live, LoopSpec, Tween};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn halo_stops() -> [(f32, Color); 3] {
    [(0.0, RED), (0.5, BLUE), (1.0, RED)]
}

fn conic_angle_of<S: 'static>(rt: &Runtime<S>) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Radial) && i.uv[2] < 0.0)
        .expect("expected conic gradient KIND_RADIAL instance")
        .uv[3]
}

fn dash_phase_of<S: 'static>(rt: &Runtime<S>) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Dashed) && i.uv[3] == 0.0)
        .expect("expected dashed border KIND_DASHED instance")
        .uv[2]
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

#[test]
#[cfg(target_pointer_width = "64")]
fn el_and_node_sizes_remain_pinned() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
}

#[test]
fn conic_angle_and_dash_phase_loops_advance_without_view_rebuilds() {
    struct State {
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(200.0, 200.0)
            .child(
                el().key("halo")
                    .size(80.0, 40.0)
                    .conic_gradient([0.5, 0.5], 0.25, halo_stops())
                    .looping(LoopSpec::conic_angle(2.0)),
            )
            .child(
                el().key("ants")
                    .size(80.0, 40.0)
                    .border(2.0, WHITE)
                    .border_dash(8.0, 4.0)
                    .border_dash_phase(1.0)
                    .looping(LoopSpec::dash_phase(0.8)),
            )
    }

    let mut rt = Runtime::new(State { views: Cell::new(0) }, view, (200.0, 200.0), Env::new(true, 1.0));
    assert!(rt.frame(0.0), "active loops request subsequent frames");
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.stats.commits, 1);

    let initial_rect = rect_of(&rt, "halo");
    assert!((conic_angle_of(&rt) - 0.25).abs() < 1e-5);
    assert!((dash_phase_of(&rt) - 1.0).abs() < 1e-5);

    // Advance 0.5 s: conic moves +1/4 turn (+FRAC_PI_2); dash moves 0.5/0.8 = 0.625 cycles = 7.5 pt.
    assert!(rt.frame(0.5));
    assert_eq!(rt.state.views.get(), 1, "advancing loop frames must not rerun view()");
    assert_eq!(rt.stats.commits, 1, "advancing loop frames must not commit");
    assert!((conic_angle_of(&rt) - (0.25 + FRAC_PI_2)).abs() < 1e-4);
    assert!((dash_phase_of(&rt) - (1.0 + 7.5)).abs() < 1e-4);
    assert_eq!(rect_of(&rt, "halo"), initial_rect, "conic loop must not move element bounds");
    assert_eq!(rt.presented_pose("halo").unwrap().rotation(), 0.0, "conic loop must not rotate element");

    // Advance another 0.5 s (t = 1.0 s): conic at 0.25 + PI; dash at 1.0 + 0.25 * 12 = 4.0 pt.
    assert!(rt.frame(0.5));
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.stats.commits, 1);
    assert!((conic_angle_of(&rt) - (0.25 + PI)).abs() < 1e-4);
    assert!((dash_phase_of(&rt) - 4.0).abs() < 1e-4);
}

#[test]
fn conic_angle_and_dash_phase_loops_support_finite_times_and_fps_pacing() {
    struct State {
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(200.0, 200.0)
            .child(
                el().key("halo")
                    .size(60.0, 60.0)
                    .conic_gradient([0.5, 0.5], 0.5, halo_stops())
                    .looping(LoopSpec::conic_angle(1.0).fps(24.0))
                    .loop_times(2),
            )
            .child(
                el().key("ants")
                    .size(60.0, 60.0)
                    .border(2.0, WHITE)
                    .border_dash(6.0, 4.0)
                    .border_dash_phase(2.0)
                    .looping(LoopSpec::dash_phase(0.5).fps(24.0))
                    .loop_times(2),
            )
    }

    let mut rt = Runtime::new(State { views: Cell::new(0) }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    let wake = rt.wake_deadline().expect("paced conic/dash loops must arm a timer wake");
    assert!(((wake - rt.clock) - (1.0 / 24.0)).abs() < 1e-4);

    // At t = 0.25 s: both loops mid-run with zero view rebuilds.
    rt.frame(0.25);
    assert_eq!(rt.state.views.get(), 1);
    assert!((conic_angle_of(&rt) - (0.5 + FRAC_PI_2)).abs() < 1e-4);
    assert!((dash_phase_of(&rt) - (2.0 + 5.0)).abs() < 1e-4);

    // At t = 2.0 s: both finite loops completed and rest at authored angle/phase with no wake.
    rt.frame(1.75);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.stats.commits, 1);
    assert!(!rt.animating, "completed finite loops must stop animating");
    assert_eq!(rt.wake_deadline(), None, "completed finite paced loops must clear wake deadline");
    assert!((conic_angle_of(&rt) - 0.5).abs() < 1e-5, "conic rests at authored from_angle");
    assert!((dash_phase_of(&rt) - 2.0).abs() < 1e-5, "dash rests at authored border_dash_phase");
}

#[test]
fn conic_angle_and_dash_phase_loops_respect_reduced_motion_and_essential() {
    struct State {
        essential: bool,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(200.0, 200.0)
            .child(
                el().key("halo")
                    .size(60.0, 60.0)
                    .conic_gradient([0.5, 0.5], 0.4, halo_stops())
                    .looping(LoopSpec::conic_angle(1.0).essential(s.essential)),
            )
            .child(
                el().key("ants")
                    .size(60.0, 60.0)
                    .border(2.0, WHITE)
                    .border_dash(8.0, 4.0)
                    .border_dash_phase(1.5)
                    .looping(LoopSpec::dash_phase(1.0).essential(s.essential)),
            )
    }

    let mut rt = Runtime::new(
        State { essential: false, views: Cell::new(0) },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(true);
    assert!(!rt.frame(0.0), "held conic/dash loops must not animate under reduced motion");
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);
    assert!(!rt.frame(0.25));
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert!((conic_angle_of(&rt) - 0.4).abs() < 1e-5, "reduced motion holds conic rest angle");
    assert!((dash_phase_of(&rt) - 1.5).abs() < 1e-5, "reduced motion holds dash rest phase");

    // Marking both loops essential keeps them advancing under reduced motion with zero rebuilds.
    rt.state.essential = true;
    rt.invalidate();
    assert!(rt.frame(0.0));
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);
    let angle_before = conic_angle_of(&rt);
    let phase_before = dash_phase_of(&rt);
    assert!(rt.frame(0.25));
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert!(((conic_angle_of(&rt) - angle_before).rem_euclid(TAU) - FRAC_PI_2).abs() < 1e-4);
    assert!(((dash_phase_of(&rt) - phase_before) - 3.0).abs() < 1e-4);
}

#[test]
fn live_conic_angle_and_live_dash_phase_update_immediately_without_view_rebuilds() {
    struct State {
        angle: Live<f32>,
        phase: Live<f32>,
        bound: bool,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let mut halo = el()
            .key("halo")
            .size(60.0, 60.0)
            .conic_gradient([0.5, 0.5], 0.3, halo_stops());
        let mut ants = el()
            .key("ants")
            .size(60.0, 60.0)
            .border(2.0, WHITE)
            .border_dash(8.0, 4.0)
            .border_dash_phase(1.0);
        if s.bound {
            halo = halo.live_conic_angle(&s.angle);
            ants = ants.live_dash_phase(&s.phase);
        }
        col().size(200.0, 200.0).child(halo).child(ants)
    }

    let state = State {
        angle: Live::new(0.75),
        phase: Live::new(3.5),
        bound: true,
        views: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert!((conic_angle_of(&rt) - 0.75).abs() < 1e-5, "initial live_conic_angle overrides from_angle");
    assert!((dash_phase_of(&rt) - 3.5).abs() < 1e-5, "initial live_dash_phase overrides border_dash_phase");

    // Paint-only bindings must never declare geometric live_intent or MotionElement::LIVE.
    let mut motion_els = Vec::new();
    rt.motion_elements(&mut motion_els);
    for key in ["halo", "ants"] {
        let info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
        assert_eq!(info.live_intent, 0, "{key} must not declare geometric live_intent");
        let motion = motion_els
            .iter()
            .find(|m| rt.element_path(m.id).and_then(|p| p.1) == Some(key))
            .unwrap();
        assert!(!motion.is(MotionElement::LIVE), "{key} must not set MotionElement::LIVE");
    }

    // Direct Live::set updates paint immediately with 0 view() rebuilds and 0 commits.
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);
    rt.state.angle.set(TAU + 1.25);
    rt.state.phase.set(9.0);
    assert!(rt.live_pending());
    assert!(!rt.frame(1.0 / 120.0), "unsmoothed Live::set lands in one frame");
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert!((conic_angle_of(&rt) - 1.25).abs() < 1e-4);
    assert!((dash_phase_of(&rt) - 9.0).abs() < 1e-4);

    // Non-finite values never propagate NaN/inf or trigger view rebuilds: `Live<f32>::set(NaN)`
    // rejects and preserves the last valid angle, while `+inf` clamps to finite `f32::MAX`.
    assert!(!rt.state.angle.set(f32::NAN));
    assert!(rt.state.phase.set(f32::INFINITY));
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert!((conic_angle_of(&rt) - 1.25).abs() < 1e-4);
    assert_eq!(dash_phase_of(&rt), f32::MAX);

    // Unrelated rebuild keeps the last latched live values.
    rt.state.angle.set(2.1);
    rt.state.phase.set(5.25);
    rt.frame(1.0 / 120.0);
    rt.invalidate();
    rt.frame(0.0);
    assert!((conic_angle_of(&rt) - 2.1).abs() < 1e-4);
    assert!((dash_phase_of(&rt) - 5.25).abs() < 1e-4);

    // Removing the bindings immediately restores authored from_angle and border_dash_phase.
    rt.state.bound = false;
    rt.invalidate();
    rt.frame(0.0);
    assert!((conic_angle_of(&rt) - 0.3).abs() < 1e-5);
    assert!((dash_phase_of(&rt) - 1.0).abs() < 1e-5);
}

#[test]
fn live_conic_angle_and_live_dash_phase_support_smooth_reduced_motion_and_tween() {
    struct State {
        angle: Live<f32>,
        phase: Live<f32>,
        angle_tween: Tween<f32>,
        phase_tween: Tween<f32>,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(200.0, 200.0)
            .child(
                el().key("smooth-halo")
                    .size(40.0, 40.0)
                    .conic_gradient([0.5, 0.5], 0.0, halo_stops())
                    .live_conic_angle(s.angle.smooth(Spring::new(0.25, 0.0))),
            )
            .child(
                el().key("smooth-ants")
                    .size(40.0, 40.0)
                    .border(2.0, WHITE)
                    .border_dash(8.0, 4.0)
                    .live_dash_phase(s.phase.smooth(Spring::new(0.25, 0.0))),
            )
            .child(
                el().key("tween-halo")
                    .size(40.0, 40.0)
                    .conic_gradient([0.5, 0.5], 0.0, halo_stops())
                    .live_conic_angle(&s.angle_tween),
            )
            .child(
                el().key("tween-ants")
                    .size(40.0, 40.0)
                    .border(2.0, WHITE)
                    .border_dash(8.0, 4.0)
                    .live_dash_phase(&s.phase_tween),
            )
    }

    let state = State {
        angle: Live::new(0.0),
        phase: Live::new(0.0),
        angle_tween: Tween::linear(0.0, PI, Duration::from_secs(1)),
        phase_tween: Tween::linear(0.0, 12.0, Duration::from_secs(1)),
        views: Cell::new(0),
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);

    let conic_angles = |rt: &Runtime<State>| -> Vec<f32> {
        let mut out = Vec::new();
        let mut last_rect = None;
        for i in &rt.instances {
            if i.kind() == Some(crate::render::Kind::Radial) && i.uv[2] < 0.0 && last_rect != Some(i.rect) {
                last_rect = Some(i.rect);
                out.push(i.uv[3]);
            }
        }
        out
    };
    let dash_phases = |rt: &Runtime<State>| -> Vec<f32> {
        rt.instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Dashed) && i.uv[3] == 0.0)
            .map(|i| i.uv[2])
            .collect()
    };

    rt.state.angle.set(FRAC_PI_2);
    rt.state.phase.set(10.0);
    assert!(rt.frame(0.05));
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));

    let mid_angles = conic_angles(&rt);
    let mid_phases = dash_phases(&rt);
    assert!(mid_angles[0] > 0.0 && mid_angles[0] < FRAC_PI_2, "smooth conic mid-spring: {}", mid_angles[0]);
    assert!(mid_phases[0] > 0.0 && mid_phases[0] < 10.0, "smooth dash mid-spring: {}", mid_phases[0]);
    assert!(mid_angles[1] > 0.0 && mid_angles[1] < PI, "tween conic mid-flight: {}", mid_angles[1]);
    assert!(mid_phases[1] > 0.0 && mid_phases[1] < 12.0, "tween dash mid-flight: {}", mid_phases[1]);

    // Advance until both springs and 1 s tweens settle, still with 0 view rebuilds.
    for _ in 0..180 {
        rt.frame(1.0 / 120.0);
    }
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    assert!(!rt.animating);
    assert!(!rt.live_pending());
    let done_angles = conic_angles(&rt);
    let done_phases = dash_phases(&rt);
    assert!((done_angles[0] - FRAC_PI_2).abs() < 1e-3);
    assert!((done_phases[0] - 10.0).abs() < 1e-2);
    assert!((done_angles[1] - PI).abs() < 1e-3);
    assert!((done_phases[1] - 12.0).abs() < 1e-2);

    // Under reduced motion, smoothed conic angle and dash phase land immediately.
    rt.set_system_reduced_motion(true);
    rt.frame(0.0);
    let (views_rm, commits_rm) = (rt.state.views.get(), rt.stats.commits);
    rt.state.angle.set(0.0);
    rt.state.phase.set(0.0);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views_rm, commits_rm));
    assert!(conic_angles(&rt)[0].abs() < 1e-3, "reduced motion lands smoothed conic angle immediately");
    assert!(dash_phases(&rt)[0].abs() < 1e-3, "reduced motion lands smoothed dash phase immediately");
}

#[test]
fn cached_layer_invalidates_when_live_conic_angle_or_dash_phase_changes() {
    use crate::runtime::paint::cache_layer::RasterPhase;

    struct State {
        angle: Live<f32>,
        phase: Live<f32>,
        views: Cell<u32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col().size(200.0, 200.0).child(
            col()
                .key("cached")
                .size(120.0, 120.0)
                .cache()
                .child(
                    el().key("halo")
                        .size(60.0, 60.0)
                        .conic_gradient([0.5, 0.5], 0.0, halo_stops())
                        .live_conic_angle(&s.angle),
                )
                .child(
                    el().key("ants")
                        .size(60.0, 60.0)
                        .border(2.0, WHITE)
                        .border_dash(8.0, 4.0)
                        .live_dash_phase(&s.phase),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { angle: Live::new(0.5), phase: Live::new(2.0), views: Cell::new(0) },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (views, commits) = (rt.state.views.get(), rt.stats.commits);

    let cache_id = rt
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("cached"))
        .expect("missing cached node")
        .id;
    let cache_state = |rt: &Runtime<State>| -> (u64, u64, [u32; 4]) {
        let entry = rt.paint.node_caches.or_init().get(&cache_id).expect("cached layer entry");
        let paint_hash = match entry.phase {
            RasterPhase::Raster { paint_hash } => paint_hash,
            RasterPhase::Live => panic!("expected RasterPhase::Raster, found Live"),
        };
        let marker_uv = rt
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
            .expect("cached layer marker")
            .uv
            .map(f32::to_bits);
        (entry.signature, paint_hash, marker_uv)
    };

    let (sig0, hash0, marker0) = cache_state(&rt);
    assert!((conic_angle_of(&rt) - 0.5).abs() < 1e-5);
    assert!((dash_phase_of(&rt) - 2.0).abs() < 1e-5);

    // Mark frame 0's raster resident, then mutate live_conic_angle via Live::set.
    rt.text.atlas.resident_caches.insert(cache_id.0, sig0);
    rt.state.angle.set(1.75);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    let (sig1, hash1, marker1) = cache_state(&rt);
    assert_ne!(sig1, sig0, ".cache() signature must change when live_conic_angle updates");
    assert_ne!(hash1, hash0, ".cache() paint_hash must change when live_conic_angle updates");
    assert_ne!(marker1, marker0, ".cache() marker signature must update on live_conic_angle");
    assert!((conic_angle_of(&rt) - 1.75).abs() < 1e-4);

    // Mark the updated raster resident, then mutate live_dash_phase via Live::set.
    rt.text.atlas.resident_caches.insert(cache_id.0, sig1);
    rt.state.phase.set(7.5);
    rt.frame(1.0 / 120.0);
    assert_eq!((rt.state.views.get(), rt.stats.commits), (views, commits));
    let (sig2, hash2, marker2) = cache_state(&rt);
    assert_ne!(sig2, sig1, ".cache() signature must change when live_dash_phase updates");
    assert_ne!(hash2, hash1, ".cache() paint_hash must change when live_dash_phase updates");
    assert_ne!(marker2, marker1, ".cache() marker signature must update on live_dash_phase");
    assert!((dash_phase_of(&rt) - 7.5).abs() < 1e-4);
}