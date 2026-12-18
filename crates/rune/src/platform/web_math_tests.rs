use super::*;

#[test]
fn a_phone_canvas_reported_in_css_pixels_gets_its_device_height() {
    // Chromium's emulated device scale reports the CSS box: 390 × 844 at 2× used to take the
    // width's fix and leave the height at 844, stretching the canvas 2× vertically.
    assert_eq!(fix_canvas_size((390.0, 844.0), (390, 844), (1200.0, 900.0), 2.0, false), (780, 1688));
}

#[test]
fn a_canvas_still_at_its_intrinsic_size_is_sized_to_its_box() {
    // The canvas exists at the HTML default 300 × 150 until `resumed` styles it; a frame that
    // races the browser's first ResizeObserver sees that size.
    assert_eq!(fix_canvas_size((393.0, 852.0), (300, 150), (1200.0, 900.0), 3.0, false), (1179, 2556));
}

#[test]
fn a_window_that_fits_its_content_keeps_the_height_it_measured() {
    // `fit_content_height`: the canvas is exactly its content, and the app set that height.
    assert_eq!(fix_canvas_size((600.0, 640.0), (600, 640), (1200.0, 900.0), 2.0, true).1, 640);
    assert_eq!(fix_canvas_size((600.0, 640.0), (300, 150), (1200.0, 900.0), 2.0, true).1, 150);
}

#[test]
fn a_canvas_with_no_box_yet_falls_back_to_the_spec() {
    assert_eq!(fix_canvas_size((0.0, 0.0), (0, 0), (1200.0, 900.0), 2.0, false), (2400, 1800));
    assert_eq!(fix_canvas_size((0.0, 0.0), (0, 0), (1200.0, 900.0), 1.0, true), (1200, 900));
}

#[test]
fn a_size_the_box_agrees_with_is_left_alone() {
    // The box's fractional width at 1.5× rounds to a pixel the browser may report ±1.
    assert_eq!(fix_canvas_size((1001.0, 700.0), (1502, 1050), (1200.0, 900.0), 1.5, false), (1502, 1050));
}

#[test]
fn a_page_surface_never_shrinks_for_a_toolbar() {
    let phone = (1179, 2556);
    // Safari's toolbar expanding shrinks the viewport while the page is scrolling.
    assert_eq!(should_reconfigure_surface(phone, (1179, 2400), true), (phone, false));
    // Collapsing again lands on the size it already has.
    assert_eq!(should_reconfigure_surface(phone, phone, true), (phone, false));
    // A rotation has a new width, and does reconfigure.
    assert_eq!(should_reconfigure_surface(phone, (2556, 1179), true), ((2556, 1179), true));
}

#[test]
fn other_windows_reconfigure_on_every_size_change() {
    assert_eq!(should_reconfigure_surface((800, 600), (800, 500), false), ((800, 500), true));
    assert_eq!(should_reconfigure_surface((800, 600), (800, 600), false), ((800, 600), false));
    // A window hidden to nothing keeps its surface until it has a size again.
    assert_eq!(should_reconfigure_surface((800, 600), (0, 0), false), ((800, 600), false));
}

#[test]
fn webgl_picks_non_srgb_surface_format_directly_for_srgb_blend() {
    use rune_gpu::{Backend, TextureFormat};
    // wgpu-core sorts sRGB formats first, so WebGL2's default config prefers Rgba8UnormSrgb
    // while advertising both Rgba8UnormSrgb and Rgba8Unorm.
    let caps = [TextureFormat::Rgba8UnormSrgb, TextureFormat::Rgba8Unorm];
    let srgb_on = select_surface_formats(TextureFormat::Rgba8UnormSrgb, &caps, Backend::Gl, true);
    assert_eq!(srgb_on, SurfaceFormats {
        surface: TextureFormat::Rgba8Unorm,
        view_format: None,
        render: TextureFormat::Rgba8Unorm,
    });
    assert!(srgb_on.srgb_blend());

    // Switching back to linear blending (srgb_blend == false) selects Rgba8UnormSrgb directly.
    let srgb_off = select_surface_formats(TextureFormat::Rgba8Unorm, &caps, Backend::Gl, false);
    assert_eq!(srgb_off, SurfaceFormats {
        surface: TextureFormat::Rgba8UnormSrgb,
        view_format: None,
        render: TextureFormat::Rgba8UnormSrgb,
    });
    assert!(!srgb_off.srgb_blend());
}

#[test]
fn webgpu_uses_view_format_for_linear_blend_and_direct_for_srgb_blend() {
    use rune_gpu::{Backend, TextureFormat};
    let caps = [TextureFormat::Bgra8Unorm, TextureFormat::Rgba8Unorm];
    let srgb_on = select_surface_formats(TextureFormat::Bgra8Unorm, &caps, Backend::BrowserWebGpu, true);
    assert_eq!(srgb_on, SurfaceFormats {
        surface: TextureFormat::Bgra8Unorm,
        view_format: None,
        render: TextureFormat::Bgra8Unorm,
    });
    assert!(srgb_on.srgb_blend());

    let srgb_off = select_surface_formats(TextureFormat::Bgra8Unorm, &caps, Backend::BrowserWebGpu, false);
    assert_eq!(srgb_off, SurfaceFormats {
        surface: TextureFormat::Bgra8Unorm,
        view_format: Some(TextureFormat::Bgra8UnormSrgb),
        render: TextureFormat::Bgra8UnormSrgb,
    });
    assert!(!srgb_off.srgb_blend());
}

#[test]
fn webgl_without_srgb_twin_keeps_supported_format_without_view_formats() {
    use rune_gpu::{Backend, TextureFormat};
    let caps = [TextureFormat::Rgba8Unorm];
    let linear_asked = select_surface_formats(TextureFormat::Rgba8Unorm, &caps, Backend::Gl, false);
    assert_eq!(linear_asked, SurfaceFormats {
        surface: TextureFormat::Rgba8Unorm,
        view_format: None,
        render: TextureFormat::Rgba8Unorm,
    });
    assert!(linear_asked.srgb_blend());
}

