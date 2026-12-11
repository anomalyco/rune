use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use super::{
    CpuFrameGateInput, CpuLoopStepGuard, decide_cpu_frame_path, settle_cache_counts,
    try_cpu_loop_step,
};
use crate::frame::clock::FrameClock;
use crate::frame::stage::{FrameStage, StageBoundary, StageGuard, new_host_observability};
use crate::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};
use crate::window::surface::{FrameDecision, TouchKind};
use crate::{App, AppSpec, Color, Cx, Cycle, El, Env, Runtime, Tx, col, el};

const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];

#[derive(Default)]
struct SpinnerState {
    polls: u32,
    views: Cell<u32>,
}

fn spinner_view(s: &SpinnerState, _: &mut Cx<SpinnerState>) -> El {
    s.views.set(s.views.get() + 1);
    col()
        .key("root")
        .size(256.0, 128.0)
        .fill(Color {
            r: 0.1,
            g: 0.1,
            b: 0.12,
            a: 1.0,
        })
        .child(
            el().key("dot")
                .size(16.0, 16.0)
                .fill(Color::WHITE)
                .a11y_hidden()
                .cycle(Cycle {
                    period: 1.0,
                    phase: 0.0,
                    stops: SPINNER_STOPS,
                    still: 0.5,
                    fps: Cycle::DISPLAY_RATE,
                }),
        )
}

fn counting_poll(s: &mut SpinnerState, _: f64, _: &mut Tx) -> bool {
    s.polls += 1;
    false
}

fn clean_cpu_gate() -> CpuFrameGateInput {
    CpuFrameGateInput {
        touch: TouchKind::Untouched,
        first_frame_ready: true,
        ..CpuFrameGateInput::default()
    }
}

fn paint_rt_cpu(
    painter: &mut CpuPainter,
    rt: &Runtime<SpinnerState>,
    buf: &mut [u8],
    size: (u32, u32),
) -> crate::render::cpu_boot::Painted {
    let core = rt.core();
    let scene = Scene::new(
        &core.instances,
        &core.text.atlas,
        &core.images,
        size,
        core.clear_color(),
    )
    .srgb_blend(core.srgb_blend());
    painter
        .paint(&scene, &mut Target::new(buf, size.0, size.1))
        .expect("CPU paint must succeed")
}

#[test]
fn decide_cpu_frame_path_selects_loop_only_when_clean_and_fails_closed_on_every_blocker() {
    let clean = clean_cpu_gate();
    assert_eq!(
        decide_cpu_frame_path(clean),
        FrameDecision::LoopOnly,
        "untouched visible post-first-frame CPU window must select LoopOnly",
    );
    assert_eq!(
        decide_cpu_frame_path(CpuFrameGateInput {
            has_active_retained: true,
            has_busy_retained: false,
            ..clean
        }),
        FrameDecision::LoopOnly,
        "idle settled retained layer still admits LoopOnly on untouched CPU frames",
    );
    assert_eq!(
        decide_cpu_frame_path(CpuFrameGateInput {
            touch: TouchKind::WheelOnly,
            has_active_retained: true,
            has_busy_retained: true,
            ..clean
        }),
        FrameDecision::Full,
        "PoseOnly must remain disabled on CPU so CpuPainter never paints un-spliced instances",
    );

    let blockers = [
        (
            "first_frame_not_ready",
            CpuFrameGateInput {
                first_frame_ready: false,
                ..clean
            },
        ),
        (
            "full_repaint_needed",
            CpuFrameGateInput {
                full_repaint_needed: true,
                ..clean
            },
        ),
        (
            "touch_other",
            CpuFrameGateInput {
                touch: TouchKind::Other,
                ..clean
            },
        ),
        (
            "touch_wheel_only",
            CpuFrameGateInput {
                touch: TouchKind::WheelOnly,
                ..clean
            },
        ),
        (
            "app_wake_pending",
            CpuFrameGateInput {
                app_wake_pending: true,
                ..clean
            },
        ),
        (
            "hidden",
            CpuFrameGateInput {
                hidden: true,
                ..clean
            },
        ),
        (
            "live_resize",
            CpuFrameGateInput {
                live_resize: true,
                ..clean
            },
        ),
        (
            "tracing",
            CpuFrameGateInput {
                tracing: true,
                ..clean
            },
        ),
        (
            "virtual_clock",
            CpuFrameGateInput {
                virtual_clock: true,
                ..clean
            },
        ),
        (
            "window_frame_pending",
            CpuFrameGateInput {
                window_frame_pending: true,
                ..clean
            },
        ),
        (
            "frame_moving",
            CpuFrameGateInput {
                frame_moving: true,
                ..clean
            },
        ),
        (
            "compositor_animating",
            CpuFrameGateInput {
                compositor_animating: true,
                ..clean
            },
        ),
        (
            "native_blocking",
            CpuFrameGateInput {
                native_blocking: true,
                ..clean
            },
        ),
        (
            "has_busy_retained",
            CpuFrameGateInput {
                has_active_retained: true,
                has_busy_retained: true,
                ..clean
            },
        ),
    ];
    for (name, input) in blockers {
        assert_eq!(
            decide_cpu_frame_path(input),
            FrameDecision::Full,
            "{name} must fail closed to FrameDecision::Full on CPU",
        );
    }
}

