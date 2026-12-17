//! Regression tests for `#5089`: idle mounted `El::retained_layer` subtrees must not globally
//! disable `loop_step`, `try_splice_dirty_versioned_shapes`, or macOS Core Animation `DotCycle`
//! offload for unrelated elements, while actively animating/dirty/manual retained layers must
//! immediately disable incompatible fast paths and re-composite with zero stale frames.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use rune_motion::{Spring, Vec2};

use super::{PropertyUpdate, RetainedLayerId, RetainedLayerSpec};
use crate::render::KIND_RECT;
use crate::{Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, Runtime, el};

const BG: Color = Color { r: 0.05, g: 0.06, b: 0.09, a: 1.0 };
const RED: Color = Color { r: 0.85, g: 0.22, b: 0.25, a: 1.0 };
const BLUE: Color = Color { r: 0.20, g: 0.48, b: 0.92, a: 1.0 };
const GREEN: Color = Color { r: 0.18, g: 0.72, b: 0.42, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

const TEST_STOPS: &[(f32, f32)] = &[
    (0.0, 0.2),
    (0.5, 1.0),
    (1.0, 0.2),
];

const TEST_DOTS: &[DotCycleDot] = &[
    DotCycleDot {
        x: 2.0,
        y: 2.0,
        size: 3.0,
        radius: 0.5,
        still: 0.5,
        cycle: Some(Cycle {
            period: 1.2,
            phase: 0.0,
            stops: TEST_STOPS,
            still: 0.5,
            fps: 30.0,
        }),
    },
    DotCycleDot {
        x: 9.0,
        y: 9.0,
        size: 3.0,
        radius: 0.5,
        still: 0.6,
        cycle: Some(Cycle {
            period: 1.2,
            phase: 0.5,
            stops: TEST_STOPS,
            still: 0.6,
            fps: 30.0,
        }),
    },
];

fn cycle_dot(period: f32) -> El {
    el().size(8.0, 8.0)
        .fill(WHITE)
        .a11y_hidden()
        .cycle(Cycle {
            period,
            phase: 0.0,
            stops: TEST_STOPS,
            still: 0.5,
            fps: Cycle::DISPLAY_RATE,
        })
}

fn dot_cycle_spinner(color: Color) -> El {
    el().size(16.0, 16.0)
        .pixel_snap(false)
        .dot_cycle(DotCycle {
            view: 16.0,
            color,
            fps: 30.0,
            dots: TEST_DOTS,
            essential: false,
        })
}

#[test]
fn idle_retained_layer_allows_loop_step_before_and_after_and_preserves_state_on_wake() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(cycle_dot(1.0).key("before").absolute(12.0, 12.0))
            .child(
                el().key("ret")
                    .absolute(10.0, 60.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(501))
                            .with_translation(Vec2::new(100.0, 0.0)),
                    ),
            )
            .child(cycle_dot(0.8).key("after").absolute(12.0, 140.0))
    }

    // 1. Virtual-clock bit-exact parity (`loop_step_checked`) across multiple ticks with an idle
    //    retained layer sitting between two unrelated cycling spinners.
    let mut checked = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
    assert!(checked.frame(0.0));
    assert!(checked.core().has_active_retained_layers());
    assert!(!checked.core().has_busy_retained_layers());

    let dt = 1.0 / 20.0;
    for step in 1..=6 {
        let err = checked
            .core_mut()
            .loop_step_checked(dt)
            .expect_err("checked mode defers to ordinary frame");
        assert_eq!(err, "checked against an ordinary frame", "step {step}");
        checked.frame(dt);
        let (differ, worst) = checked
            .core_mut()
            .loop_checked()
            .expect("loop_checked result");
        assert_eq!(
            differ, 0,
            "step {step}: loop_step alongside idle retained layer must match ordinary paint (worst={worst})"
        );
    }

    // 2. Real `loop_step` mutates both spinners and mirrors them into `base_instances`, so waking
    //    the retained layer immediately disables `loop_step` and re-composites with zero stale frames.
    let mut live = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
    live.wall_start = Some(crate::time::now());
    assert!(live.frame(0.0));
    assert!(live.core().has_active_retained_layers());
    assert!(!live.core().has_busy_retained_layers());

    live.wall_start = Some(crate::time::now() - Duration::from_secs_f64(0.25));
    let patched = live
        .core_mut()
        .loop_step(dt)
        .expect("idle retained layer must not block loop_step");
    assert_eq!(patched.len(), 2, "both before and after spinners must patch");

    let spinner_alpha_at = |rt: &Runtime<()>, y: f32| -> f32 {
        rt.instances
            .iter()
            .find(|q| (q.rect[0] - 12.0).abs() < 1e-2 && (q.rect[1] - y).abs() < 1e-2)
            .map(|q| q.params[3])
            .expect("spinner instance present")
    };
    let before_alpha = spinner_alpha_at(&live, 12.0);
    let after_alpha = spinner_alpha_at(&live, 140.0);
    assert!(
        (before_alpha - 0.2).abs() > 0.1,
        "loop_step must advance spinner alpha beyond t=0 pose (got {before_alpha})"
    );

    // Wake the retained layer with a spring: immediately marks bridge busy, blocks loop_step,
    // and recomposites from the synced base stream without reverting spinner alphas.
    let _ = live.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(501),
        target: Vec2::new(180.0, 0.0),
        spring: Some(Spring::new(0.2, 0.0)),
    });
    assert!(live.core().has_busy_retained_layers());
    assert_eq!(live.core_mut().loop_step(dt), Err("retained present"));
    assert!(
        (spinner_alpha_at(&live, 12.0) - before_alpha).abs() < 1e-5,
        "before-spinner must keep loop_step pose on presenter wake"
    );
    assert!(
        (spinner_alpha_at(&live, 140.0) - after_alpha).abs() < 1e-5,
        "after-spinner must keep loop_step pose on presenter wake"
    );
}

