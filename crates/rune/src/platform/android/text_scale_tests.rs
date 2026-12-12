//! Host-side tests for Android system font scaling (`Configuration.fontScale`): sanitization,
//! startup replay on `SurfaceCreated`, live `onConfigurationChanged` updates, memo invalidation,
//! multi-page propagation, layout scaling, and Kotlin host wiring.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{App, AppSpec, Cx, El, TextStyle, WindowSpec, col, el, memo, open_window, text};

use super::super::page::StackEnv;
use super::super::stack::PageStack;
use super::{DEFAULT_TEXT_SCALE, Effect, Event, State, sanitize_text_scale, step};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn has(effects: &[Effect], target: Effect) -> bool {
    effects.contains(&target)
}

fn frame_done() -> Event {
    Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: None,
        ime_restart: false,
        field_tap: false,
    }
}

fn drive(machine: &mut State, stack: &mut PageStack, event: Event) -> Vec<Effect> {
    let effects = run(machine, event);
    for effect in &effects {
        match *effect {
            Effect::AttachSurface { viewport, scale } | Effect::ResizeSurface { viewport, scale } => {
                stack.set_viewport(viewport, scale);
            }
            Effect::SetDark(dark) => stack.set_dark(dark),
            Effect::SetTextScale(scale) => stack.set_text_scale(scale),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            _ => {}
        }
    }
    effects
}

#[test]
fn sanitize_text_scale_clamps_bounds_and_rejects_non_finite_and_non_positive() {
    assert_eq!(DEFAULT_TEXT_SCALE, 1.0);
    assert_eq!(sanitize_text_scale(1.0), 1.0);
    assert_eq!(sanitize_text_scale(0.85), 0.85);
    assert_eq!(sanitize_text_scale(1.3), 1.3);
    assert_eq!(sanitize_text_scale(2.0), 2.0);
    assert_eq!(sanitize_text_scale(0.05), crate::platform::text_scale::MIN);
    assert_eq!(sanitize_text_scale(20.0), crate::platform::text_scale::MAX);
    assert_eq!(sanitize_text_scale(0.0), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(-0.0), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(-1.5), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(f32::NAN), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(f32::INFINITY), DEFAULT_TEXT_SCALE);
    assert_eq!(sanitize_text_scale(f32::NEG_INFINITY), DEFAULT_TEXT_SCALE);
}

#[test]
fn startup_text_scale_replays_on_surface_created_and_deduplicates() {
    let mut s = State::default();
    assert_eq!(s.text_scale, 1.0);

    // Default 1.0 and invalid values before any change emit nothing.
    assert!(run(&mut s, Event::TextScaleChanged(1.0)).is_empty());
    assert!(run(&mut s, Event::TextScaleChanged(0.0)).is_empty());
    assert!(run(&mut s, Event::TextScaleChanged(f32::NAN)).is_empty());

    // Startup fontScale = 2.0 (WCAG 1.4.4 200%) arrives from RuneView.init before SurfaceCreated.
    assert_eq!(
        run(&mut s, Event::TextScaleChanged(2.0)),
        [Effect::SetTextScale(2.0)],
    );
    assert_eq!(s.text_scale, 2.0);
    assert!(s.pending_wake);
    assert!(
        run(&mut s, Event::TextScaleChanged(2.0)).is_empty(),
        "duplicate startup text scale is ignored",
    );

    // SurfaceCreated replays the cached startup scale and schedules the first frame.
    run(&mut s, Event::Started);
    run(&mut s, Event::Resumed);
    let created = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert!(has(&created, Effect::SetTextScale(2.0)));
    assert!(has(&created, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done()).is_empty());

    // Background round-trip preserves and replays cached text_scale on surface recreation.
    run(&mut s, Event::Paused);
    run(&mut s, Event::SurfaceDestroyed);
    run(&mut s, Event::Resumed);
    let recreated = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert!(has(&recreated, Effect::SetTextScale(2.0)));
    assert!(has(&recreated, Effect::ScheduleFrame));
}