#[test]
fn webgl_surface_usage_never_adds_unsupported_copy_flags() {
    use rune_gpu::{Backend, TextureUsages};
    let render_only = TextureUsages::RENDER_ATTACHMENT;
    assert_eq!(surface_usage(render_only, Backend::Gl), TextureUsages::RENDER_ATTACHMENT);
    assert_eq!(
        surface_usage(render_only | TextureUsages::COPY_SRC, Backend::Gl),
        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
    );
}

#[test]
fn webgpu_surface_usage_always_includes_copy_src_for_backdrop_blur() {
    use rune_gpu::{Backend, TextureUsages};
    let render_only = TextureUsages::RENDER_ATTACHMENT;
    assert_eq!(
        surface_usage(render_only, Backend::BrowserWebGpu),
        TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
    );
}

#[test]
fn only_non_webgpu_backends_need_device_polling() {
    use rune_gpu::Backend;
    assert!(!needs_device_poll(Backend::BrowserWebGpu));
    assert!(needs_device_poll(Backend::Gl));
}

#[test]
fn backend_order_skips_webgpu_when_navigator_gpu_is_absent() {
    assert_eq!(backend_order(true, true), &[WebBackend::WebGpu, WebBackend::WebGl2]);
    assert_eq!(backend_order(true, false), &[WebBackend::WebGpu]);
    assert_eq!(backend_order(false, true), &[WebBackend::WebGl2]);
    assert_eq!(backend_order(false, false), &[]);
}

#[test]
fn webgl_context_loss_recovers_instead_of_terminating_the_app() {
    // WebGL2 full-window (CPU-first or ?cpu-first=off): immediate CPU fallback, recoverable on restore.
    assert_eq!(loss_action(true, false, false, false), LossAction::FallbackToCpu { recoverable: true });
    assert_eq!(loss_action(true, true, false, false), LossAction::FallbackToCpu { recoverable: true });
    // WebGL2 inline or document: pause until webglcontextrestored instead of showing a fatal overlay.
    assert_eq!(loss_action(true, true, true, false), LossAction::PauseForRestore);
    assert_eq!(loss_action(true, true, false, true), LossAction::PauseForRestore);
    // WebGPU mirrors recoverable WebGL2 loss while bounded recovery budget remains:
    // CPU-first full-window falls back to CPU while re-acquiring; GPU-first/inline/document pause.
    assert_eq!(loss_action(false, false, false, false), LossAction::FallbackToCpu { recoverable: true });
    assert_eq!(loss_action(false, true, false, false), LossAction::PauseForRestore);
    assert_eq!(loss_action(false, true, true, false), LossAction::PauseForRestore);
    assert_eq!(loss_action(false, true, false, true), LossAction::PauseForRestore);
}


#[test]
fn web_gate_skips_suspended_context_lost_terminal_and_moving_but_draws_handing_over() {
    use crate::frame::host_step::Gate;
    assert!(matches!(web_frame_gate(true, WebDrawKind::Gpu, true), Gate::Skip));
    assert!(matches!(web_frame_gate(true, WebDrawKind::Cpu, false), Gate::Skip));
    assert!(matches!(web_frame_gate(true, WebDrawKind::HandingOver, false), Gate::Skip));
    assert!(matches!(web_frame_gate(false, WebDrawKind::ContextLost, true), Gate::Skip));
    assert!(matches!(web_frame_gate(false, WebDrawKind::TerminalFailed, true), Gate::Skip));
    assert!(matches!(web_frame_gate(false, WebDrawKind::Moving, true), Gate::Skip));
    assert!(matches!(web_frame_gate(false, WebDrawKind::HandingOver, true), Gate::Draw));
    assert!(matches!(web_frame_gate(false, WebDrawKind::Cpu, true), Gate::Draw));
    assert!(matches!(web_frame_gate(false, WebDrawKind::Gpu, false), Gate::Draw));
    assert!(matches!(web_frame_gate(false, WebDrawKind::Gpu, true), Gate::QuietTimer));
}

#[test]
fn web_acquire_and_miss_policies_distinguish_transient_from_fatal() {
    use crate::window::Missed;
    assert_eq!(web_acquire_action(WebAcquireStatus::Ready, 1), WebAcquireAction::UseTexture);
    assert_eq!(web_acquire_action(WebAcquireStatus::Timeout, 1), WebAcquireAction::Miss(Missed::Timeout));
    assert_eq!(web_acquire_action(WebAcquireStatus::Occluded, 1), WebAcquireAction::Miss(Missed::Occluded));
    assert_eq!(web_acquire_action(WebAcquireStatus::OutdatedOrLost, 1), WebAcquireAction::ReconfigureAndRetry);
    assert_eq!(web_acquire_action(WebAcquireStatus::OutdatedOrLost, 0), WebAcquireAction::Miss(Missed::Unconfigured));
    assert_eq!(web_acquire_action(WebAcquireStatus::Validation, 1), WebAcquireAction::Miss(Missed::Unconfigured));

    assert_eq!(web_miss_action(Missed::Unconfigured), WebMissAction::Fatal);
    assert_eq!(web_miss_action(Missed::Occluded), WebMissAction::CoveredOnly);
    assert_eq!(web_miss_action(Missed::Timeout), WebMissAction::RetryNextFrame);
    assert_eq!(web_miss_action(Missed::Outdated), WebMissAction::RetryNextFrame);
}