#[test]
fn try_cpu_loop_step_skips_rebuild_and_matches_full_cpu_paint_and_handover_instances_bit_for_bit() {
    let size = (256u32, 128u32);
    let t0 = crate::time::now();
    let dt_dur = Duration::from_millis(16);
    let dt = dt_dur.as_secs_f64();

    let mut fast = Runtime::new(
        SpinnerState::default(),
        spinner_view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    fast.poll = Some(counting_poll);
    fast.wall_start = Some(t0);
    fast.frame.set_test_clock(crate::ManualClock::new(60.0));
    attach_text(&mut fast.core_mut().text.atlas);

    let mut reference = Runtime::new(
        SpinnerState::default(),
        spinner_view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    reference.poll = Some(counting_poll);
    reference.wall_start = Some(t0);
    reference
        .frame
        .set_test_clock(crate::ManualClock::new(60.0));
    attach_text(&mut reference.core_mut().text.atlas);

    // Frame 1: full build and initial CPU paint on both runtimes.
    assert!(fast.frame(0.0), "spinner must animate on frame 1");
    assert!(reference.frame(0.0), "reference spinner must animate");

    let mut fast_painter = CpuPainter::new(1);
    assert!(!fast_painter.has_retained_size(size));
    let mut ref_painter = CpuPainter::new(1);
    let mut fast_buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let mut ref_buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let _ = paint_rt_cpu(&mut fast_painter, &fast, &mut fast_buf, size);
    assert!(fast_painter.has_retained_size(size));
    assert!(!fast_painter.has_retained_size((size.0 + 16, size.1)));
    let _ = paint_rt_cpu(&mut ref_painter, &reference, &mut ref_buf, size);
    assert_eq!(fast_buf, ref_buf, "frame 1 pixels must match");

    let mut clock = FrameClock::new(t0);
    let polls0 = fast.state.polls;
    let views0 = fast.state.views.get();
    let commits0 = fast.stats.commits;
    let paints0 = fast.core().paint_count();

    // Frame 2: advance deterministic test clock and step fast path via try_cpu_loop_step.
    fast.frame
        .test_clock_mut()
        .expect("fast test clock")
        .seek(dt);
    reference
        .frame
        .test_clock_mut()
        .expect("ref test clock")
        .seek(dt);
    let t1 = t0 + dt_dur;
    let stepped = try_cpu_loop_step(
        FrameDecision::LoopOnly,
        CpuLoopStepGuard::default(),
        &mut clock,
        fast.core_mut(),
        t1,
    )
    .expect("clean CPU LoopOnly frame must take loop_step");
    assert!(stepped.0, "continuous spinner remains animating");
    assert!((stepped.1 - dt).abs() < 1e-9);
    assert_eq!(clock.last(), t1, "clock must advance on LoopOnly success");

    assert_eq!(fast.state.polls, polls0, "LoopOnly must skip poll()");
    assert_eq!(fast.state.views.get(), views0, "LoopOnly must skip view()");
    assert_eq!(fast.stats.commits, commits0, "LoopOnly must skip commit()");
    assert_eq!(
        fast.core().paint_count(),
        paints0,
        "LoopOnly must skip build()",
    );

    // Reference full frame at the exact same timestamp.
    assert!(reference.frame(dt));
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&fast.core().instances),
        bytemuck::cast_slice::<_, u8>(&reference.core().instances),
        "LoopOnly instances must match full build() bit-for-bit for CPU paint and GPU handover",
    );

    // CpuPainter localized patch fast path repaints only the spinner's tiles and matches a fresh
    // independent full-frame reference painter bit-for-bit.
    let fast_painted = paint_rt_cpu(&mut fast_painter, &fast, &mut fast_buf, size);
    let mut fresh_ref_painter = CpuPainter::new(1);
    let mut fresh_ref_buf = vec![0u8; (size.0 * size.1 * 4) as usize];
    let ref_painted = paint_rt_cpu(&mut fresh_ref_painter, &reference, &mut fresh_ref_buf, size);
    assert_eq!(
        ref_painted.dirty_tiles, ref_painted.tiles,
        "fresh reference painter must execute an uncached full-frame paint",
    );
    assert_eq!(
        fast_buf, fresh_ref_buf,
        "CpuPainter output after LoopOnly must match an independent full-frame paint bit-for-bit",
    );
    assert!(
        fast_painted.dirty_tiles > 0 && fast_painted.dirty_tiles < fast_painted.tiles,
        "CpuPainter localized patch must repaint only the spinner tiles ({} / {})",
        fast_painted.dirty_tiles,
        fast_painted.tiles,
    );
}