#[test]
fn loop_inside_retained_layer_refuses_loop_step_and_updates_via_ordinary_frame() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("ret")
                    .absolute(10.0, 10.0)
                    .size(80.0, 60.0)
                    .fill(RED)
                    .child(cycle_dot(1.0).key("inner").absolute(12.0, 12.0))
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(502))
                            .with_translation(Vec2::new(50.0, 0.0)),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    assert!(rt.frame(0.0));
    assert!(!rt.core().has_busy_retained_layers());

    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(0.25));
    assert_eq!(
        rt.core_mut().loop_step(1.0 / 20.0),
        Err("retained present"),
        "loop inside retained layer must never patch drained instances directly"
    );
}

#[test]
fn idle_retained_layer_allows_shape_patch_splice_and_wake_keeps_spliced_instances() {
    let rev_before = Rc::new(Cell::new(1u64));
    let rev_after = Rc::new(Cell::new(1u64));
    struct State {
        rev_before: Rc<Cell<u64>>,
        rev_after: Rc<Cell<u64>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rb = Rc::clone(&s.rev_before);
        let rb_draw = Rc::clone(&s.rev_before);
        let ra = Rc::clone(&s.rev_after);
        let ra_draw = Rc::clone(&s.rev_after);
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("shape-before")
                    .absolute(10.0, 10.0)
                    .size(40.0, 40.0)
                    .shape_with_rev(rb, move |_, _, sh| {
                        let sh = sh.rect([0.0, 0.0, 20.0, 20.0], BLUE);
                        if rb_draw.get() >= 2 {
                            sh.rect([20.0, 0.0, 20.0, 20.0], GREEN)
                        } else {
                            sh
                        }
                    }),
            )
            .child(
                el().key("ret")
                    .absolute(10.0, 70.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(503))
                            .with_translation(Vec2::new(100.0, 0.0)),
                    ),
            )
            .child(
                el().key("shape-after")
                    .absolute(10.0, 130.0)
                    .size(40.0, 40.0)
                    .shape_with_rev(ra, move |_, _, sh| {
                        let color = if ra_draw.get() >= 2 { WHITE } else { BLUE };
                        sh.rect([0.0, 0.0, 20.0, 20.0], color)
                    }),
            )
    }

    let mut rt = Runtime::new(
        State {
            rev_before: Rc::clone(&rev_before),
            rev_after: Rc::clone(&rev_after),
        },
        view,
        (320.0, 220.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(rt.core().has_active_retained_layers());
    assert!(!rt.core().has_busy_retained_layers());

    // Length-changing splice BEFORE the idle retained layer (+1 rect) plus in-place splice AFTER it.
    rev_before.set(2);
    rev_after.set(2);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        rt.core().last_repaint_spliced(),
        "idle retained layer must allow incremental shape_patch splice"
    );
    let has_ret_at = |rt: &Runtime<State>, x: f32| {
        rt.instances
            .iter()
            .any(|q| (q.rect[0] - x).abs() < 1e-2 && (q.rect[2] - 60.0).abs() < 1e-2)
    };
    let has_green_spliced = |rt: &Runtime<State>| {
        rt.instances
            .iter()
            .any(|q| (q.rect[0] - 30.0).abs() < 1e-2 && (q.rect[1] - 10.0).abs() < 1e-2)
    };
    assert!(has_ret_at(&rt, 110.0), "retained layer remains at translated x=110");
    assert!(has_green_spliced(&rt), "length-changing spliced rect must be present");

    // Wake the retained layer: re-composite must keep both the newly translated retained layer
    // and the spliced rev=2 shape without reverting to stale rev=1 base_instances.
    let _ = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(503),
        target: Vec2::new(150.0, 0.0),
        spring: None,
    });
    assert!(has_ret_at(&rt, 160.0), "woken retained layer moved to x=160");
    assert!(has_green_spliced(&rt), "woken retained layer must not revert spliced shape");

    // Start an active spring on the retained layer: busy bridge must bail out of splice.
    let _ = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(503),
        target: Vec2::new(200.0, 0.0),
        spring: Some(Spring::new(0.2, 0.0)),
    });
    assert!(rt.core().has_busy_retained_layers());
    rev_after.set(3);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        !rt.core().last_repaint_spliced(),
        "animating retained layer must bail out of shape_patch splice"
    );

    // Follow-up normal frame with PaintKeep stays completely consistent.
    let _ = rt.frame(1.0 / 60.0);
    assert!(has_green_spliced(&rt));
}