#[test]
fn rtl_scroll_x_normalizes_all_browser_models_and_round_trips() {
    let max = 400.0;
    // LTR: identity clamped to [0, max].
    for model in [RtlScrollModel::Negative, RtlScrollModel::Reverse, RtlScrollModel::Default] {
        assert_eq!(scroll_x_from_dom(0.0, max, false, model), 0.0);
        assert_eq!(scroll_x_from_dom(120.0, max, false, model), 120.0);
        assert_eq!(scroll_x_from_dom(400.0, max, false, model), 400.0);
        assert_eq!(scroll_x_from_dom(-25.0, max, false, model), 0.0, "LTR rubber-band past start clamps to 0");
        assert_eq!(scroll_x_from_dom(430.0, max, false, model), 400.0, "LTR overscroll past end clamps to max");
        assert_eq!(scroll_x_to_dom(120.0, max, false, model), 120.0);
    }

    // RTL Negative (CSSOM View standard: modern Chrome/Firefox/Safari): 0 at start, -max at end.
    assert_eq!(scroll_x_from_dom(0.0, max, true, RtlScrollModel::Negative), 0.0);
    assert_eq!(scroll_x_from_dom(-80.0, max, true, RtlScrollModel::Negative), 80.0);
    assert_eq!(scroll_x_from_dom(-400.0, max, true, RtlScrollModel::Negative), 400.0);
    assert_eq!(scroll_x_from_dom(20.0, max, true, RtlScrollModel::Negative), 0.0, "RTL negative rubber-band past start");
    assert_eq!(scroll_x_from_dom(-425.0, max, true, RtlScrollModel::Negative), 400.0, "RTL negative rubber-band past end");
    let dom_zero = scroll_x_to_dom(0.0, max, true, RtlScrollModel::Negative);
    assert_eq!(dom_zero, 0.0);
    assert!(!dom_zero.is_sign_negative(), "start offset writes +0.0, not -0.0");
    assert_eq!(scroll_x_to_dom(80.0, max, true, RtlScrollModel::Negative), -80.0);
    assert_eq!(scroll_x_to_dom(400.0, max, true, RtlScrollModel::Negative), -400.0);

    // RTL Reverse (legacy Edge/IE): 0 at start, +max at end.
    assert_eq!(scroll_x_from_dom(0.0, max, true, RtlScrollModel::Reverse), 0.0);
    assert_eq!(scroll_x_from_dom(80.0, max, true, RtlScrollModel::Reverse), 80.0);
    assert_eq!(scroll_x_from_dom(400.0, max, true, RtlScrollModel::Reverse), 400.0);
    assert_eq!(scroll_x_from_dom(-15.0, max, true, RtlScrollModel::Reverse), 0.0);
    assert_eq!(scroll_x_from_dom(420.0, max, true, RtlScrollModel::Reverse), 400.0);
    assert_eq!(scroll_x_to_dom(0.0, max, true, RtlScrollModel::Reverse), 0.0);
    assert_eq!(scroll_x_to_dom(80.0, max, true, RtlScrollModel::Reverse), 80.0);
    assert_eq!(scroll_x_to_dom(400.0, max, true, RtlScrollModel::Reverse), 400.0);

    // RTL Default (legacy Blink/WebKit): +max at start, 0 at end.
    assert_eq!(scroll_x_from_dom(400.0, max, true, RtlScrollModel::Default), 0.0);
    assert_eq!(scroll_x_from_dom(320.0, max, true, RtlScrollModel::Default), 80.0);
    assert_eq!(scroll_x_from_dom(0.0, max, true, RtlScrollModel::Default), 400.0);
    assert_eq!(scroll_x_from_dom(430.0, max, true, RtlScrollModel::Default), 0.0, "RTL default rubber-band past start");
    assert_eq!(scroll_x_from_dom(-20.0, max, true, RtlScrollModel::Default), 400.0, "RTL default rubber-band past end");
    assert_eq!(scroll_x_to_dom(0.0, max, true, RtlScrollModel::Default), 400.0);
    assert_eq!(scroll_x_to_dom(80.0, max, true, RtlScrollModel::Default), 320.0);
    assert_eq!(scroll_x_to_dom(400.0, max, true, RtlScrollModel::Default), 0.0);

    // Round-trip invariant across every model, direction, and edge value.
    for rtl in [false, true] {
        for model in [RtlScrollModel::Negative, RtlScrollModel::Reverse, RtlScrollModel::Default] {
            for offset in [0.0, 0.5, 80.0, 199.75, 400.0] {
                let dom = scroll_x_to_dom(offset, max, rtl, model);
                let back = scroll_x_from_dom(dom, max, rtl, model);
                assert!((back - offset).abs() < 1e-4, "round-trip mismatch for rtl={rtl} model={model:?} offset={offset}: dom={dom} -> {back}");
            }
            assert_eq!(scroll_x_from_dom(f32::NAN, max, rtl, model), 0.0);
            assert_eq!(scroll_x_from_dom(f32::INFINITY, max, rtl, model), 0.0);
            assert_eq!(scroll_x_to_dom(f32::NAN, max, rtl, model), 0.0);
            assert_eq!(scroll_x_to_dom(100.0, 0.0, rtl, model), 0.0);
            assert_eq!(scroll_x_from_dom(-100.0, 0.0, rtl, model), 0.0);
        }
    }
}