#[test]
fn live_text_scale_updates_schedule_frame_clamp_bounds_and_ignore_post_destroy() {
    let mut s = State::default();
    run(&mut s, Event::Started);
    run(&mut s, Event::Resumed);
    run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());

    // Live configuration change to 150%, then 200%.
    assert_eq!(
        run(&mut s, Event::TextScaleChanged(1.5)),
        [Effect::SetTextScale(1.5), Effect::ScheduleFrame],
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());
    assert!(run(&mut s, Event::TextScaleChanged(1.5)).is_empty());

    assert_eq!(
        run(&mut s, Event::TextScaleChanged(2.0)),
        [Effect::SetTextScale(2.0), Effect::ScheduleFrame],
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());

    // Extreme finite values clamp cleanly to [MIN, MAX].
    assert_eq!(
        run(&mut s, Event::TextScaleChanged(0.01)),
        [
            Effect::SetTextScale(crate::platform::text_scale::MIN),
            Effect::ScheduleFrame,
        ],
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());

    assert_eq!(
        run(&mut s, Event::TextScaleChanged(99.0)),
        [
            Effect::SetTextScale(crate::platform::text_scale::MAX),
            Effect::ScheduleFrame,
        ],
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());

    // Non-finite / zero / negative inputs fall back to 1.0 once, then deduplicate.
    assert_eq!(
        run(&mut s, Event::TextScaleChanged(f32::NAN)),
        [Effect::SetTextScale(1.0), Effect::ScheduleFrame],
    );
    run(&mut s, Event::Frame);
    run(&mut s, frame_done());
    assert!(run(&mut s, Event::TextScaleChanged(0.0)).is_empty());
    assert!(run(&mut s, Event::TextScaleChanged(-2.0)).is_empty());
    assert!(run(&mut s, Event::TextScaleChanged(f32::INFINITY)).is_empty());
    assert!(run(&mut s, Event::TextScaleChanged(f32::NEG_INFINITY)).is_empty());

    // After destroy, text-scale updates emit nothing.
    run(&mut s, Event::Destroy);
    assert!(run(&mut s, Event::TextScaleChanged(2.0)).is_empty());
}

#[test]
fn android_stack_propagates_startup_and_live_text_scale_into_cx_memos_and_layout() {
    drop(crate::windows::take_opened());
    assert_eq!(StackEnv::default().text_scale, 1.0);

    #[derive(Default)]
    struct Probe {
        seen_scale: Rc<Cell<f32>>,
        memo_builds: Rc<Cell<usize>>,
    }

    let seen_scale = Rc::new(Cell::new(0.0));
    let memo_builds = Rc::new(Cell::new(0));
    let seen_init = Rc::clone(&seen_scale);
    let builds_init = Rc::clone(&memo_builds);

    let app = App::new(AppSpec::new(
        "FontScale",
        (360.0, 800.0),
        Probe::default,
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            let ts = cx.system_text_scale();
            s.seen_scale.set(ts);
            let builds = Rc::clone(&s.memo_builds);
            col().w_full().h_full().child(memo(
                "android-text-scale",
                0u8,
                move || {
                    builds.set(builds.get() + 1);
                    text("Hello").font(TextStyle::new(16.0 * ts, 400.0))
                },
            ))
        },
    ))
    .init(move || Probe {
        seen_scale: seen_init,
        memo_builds: builds_init,
    });

    let mut machine = State::default();
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Startup: RuneView.init pushes Configuration.fontScale = 2.0 before SurfaceCreated.
    drive(&mut machine, &mut stack, Event::TextScaleChanged(2.0));
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    let created = drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert!(has(&created, Effect::SetTextScale(2.0)));
    assert!(has(&created, Effect::ScheduleFrame));

    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(0.0);
    drive(&mut machine, &mut stack, frame_done());

    let core_200 = stack.top_runtime_core().expect("root runtime initialized");
    assert_eq!(core_200.system_text_scale(), 2.0);
    assert_eq!(seen_scale.get(), 2.0);
    assert_eq!(memo_builds.get(), 1);
    let (rect_200, _) = core_200
        .presented("android-text-scale")
        .expect("label presented at 200%");
    assert!(rect_200[3] > 0.0, "label height must be positive at 200%");

    // Live onConfigurationChanged: scale drops back to 1.0 -> invalidates memo and shrinks layout.
    let live_100 = drive(&mut machine, &mut stack, Event::TextScaleChanged(1.0));
    assert_eq!(live_100, [Effect::SetTextScale(1.0), Effect::ScheduleFrame]);
    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(1.0 / 60.0);
    drive(&mut machine, &mut stack, frame_done());

    let core_100 = stack.top_runtime_core().expect("root runtime after live update");
    assert_eq!(core_100.system_text_scale(), 1.0);
    assert_eq!(seen_scale.get(), 1.0);
    assert_eq!(memo_builds.get(), 2);
    let (rect_100, _) = core_100
        .presented("android-text-scale")
        .expect("label presented at 100%");
    assert!(rect_100[3] > 0.0, "label height must be positive at 100%");
    assert!(
        rect_200[3] > rect_100[3] * 1.5,
        "200% text scale must grow rendered text height significantly (got {:.2} vs {:.2})",
        rect_200[3],
        rect_100[3],
    );

    // Live update to 1.5 propagates to a newly opened stacked page via StackEnv.
    let live_150 = drive(&mut machine, &mut stack, Event::TextScaleChanged(1.5));
    assert_eq!(live_150, [Effect::SetTextScale(1.5), Effect::ScheduleFrame]);
    let secondary = App::new(AppSpec::new(
        "Details",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ));
    let handle = open_window(WindowSpec::from_app("details", secondary));
    assert!(stack.pump());
    assert_eq!(
        stack
            .top_runtime_core()
            .expect("secondary page runtime")
            .system_text_scale(),
        1.5,
    );
    handle.close();
    assert!(stack.pump());

    // Direct non-finite scale on PageStack sanitizes back to 1.0.
    stack.set_text_scale(f32::NAN);
    assert_eq!(stack.top_runtime_core().unwrap().system_text_scale(), 1.0);
}