#[test]
fn dirty_versioned_shape_inside_retained_layer_bails_out_of_splice() {
    let rev = Rc::new(Cell::new(1u64));
    struct State {
        rev: Rc<Cell<u64>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let r = Rc::clone(&s.rev);
        let r_draw = Rc::clone(&s.rev);
        el().w_full().h_full().fill(BG).child(
            el().key("ret")
                .absolute(10.0, 10.0)
                .size(80.0, 60.0)
                .fill(RED)
                .child(
                    el().key("inner-shape")
                        .absolute(10.0, 10.0)
                        .size(40.0, 20.0)
                        .shape_with_rev(r, move |_, _, sh| {
                            let sh = sh.rect([0.0, 0.0, 20.0, 20.0], BLUE);
                            if r_draw.get() >= 2 {
                                sh.rect([20.0, 0.0, 20.0, 20.0], GREEN)
                            } else {
                                sh
                            }
                        }),
                )
                .retained_layer(
                    RetainedLayerSpec::new(RetainedLayerId(504))
                        .with_translation(Vec2::new(100.0, 0.0)),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { rev: Rc::clone(&rev) },
        view,
        (300.0, 180.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    assert!(!rt.core().has_busy_retained_layers());

    rev.set(2);
    assert!(rt.core_mut().repaint_dirty_versioned_shapes());
    assert!(
        !rt.core().last_repaint_spliced(),
        "dirty shape inside retained layer must rebuild instead of splicing"
    );
    // Translated inner rev=2 second rect sits at x = 10 + 10 + 20 + 100 = 140.
    assert!(
        rt.instances
            .iter()
            .any(|q| (q.rect[0] - 140.0).abs() < 1e-2 && (q.rect[2] - 20.0).abs() < 1e-2)
    );
}

#[test]
fn idle_retained_layer_allows_dot_cycle_ca_offload_and_respects_overlap_inside_and_wake() {
    // 1. Unrelated DotCycles painted both before and after an idle retained layer offload to CA.
    fn unrelated_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(dot_cycle_spinner(WHITE).key("dc-before").absolute(12.0, 12.0))
            .child(
                el().key("ret")
                    .absolute(10.0, 60.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(505))
                            .with_translation(Vec2::new(120.0, 0.0)),
                    ),
            )
            .child(dot_cycle_spinner(WHITE).key("dc-after").absolute(12.0, 140.0))
    }

    let mut rt = Runtime::new((), unrelated_view, (320.0, 220.0), Env::new(true, 1.0));
    rt.core_mut().paint.set_native_dot_cycles(true);
    let _ = rt.frame(0.0);
    assert!(rt.core().has_active_retained_layers());
    assert!(!rt.core().has_busy_retained_layers());
    assert_eq!(
        rt.core().paint.host_dot_cycles().len(),
        2,
        "both unobstructed DotCycles alongside idle retained layer must offload to CA"
    );

    // Waking the retained layer with a spring immediately clears CA offload back to GPU dots.
    let _ = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(505),
        target: Vec2::new(10.0, 0.0),
        spring: Some(Spring::new(0.2, 0.0)),
    });
    assert!(rt.core().has_busy_retained_layers());
    assert!(
        rt.core().paint.host_dot_cycles().is_empty(),
        "waking retained layer must disable CA DotCycle offload so moving layer never bleeds behind CALayer"
    );

    // 2. DotCycle painted INSIDE an idle retained layer must NOT offload to CA.
    fn inside_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full().h_full().fill(BG).child(
            el().key("ret")
                .absolute(10.0, 10.0)
                .size(60.0, 60.0)
                .fill(RED)
                .child(dot_cycle_spinner(WHITE).key("dc-inside").absolute(8.0, 8.0))
                .retained_layer(RetainedLayerSpec::new(RetainedLayerId(506))),
        )
    }
    let mut rt_in = Runtime::new((), inside_view, (200.0, 160.0), Env::new(true, 1.0));
    rt_in.core_mut().paint.set_native_dot_cycles(true);
    let _ = rt_in.frame(0.0);
    assert!(
        rt_in.core().paint.host_dot_cycles().is_empty(),
        "DotCycle inside retained layer must stay on GPU inside captured slice"
    );

    // 3. Higher-z idle retained layer overlapping an earlier DotCycle forces GPU fallback behind it.
    fn overlapped_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(dot_cycle_spinner(WHITE).key("dc-under").absolute(110.0, 20.0))
            .child(
                el().key("ret-cover")
                    .absolute(10.0, 10.0)
                    .size(60.0, 40.0)
                    .fill(RED)
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(507))
                            .with_translation(Vec2::new(90.0, 0.0)),
                    ),
            )
    }
    let mut rt_ov = Runtime::new((), overlapped_view, (240.0, 160.0), Env::new(true, 1.0));
    rt_ov.core_mut().paint.set_native_dot_cycles(true);
    let _ = rt_ov.frame(0.0);
    assert!(
        rt_ov.core().paint.host_dot_cycles().is_empty(),
        "higher-z idle retained layer overlapping DotCycle must trigger GPU fallback"
    );
    let gpu_dots = rt_ov
        .instances
        .iter()
        .filter(|q| q.params[1] == KIND_RECT && (q.rect[2] - 3.0).abs() < 1e-2)
        .count();
    assert_eq!(gpu_dots, TEST_DOTS.len(), "fallback GPU dots must be emitted");
}