#[test]
fn web_runtime_tracks_marks_only_when_compositor_is_attached() {
    use std::sync::Arc;
    use crate::compose::{Compositor, Frame};
    use crate::render::KIND_EFFECT;
    use crate::{App, AppSpec, Cx, El, Env, col, effect};

    struct NoopCompositor;
    impl Compositor<()> for NoopCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            f.draw_ui();
        }
    }

    let view = |_: &(), _: &mut Cx<()>| -> El {
        col().size(120.0, 80.0).child(effect(42).size(60.0, 20.0))
    };

    let spec_with = AppSpec::new("web-marks-on", (120.0, 80.0), || (), view);
    let (mut rt_with, _, comp_with, _, _) = start_web_runtime(
        App::new(spec_with).compositor(NoopCompositor),
        (120.0, 80.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    assert!(comp_with.is_some());
    assert!(rt_with.track_marks, "web runtime with a compositor must enable track_marks");
    rt_with.frame(0.0);
    assert_eq!(rt_with.marks.len(), rt_with.instances.len());
    let effect_marks: Vec<u32> = rt_with
        .instances
        .iter()
        .enumerate()
        .filter(|(_, inst)| inst.params[1] == KIND_EFFECT)
        .map(|(i, _)| rt_with.marks[i])
        .collect();
    assert_eq!(effect_marks, [42]);

    let spec_without = AppSpec::new("web-marks-off", (120.0, 80.0), || (), view);
    let (mut rt_without, _, comp_without, _, _) = start_web_runtime(
        App::new(spec_without),
        (120.0, 80.0),
        Env::default(),
        Arc::new(|| {}),
        Arc::new(|| {}),
    );
    assert!(comp_without.is_none());
    assert!(!rt_without.track_marks, "web runtime without a compositor keeps track_marks off");
    rt_without.frame(0.0);
    assert!(rt_without.marks.is_empty());
}

#[test]
fn web_runtime_routes_live_wakes_separately_from_app_wakes() {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
    use crate::{App, AppSpec, Cx, El, Env, Live, el};

    let app_wakes = Arc::new(AtomicUsize::new(0));
    let live_wakes = Arc::new(AtomicUsize::new(0));
    let app_c = app_wakes.clone();
    let live_c = live_wakes.clone();
    let spec = AppSpec::new(
        "web-live-lane",
        (120.0, 80.0),
        || Live::new([0.0f32, 0.0]),
        |offset: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>| -> El {
            el().size(120.0, 80.0).child(el().size(10.0, 10.0).live_offset(offset))
        },
    );
    let (mut rt, _, _, _, _) = start_web_runtime(
        App::new(spec),
        (120.0, 80.0),
        Env::default(),
        Arc::new(move || { app_c.fetch_add(1, Ordering::Relaxed); }),
        Arc::new(move || { live_c.fetch_add(1, Ordering::Relaxed); }),
    );
    rt.frame(0.0);
    let commits = rt.stats.commits;

    rt.state.set([12.0, 0.0]);
    assert_eq!(live_wakes.load(Ordering::Relaxed), 1, "Live publication uses the Wake::Live lane");
    assert_eq!(app_wakes.load(Ordering::Relaxed), 0, "Live publication must not wake Wake::App");
    assert!(rt.live_pending());
    rt.frame(1.0 / 60.0);
    assert!(!rt.live_pending());
    assert_eq!(rt.stats.commits, commits, "Live update does not rebuild the view");
}

#[test]
fn a_resize_draws_in_one_microtask_before_the_browser_paints() {
    let steps = |state: &mut ResizeRedraw, events: &[ResizeRedrawEvent]| -> Vec<ResizeRedrawEffect> {
        events.iter().flat_map(|&e| step_resize_redraw(state, e)).collect()
    };
    let mut state = ResizeRedraw::Idle;
    // A scale change and the resize it brings queue one microtask, which draws once.
    use ResizeRedrawEvent::*;
    assert_eq!(steps(&mut state, &[Resized, Resized]), [ResizeRedrawEffect::QueueMicrotask]);
    assert_eq!(steps(&mut state, &[Fired, Fired]), [ResizeRedrawEffect::Draw]);
    assert_eq!(state, ResizeRedraw::Idle);
    // A frame drawn before the microtask runs leaves it nothing to draw.
    assert_eq!(steps(&mut state, &[Resized, Drawing, Fired]), [ResizeRedrawEffect::QueueMicrotask]);
    // The next resize queues again.
    assert_eq!(steps(&mut state, &[Resized]), [ResizeRedrawEffect::QueueMicrotask]);
}

#[test]
fn surface_health_backs_off_ignores_stale_attempts_and_gives_up_until_resize() {
    use std::time::Duration;
    let mut seq = crate::machine::Seq::default();
    let mut health = SurfaceHealth::default();
    assert!(health.can_draw());

    // A stale attempt answer after a newer configure began is ignored.
    let (stale, current) = (seq.next(), seq.next());
    health.step(&mut seq, SurfaceHealthEvent::Begin(stale));
    health.step(&mut seq, SurfaceHealthEvent::Begin(current));
    let ignored: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::Outcome { attempt: stale, error: Some("stale failure".into()) }).into_iter().collect();
    assert!(ignored.is_empty() && health.can_draw());

    // First failure reports once and schedules 50ms backoff; subsequent failures double up to 5.
    let expected_delays = [50u64, 100, 200, 400];
    let mut attempt = current;
    for (i, ms) in expected_delays.into_iter().enumerate() {
        let effects: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::Outcome {
            attempt,
            error: Some(format!("fail {i}")),
        }).into_iter().collect();
        assert!(!health.can_draw(), "waiting for retry should pause drawing");
        let retry_attempt = match (i, effects.as_slice()) {
            (0, [SurfaceHealthEffect::ReportFirst(_), SurfaceHealthEffect::ScheduleRetry { attempt, delay }]) => {
                assert_eq!(*delay, Duration::from_millis(ms));
                *attempt
            }
            (1.., [SurfaceHealthEffect::ScheduleRetry { attempt, delay }]) => {
                assert_eq!(*delay, Duration::from_millis(ms));
                *attempt
            }
            other => panic!("unexpected effects on failure {i}: {other:?}"),
        };
        let due: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::RetryDue(retry_attempt)).into_iter().collect();
        assert_eq!(due, [SurfaceHealthEffect::Configure]);
        attempt = seq.next();
        health.step(&mut seq, SurfaceHealthEvent::Begin(attempt));
    }

    // Fifth consecutive failure gives up and waits for a resize.
    let gave_up: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::Outcome {
        attempt,
        error: Some("final fail".into()),
    }).into_iter().collect();
    assert_eq!(gave_up, [SurfaceHealthEffect::ReportGaveUp("final fail".into())]);
    assert!(!health.can_draw());

    // Resize wakes the surface back up; a presented frame resets failure count.
    health.step(&mut seq, SurfaceHealthEvent::Resized);
    assert!(health.can_draw());
    let next = seq.next();
    health.step(&mut seq, SurfaceHealthEvent::Begin(next));
    health.step(&mut seq, SurfaceHealthEvent::Outcome { attempt: next, error: None });
    health.step(&mut seq, SurfaceHealthEvent::Presented);
    assert_eq!(health, SurfaceHealth::Ready { failures: 0 });
}