#[test]
fn try_cpu_loop_step_fails_closed_without_advancing_clock_on_guards_or_pending_work() {
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(16);
    let mut rt = Runtime::new(
        SpinnerState::default(),
        spinner_view,
        (256.0, 128.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(t0);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    assert!(rt.frame(0.0));
    rt.frame.test_clock_mut().expect("test clock").seek(0.016);

    let cases = [
        (
            "decision_full",
            FrameDecision::Full,
            CpuLoopStepGuard::default(),
        ),
        (
            "hidden",
            FrameDecision::LoopOnly,
            CpuLoopStepGuard {
                hidden: true,
                ..CpuLoopStepGuard::default()
            },
        ),
        (
            "resizing",
            FrameDecision::LoopOnly,
            CpuLoopStepGuard {
                resizing: true,
                ..CpuLoopStepGuard::default()
            },
        ),
        (
            "virtual_clock",
            FrameDecision::LoopOnly,
            CpuLoopStepGuard {
                virtual_clock: true,
                ..CpuLoopStepGuard::default()
            },
        ),
        (
            "app_wake_pending",
            FrameDecision::LoopOnly,
            CpuLoopStepGuard {
                app_wake_pending: true,
                ..CpuLoopStepGuard::default()
            },
        ),
    ];
    for (name, decision, guard) in cases {
        let mut clock = FrameClock::new(t0);
        assert_eq!(
            try_cpu_loop_step(decision, guard, &mut clock, rt.core_mut(), t1),
            None,
            "{name} must decline CPU loop_step",
        );
        assert_eq!(
            clock.last(),
            t0,
            "{name} decline must leave FrameClock untouched for full fallback",
        );
    }

    // Pending app wake/commit also declines loop_step without advancing the clock.
    rt.update(|_, tx| tx.wake_after(Duration::ZERO));
    let mut clock = FrameClock::new(t0);
    assert_eq!(
        try_cpu_loop_step(
            FrameDecision::LoopOnly,
            CpuLoopStepGuard::default(),
            &mut clock,
            rt.core_mut(),
            t1,
        ),
        None,
        "pending commit/wake must decline CPU loop_step",
    );
    assert_eq!(clock.last(), t0);
}

#[test]
fn try_cpu_loop_step_attributes_work_to_frame_stage_paint_inside_runtime() {
    let t0 = crate::time::now();
    let t1 = t0 + Duration::from_millis(16);
    let mut rt = Runtime::new(
        SpinnerState::default(),
        spinner_view,
        (256.0, 128.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(t0);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    assert!(rt.frame(0.0));
    rt.frame.test_clock_mut().expect("test clock").seek(0.016);

    let seen = Rc::new(RefCell::new(Vec::<(FrameStage, StageBoundary)>::new()));
    let sink = seen.clone();
    let mut app = App::new(AppSpec::new(
        "cpu-loop-stage",
        (256.0, 128.0),
        || (),
        |_, _| el(),
    ))
    .on_frame_stage(move |e| sink.borrow_mut().push((e.stage(), e.boundary())));
    let obs = new_host_observability(app.observability.take(), Some("cpu"));
    let mut clock = FrameClock::new(t0);

    {
        let _scope = obs.scope_stages(Some(1));
        let _runtime = StageGuard::enter(FrameStage::Runtime);
        assert!(
            try_cpu_loop_step(
                FrameDecision::LoopOnly,
                CpuLoopStepGuard::default(),
                &mut clock,
                rt.core_mut(),
                t1,
            )
            .is_some()
        );
    }

    assert_eq!(
        *seen.borrow(),
        [
            (FrameStage::Runtime, StageBoundary::Begin),
            (FrameStage::Paint, StageBoundary::Begin),
            (FrameStage::Paint, StageBoundary::End),
            (FrameStage::Runtime, StageBoundary::End),
        ],
        "CPU LoopOnly step must attribute strictly to FrameStage::Paint nested inside Runtime",
    );
}

#[test]
fn cpu_loop_check_parity_clears_checked_prediction_and_cache_counts_stay_zeroed_on_loop_only() {
    let mut rt = Runtime::new(
        SpinnerState::default(),
        spinner_view,
        (256.0, 128.0),
        Env::new(true, 1.0),
    );
    assert!(rt.frame(0.0));

    let dt = 1.0 / 60.0;
    assert_eq!(
        rt.core_mut().loop_step_checked(dt),
        Err("checked against an ordinary frame"),
    );
    assert!(rt.frame(dt));
    assert_eq!(
        rt.core_mut().loop_checked(),
        Some((0, 0.0)),
        "checked LoopOnly prediction must match ordinary frame with zero instance drift",
    );
    assert_eq!(
        rt.core_mut().loop_checked(),
        None,
        "loop_checked() must clear pending prediction after consumption",
    );
    let full_counts = settle_cache_counts(false, rt.core());
    assert!(
        full_counts.paint_hits + full_counts.paint_misses > 0,
        "full frame must populate non-zero paint cache counts",
    );
    assert_eq!(
        settle_cache_counts(true, rt.core()),
        crate::FrameCacheCounts::default(),
        "LoopOnly settle must report zeroed cache counts instead of reusing prior full-frame counts",
    );
}