#[test]
fn manual_active_bridge_blocks_loop_step_and_dot_cycle_ca_offload() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(cycle_dot(1.0).key("spin").absolute(10.0, 10.0))
            .child(dot_cycle_spinner(WHITE).key("dc").absolute(40.0, 10.0))
    }

    let mut rt = Runtime::new((), view, (200.0, 120.0), Env::new(true, 1.0));
    rt.wall_start = Some(crate::time::now());
    rt.core_mut().paint.set_native_dot_cycles(true);
    let _ = rt.frame(0.0);
    assert_eq!(rt.core().paint.host_dot_cycles().len(), 1);

    // Imperative patch without any El::retained_layer flips manual_active = true.
    let _ = rt.present_send_property(PropertyUpdate::SetTranslation {
        id: RetainedLayerId(999),
        target: Vec2::new(10.0, 0.0),
        spring: None,
    });
    assert!(rt.core().has_busy_retained_layers());
    rt.wall_start = Some(crate::time::now() - Duration::from_secs_f64(0.25));
    assert_eq!(rt.core_mut().loop_step(1.0 / 20.0), Err("retained present"));

    let _ = rt.frame(1.0 / 60.0);
    assert!(
        rt.core().paint.host_dot_cycles().is_empty(),
        "manual_active bridge must disable CA DotCycle offload"
    );
}