#[test]
fn surface_health_drain_retry_and_async_present_ordering() {
    let (mut seq, mut health) = (crate::machine::Seq::default(), SurfaceHealth::default());
    let a1 = seq.next();
    health.step(&mut seq, SurfaceHealthEvent::Begin(a1));
    let e1: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::Outcome { attempt: a1, error: Some("oom".into()) }).into_iter().collect();
    let [SurfaceHealthEffect::ReportFirst(_), SurfaceHealthEffect::ScheduleRetry { attempt: r1, .. }] = e1.as_slice() else { panic!("{e1:?}") };
    let mut due = Some(*r1);
    assert!(!health.can_draw() && !health.drain_retry(&mut seq, &mut due, true) && due == Some(*r1));
    assert!(health.drain_retry(&mut seq, &mut due, false) && due.is_none() && health.can_draw());
    // WebGPU presents before async popErrorScope resolves: refusal still escalates to 100 ms.
    let a2 = seq.next();
    health.step(&mut seq, SurfaceHealthEvent::Begin(a2));
    health.step(&mut seq, SurfaceHealthEvent::Presented);
    let e2: Vec<_> = health.step(&mut seq, SurfaceHealthEvent::Outcome { attempt: a2, error: Some("oom2".into()) }).into_iter().collect();
    let [SurfaceHealthEffect::ScheduleRetry { attempt: r2, delay }] = e2.as_slice() else { panic!("{e2:?}") };
    assert_eq!(*delay, std::time::Duration::from_millis(100));
    due = Some(*r2);
    assert!(health.drain_retry(&mut seq, &mut due, false));
    // When async popErrorScope succeeds after Presented, failures reset to 0.
    let a3 = seq.next();
    for ev in [SurfaceHealthEvent::Begin(a3), SurfaceHealthEvent::Presented, SurfaceHealthEvent::Outcome { attempt: a3, error: None }] {
        health.step(&mut seq, ev);
    }
    assert_eq!(health, SurfaceHealth::Ready { failures: 0 });
}

#[test]
fn web_surface_alpha_mode_follows_transparent_option_and_backend() {
    use rune_gpu::{Backend, CompositeAlphaMode};

    // Opaque default must stay Opaque on both WebGPU and WebGL2 even when PreMultiplied is offered.
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque, CompositeAlphaMode::PreMultiplied],
            Backend::BrowserWebGpu,
            false,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::Opaque, transparent: false },
    );
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque, CompositeAlphaMode::PreMultiplied],
            Backend::Gl,
            false,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::Opaque, transparent: false },
    );

    // Transparent WebGPU always selects PreMultiplied: W3C WebGPU guarantees "premultiplied" on
    // every GPUCanvasContext and wgpu's webgpu backend maps PreMultiplied in Surface::configure
    // even though pinned wgpu 30.0.1 statically reports only [Opaque] in get_capabilities.
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque, CompositeAlphaMode::PreMultiplied],
            Backend::BrowserWebGpu,
            true,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::PreMultiplied, transparent: true },
    );
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque],
            Backend::BrowserWebGpu,
            true,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::PreMultiplied, transparent: true },
    );

    // Transparent WebGL2 selects PreMultiplied when vendored wgpu-hal advertises it, and falls
    // back to Opaque while keeping runtime transparency enabled if an unpatched GLES backend
    // advertises only [Opaque] (WebGL2 contexts use { alpha: true, premultipliedAlpha: true }).
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque, CompositeAlphaMode::PreMultiplied],
            Backend::Gl,
            true,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::PreMultiplied, transparent: true },
    );
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque],
            Backend::Gl,
            true,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::Opaque, transparent: true },
    );

    // Non-web backends that omit PreMultiplied keep the default opaque mode.
    assert_eq!(
        select_surface_alpha(
            CompositeAlphaMode::Opaque,
            &[CompositeAlphaMode::Opaque],
            Backend::Vulkan,
            true,
        ),
        SurfaceAlpha { mode: CompositeAlphaMode::Opaque, transparent: false },
    );
}

#[test]
fn start_web_runtime_honors_window_options_transparent() {
    let wake: crate::Waker = std::sync::Arc::new(|| {});
    let start = |app: crate::App<()>| {
        let (mut rt, _, _, _, _) = start_web_runtime(app, (320.0, 200.0), crate::Env::new(true, 1.0), wake.clone(), wake.clone());
        rt.frame(0.0);
        rt
    };
    let spec = || crate::AppSpec::new("Web", (320.0, 200.0), || (), |_, _| crate::el().w_full().h_full());

    let opaque = start(crate::App::new(spec()));
    assert!(!opaque.core().transparent, "web runtime defaults to opaque");
    assert_eq!(opaque.clear_color()[3], 1.0, "opaque web runtime clears with alpha 1");

    let via_options = start(
        crate::App::new(spec()).window_options({ let mut __o: crate::WindowOptions = Default::default(); __o.transparent = true; __o }),
    );
    assert!(via_options.core().transparent, "WindowOptions::transparent propagates to web runtime");
    assert_eq!(via_options.clear_color(), [0.0; 4], "transparent web runtime clears to transparent black");

    let via_builder = start(crate::App::new(spec()).transparent(true));
    assert!(via_builder.core().transparent, "App::transparent(true) propagates to web runtime");
    assert_eq!(via_builder.clear_color(), [0.0; 4], "App::transparent(true) clears to transparent black");
}