#[test]
fn kotlin_host_forwards_configuration_font_scale_at_startup_and_live() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");

    let init_start = view_src.find("init {").expect("RuneView init block");
    let init_end = view_src[init_start..]
        .find("override fun onAttachedToWindow()")
        .expect("RuneView onAttachedToWindow");
    let init_body = &view_src[init_start..init_start + init_end];
    let native_init_pos = init_body.find("nativeInit(").expect("nativeInit in init");
    let sync_pos = init_body.find("syncTextScale()").expect("syncTextScale in init");
    assert!(
        native_init_pos < sync_pos,
        "syncTextScale() must run after nativeInit() so the host receives startup fontScale",
    );

    let cfg_start = view_src
        .find("override fun onConfigurationChanged(newConfig: Configuration)")
        .expect("RuneView onConfigurationChanged");
    let cfg_end = view_src[cfg_start..]
        .find("override fun getAccessibilityNodeProvider()")
        .expect("RuneView getAccessibilityNodeProvider");
    let cfg_slice = &view_src[cfg_start..cfg_start + cfg_end];
    assert!(
        cfg_slice.contains("syncTextScale(newConfig)"),
        "RuneView.onConfigurationChanged must forward newConfig.fontScale",
    );
    assert!(
        view_src.contains("private external fun nativeTextScale(fontScale: Float)"),
        "RuneView must declare nativeTextScale JNI bridge",
    );
    assert!(
        view_src.contains("fun onTextScaleChanged(fontScale: Float)"),
        "RuneView must expose onTextScaleChanged(fontScale: Float)",
    );

    let act_cfg_start = activity_src
        .find("override fun onConfigurationChanged(newConfig: Configuration)")
        .expect("RuneActivity onConfigurationChanged");
    let act_cfg_end = activity_src[act_cfg_start..]
        .find("protected open fun launchDocumentPicker(")
        .expect("RuneActivity launchDocumentPicker");
    let act_cfg_slice = &activity_src[act_cfg_start..act_cfg_start + act_cfg_end];
    assert!(
        act_cfg_slice.contains("runeView.onTextScaleChanged("),
        "RuneActivity.onConfigurationChanged must forward fontScale changes to RuneView",
    );
}