#[test]
fn drain_web_startup_updates_applies_pre_start_state_and_latches_wake_after_before_frame_0() {
    #[derive(Default)]
    struct StartupState {
        count: u32,
        checked: bool,
    }

    let wake: crate::Waker = std::sync::Arc::new(|| {});
    let make_app = || {
        let spec = crate::AppSpec::new(
            "Startup",
            (320.0, 200.0),
            StartupState::default,
            |s, _| crate::el().w_full().h_full().child(crate::text(format!("count={}", s.count))),
        );
        crate::App::new(spec)
    };

    // 1. Plain Runtime<S> path (primary web app or independent island).
    let app = make_app();
    let handle = app.handle();
    handle.update(|s, _| {
        s.count += 3;
    });
    handle.update_if(|s, tx| {
        s.checked = true;
        tx.wake_after(std::time::Duration::from_millis(250));
        false
    });

    let (mut rt, shared, _, _, _) = start_web_runtime(
        app,
        (320.0, 200.0),
        crate::Env::new(true, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let shortcuts = crate::shortcuts::Guard::attach(&shared, wake.clone(), true, false);
    assert_eq!(rt.state.count, 0, "pre-start updates wait until startup drain");
    assert_eq!(rt.wake_deadline(), None);

    let had = drain_web_startup_updates(
        &shortcuts,
        &mut rt,
        |rt| drain_runtime_updates(rt, &shared),
        |rt| rt.core_mut().schedule_pending_wakes(),
    );
    assert!(had, "startup drain must report queued pre-start updates");
    assert_eq!(rt.state.count, 3, "pre-start AppHandle::update applies to initial state S before Frame 0");
    assert!(rt.state.checked, "pre-start AppHandle::update_if(false) applies before Frame 0");
    let due = rt
        .wake_deadline()
        .expect("pre-start Tx::wake_after must latch onto wake_deadline before Frame 0");
    assert!((due - 0.25).abs() < 1e-6, "expected 0.25s deadline before Frame 0, got {due}");

    assert!(
        !drain_web_startup_updates(
            &shortcuts,
            &mut rt,
            |rt| drain_runtime_updates(rt, &shared),
            |rt| rt.core_mut().schedule_pending_wakes(),
        ),
        "second startup drain is a no-op once pre-start updates are consumed"
    );

    // Frame 0 renders with the pre-start state and keeps the future deadline armed.
    rt.frame(0.0);
    assert_eq!(rt.state.count, 3);
    assert_eq!(rt.wake_deadline(), Some(due));

    // 2. SharedIslandRuntime<S> path (primary app with shared web islands).
    let shared_app = make_app();
    let shared_handle = shared_app.handle();
    shared_handle.update(|s, _| {
        s.count += 7;
    });
    shared_handle.update_if(|s, tx| {
        s.checked = true;
        tx.wake_after(std::time::Duration::from_millis(400));
        false
    });

    let (rt, shared, _, _, spec_fonts) = start_web_runtime(
        shared_app,
        (320.0, 200.0),
        crate::Env::new(true, 1.0),
        wake.clone(),
        wake.clone(),
    );
    let shortcuts = crate::shortcuts::Guard::attach(&shared, wake, true, false);
    let defaults = islands::SharedIslandDefaults {
        fonts: spec_fonts,
        families: ("", ""),
        srgb_blend: false,
        test_id_attribute: None,
        web_automation: false,
        keep_awake: false, inhibit_shortcuts: false,
        cpu_first: crate::CpuFirst::Auto, web_idle_surface_reconfigure: None, whole_frames: false, prewarm_effects: crate::PrewarmEffects::NONE,
    };
    let mut primary = islands::SharedIslandRuntime::from_primary(
        rt,
        shared,
        defaults,
        #[cfg(debug_assertions)]
        None,
    );
    let had_shared = drain_web_startup_updates(
        &shortcuts,
        &mut primary,
        |rt| rt.drain_updates(),
        |rt| rt.rt_mut().schedule_pending_wakes(),
    );
    assert!(had_shared);
    let (count, checked) = primary.with_runtime_temporarily(|rt| (rt.state.count, rt.state.checked));
    assert_eq!(count, 7);
    assert!(checked);
    let shared_due = primary
        .rt()
        .wake_deadline()
        .expect("shared island pre-start Tx::wake_after must latch before Frame 0");
    assert!((shared_due - 0.4).abs() < 1e-6, "expected 0.4s deadline, got {shared_due}");
}

#[test]
fn web_turn_scope_vault_swap_stays_symmetric_across_drivers_updates_islands_and_in_canvas() {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum At {
        Home,
        Out,
    }

    struct Vault {
        at: At,
        projects: Vec<u32>,
        enters: u32,
        leaves: u32,
        seen_in_view: Vec<usize>,
        seen_in_poll: Vec<usize>,
        seen_in_quit: Option<usize>,
    }

    impl Vault {
        fn new() -> Rc<RefCell<Self>> {
            Rc::new(RefCell::new(Self {
                at: At::Home,
                projects: Vec::new(),
                enters: 0,
                leaves: 0,
                seen_in_view: Vec::new(),
                seen_in_poll: Vec::new(),
                seen_in_quit: None,
            }))
        }
    }

    struct VaultState {
        vault: Rc<RefCell<Vault>>,
        projects: Vec<u32>,
    }

    thread_local! {
        static TEST_VAULT: RefCell<Option<Rc<RefCell<Vault>>>> = const { RefCell::new(None) };
    }

    fn init_vault_state() -> VaultState {
        let vault = TEST_VAULT.with(|slot| Rc::clone(slot.borrow().as_ref().expect("test vault")));
        VaultState { vault, projects: Vec::new() }
    }

    fn enter_vault(s: &mut VaultState) {
        let mut v = s.vault.borrow_mut();
        assert_eq!(v.at, At::Home, "turn_scope enter must never nest or run while already Out");
        std::mem::swap(&mut s.projects, &mut v.projects);
        v.at = At::Out;
        v.enters += 1;
    }

    fn leave_vault(s: &mut VaultState) {
        let mut v = s.vault.borrow_mut();
        assert_eq!(v.at, At::Out, "turn_scope leave must match an active enter");
        std::mem::swap(&mut s.projects, &mut v.projects);
        v.at = At::Home;
        v.leaves += 1;
    }

    fn poll_load(s: &mut VaultState, _: f64, _: &mut crate::Tx) -> bool {
        let mut v = s.vault.borrow_mut();
        assert_eq!(v.at, At::Out, "poll must run inside turn_scope");
        if s.projects.is_empty() {
            s.projects.extend([1, 2, 3]);
            v.seen_in_poll.push(s.projects.len());
            true
        } else {
            v.seen_in_poll.push(s.projects.len());
            false
        }
    }

    fn view_vault(s: &VaultState, _: &mut crate::Cx<VaultState>) -> crate::El {
        let mut v = s.vault.borrow_mut();
        assert_eq!(v.at, At::Out, "view must run inside turn_scope");
        v.seen_in_view.push(s.projects.len());
        crate::el().w_full().h_full().child(crate::text(format!("n={}", s.projects.len())))
    }

    fn on_quit_vault(s: &mut VaultState, _: &mut crate::Tx) {
        let mut v = s.vault.borrow_mut();
        assert_eq!(v.at, At::Out, "on_quit must run inside turn_scope");
        v.seen_in_quit = Some(s.projects.len());
    }

    let wake: crate::Waker = Arc::new(|| {});

    // 1. TypedWebApp path: setup -> with_scoped_driver -> drain_runtime_updates -> with_scoped_driver.
    {
        let vault = Vault::new();
        TEST_VAULT.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&vault)));
        let mut spec = crate::AppSpec::new("Typed", (320.0, 200.0), init_vault_state, view_vault);
        spec.setup = Some(|s, _| {
            assert_eq!(s.vault.borrow().at, At::Out, "AppSpec::setup must run inside turn_scope");
            s.projects.push(0);
        });
        spec.poll = Some(poll_load);
        let app = crate::App::new(spec).turn_scope(enter_vault, leave_vault);
        let handle = app.handle();
        let (mut rt, shared, _, _, _) = start_web_runtime(
            app,
            (320.0, 200.0),
            crate::Env::new(true, 1.0),
            wake.clone(),
            wake.clone(),
        );
        assert_eq!(vault.borrow().at, At::Home);
        assert_eq!(vault.borrow().projects, [0], "setup() writes must land in Vault for Frame 0");

        // Frame 0 via with_scoped_driver sees [0] from setup() and swaps back into Vault on leave.
        rt.with_scoped_driver(|core, driver| {
            core.frame(driver, 0.0);
        });
        assert_eq!(vault.borrow().at, At::Home);
        assert_eq!(vault.borrow().projects, [0]);
        assert!(rt.state.projects.is_empty(), "state swapped back to Vault between turns");

        // update_if runs inside turn_scope, sees [0], pushes 4, swaps [0, 4] home.
        handle.update_if(|s, _| {
            assert_eq!(s.projects, [0]);
            s.projects.push(4);
            true
        });
        assert!(drain_runtime_updates(&mut rt, &shared));
        assert_eq!(vault.borrow().at, At::Home);
        assert_eq!(vault.borrow().projects, [0, 4]);

        // Subsequent with_scoped_driver (Frame 1) sees [0, 4], never wiped empty!
        rt.with_scoped_driver(|core, driver| {
            core.frame(driver, 1.0 / 60.0);
        });
        let v = vault.borrow();
        assert_eq!(v.at, At::Home);
        assert_eq!(v.enters, v.leaves);
        assert_eq!(v.enters, 4);
        assert_eq!(v.projects, [0, 4]);
        assert_eq!(v.seen_in_poll, [1, 2]);
        assert_eq!(v.seen_in_view, [1, 2]);
    }

    // 2. SharedIslandRuntime path (default web host + sibling island):
    //    with_driver -> drain_updates -> with_driver -> with_runtime_temporarily -> sibling -> on_quit.
    {
        let vault = Vault::new();
        TEST_VAULT.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&vault)));
        let mut spec = crate::AppSpec::new("Island", (320.0, 200.0), init_vault_state, view_vault);
        spec.poll = Some(poll_load);
        let app = crate::App::new(spec)
            .turn_scope(enter_vault, leave_vault)
            .on_quit(on_quit_vault);
        let handle = app.handle();
        let (rt, shared, _, _, spec_fonts) = start_web_runtime(
            app,
            (320.0, 200.0),
            crate::Env::new(true, 1.0),
            wake.clone(),
            wake.clone(),
        );
        let defaults = islands::SharedIslandDefaults {
            fonts: spec_fonts,
            families: ("", ""),
            srgb_blend: false,
            test_id_attribute: None,
            web_automation: false,
            keep_awake: false, inhibit_shortcuts: false,
            cpu_first: crate::CpuFirst::Auto, web_idle_surface_reconfigure: None, whole_frames: false, prewarm_effects: crate::PrewarmEffects::NONE,
        };
        let mut primary = islands::SharedIslandRuntime::from_primary(
            rt,
            shared,
            defaults,
            #[cfg(debug_assertions)]
            None,
        )
        .with_on_quit(Some(on_quit_vault));
        let sibling_spec = crate::WebIsland::new("sibling", view_vault).size((200.0, 100.0));
        let mut sibling = primary.spawn_sibling(
            &sibling_spec,
            (200.0, 100.0),
            crate::Env::new(true, 1.0),
            wake.clone(),
        );

        primary.with_driver(&mut |core, driver| {
            core.frame(driver, 0.0);
        });
        assert_eq!(vault.borrow().at, At::Home);
        assert_eq!(vault.borrow().projects, [1, 2, 3]);

        handle.update_if(|s, _| {
            assert_eq!(s.projects, [1, 2, 3]);
            s.projects.push(4);
            true
        });
        assert!(primary.drain_updates());
        assert_eq!(vault.borrow().at, At::Home);
        assert_eq!(vault.borrow().projects, [1, 2, 3, 4]);

        primary.with_driver(&mut |core, driver| {
            core.frame(driver, 1.0 / 60.0);
        });
        primary.with_runtime_temporarily(|rt| {
            assert_eq!(rt.state.projects, [1, 2, 3, 4]);
        });
        sibling.with_driver(&mut |core, driver| {
            core.frame(driver, 0.0);
        });
        assert!(primary.run_on_quit());

        let v = vault.borrow();
        assert_eq!(v.at, At::Home);
        assert_eq!(v.enters, v.leaves);
        assert_eq!(v.enters, 6);
        assert_eq!(v.projects, [1, 2, 3, 4]);
        assert_eq!(v.seen_in_poll, [3, 4]);
        assert_eq!(v.seen_in_view, [3, 4, 4]);
        assert_eq!(v.seen_in_quit, Some(4));
    }

    // 3. InCanvasWindow + InCanvasOverlay paths inside InCanvasManager.
    {
        let mut mgr = in_canvas::InCanvasManager::new(
            "main",
            (600.0, 400.0),
            1.0,
            true,
            wake.clone(),
            wake.clone(),
        );

        let win_vault = Vault::new();
        TEST_VAULT.with(|slot| *slot.borrow_mut() = Some(Rc::clone(&win_vault)));
        let mut win_spec = crate::AppSpec::new("SubWin", (240.0, 160.0), init_vault_state, view_vault);
        win_spec.poll = Some(poll_load);
        let win_app = crate::App::new(win_spec).turn_scope(enter_vault, leave_vault);
        let win_handle = win_app.handle();
        assert!(
            mgr.open_spec(crate::AnyWindowSpec::from(crate::WindowSpec::from_app("sub", win_app)))
                .is_some()
        );

        let ov_vault = Vault::new();
        let mut ov_spec = crate::OverlaySpec::new("hud", (200.0, 80.0), view_vault);
        ov_spec.setup = Some(|s, _| {
            assert_eq!(s.vault.borrow().at, At::Out, "overlay setup must run inside turn_scope");
            s.projects.push(99);
        });
        ov_spec.runtime.turn_scope = Some(crate::app::TurnScope::Simple {
            enter: enter_vault,
            leave: leave_vault,
        });
        let (pending_ov, ov_handle) = in_canvas::PendingWebOverlay::new(
            ov_spec,
            VaultState { vault: Rc::clone(&ov_vault), projects: Vec::new() },
            &in_canvas::WebOverlayDefaults::default(),
        );
        mgr.add_overlay(pending_ov);
        assert_eq!(ov_vault.borrow().at, At::Home);
        assert_eq!(ov_vault.borrow().projects, [99]);

        ov_handle.show();
        ov_handle.update(|s, _| {
            assert_eq!(s.projects, [99]);
            s.projects.push(100);
        });

        let _ = mgr.drain_all(None);
        let _ = mgr.step_all(0.0);
        assert_eq!(win_vault.borrow().at, At::Home);
        assert_eq!(win_vault.borrow().projects, [1, 2, 3]);
        assert_eq!(ov_vault.borrow().at, At::Home);
        assert_eq!(ov_vault.borrow().projects, [99, 100]);

        win_handle.update_if(|s, _| {
            assert_eq!(s.projects, [1, 2, 3]);
            s.projects.push(4);
            true
        });
        let _ = mgr.drain_all(None);
        let _ = mgr.step_all(1.0 / 60.0);

        let wv = win_vault.borrow();
        assert_eq!(wv.at, At::Home);
        assert_eq!(wv.enters, wv.leaves);
        assert_eq!(wv.projects, [1, 2, 3, 4]);
        assert_eq!(wv.seen_in_poll, [3, 4]);
        assert_eq!(wv.seen_in_view, [3, 4]);

        let ov = ov_vault.borrow();
        assert_eq!(ov.at, At::Home);
        assert_eq!(ov.enters, ov.leaves);
        assert_eq!(ov.projects, [99, 100]);
        assert!(!ov.seen_in_view.is_empty());
        assert!(ov.seen_in_view.iter().all(|&n| n == 2));
    }

    TEST_VAULT.with(|slot| *slot.borrow_mut() = None);
}

#[test]
fn webgpu_canvas_profile_overrides_format_and_usage_on_webgpu_only() {
    use rune_gpu::{Backend, TextureFormat, TextureUsages};
    let caps = [TextureFormat::Bgra8Unorm, TextureFormat::Rgba8Unorm];
    let default_p = WebGpuCanvasProfile::default();
    let alt_no_copy = WebGpuCanvasProfile { format_override: Some(TextureFormat::Rgba8Unorm), allow_copy_usage: false };
    assert_eq!(resolve_preferred_surface_format(TextureFormat::Bgra8Unorm, &caps, Backend::BrowserWebGpu, default_p), TextureFormat::Bgra8Unorm);
    assert_eq!(resolve_preferred_surface_format(TextureFormat::Bgra8Unorm, &caps, Backend::BrowserWebGpu, alt_no_copy), TextureFormat::Rgba8Unorm);
    assert_eq!(resolve_preferred_surface_format(TextureFormat::Bgra8Unorm, &[TextureFormat::Bgra8Unorm], Backend::BrowserWebGpu, alt_no_copy), TextureFormat::Bgra8Unorm);
    assert_eq!(resolve_preferred_surface_format(TextureFormat::Bgra8Unorm, &caps, Backend::Gl, alt_no_copy), TextureFormat::Bgra8Unorm);
    let with_copy_src = TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC;
    assert_eq!(surface_usage_with_profile(TextureUsages::RENDER_ATTACHMENT, Backend::BrowserWebGpu, default_p), with_copy_src | TextureUsages::COPY_DST);
    assert_eq!(surface_usage_with_profile(with_copy_src, Backend::BrowserWebGpu, alt_no_copy), TextureUsages::RENDER_ATTACHMENT);
    assert_eq!(surface_usage_with_profile(with_copy_src, Backend::Gl, alt_no_copy), with_copy_src);
}
