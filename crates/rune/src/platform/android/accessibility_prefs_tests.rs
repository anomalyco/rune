//! Host-side tests for Android system reduced-motion (`ANIMATOR_DURATION_SCALE` /
//! API 33+ `ValueAnimator.areAnimatorsEnabled`) and increased-contrast
//! (`high_text_contrast_enabled` / API 34+ `UiModeManager.getContrast()`):
//! lifecycle-machine replay/dedup, live toggle propagation into `Cx` and memos,
//! multi-page inheritance, clean reset, and Kotlin/JNI bridge wiring.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{App, AppSpec, Cx, El, Tx, WindowSpec, col, el, memo, open_window};

use super::machine::{Effect, Event, State, step};
use super::page::StackEnv;
use super::stack::PageStack;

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
            Effect::SetReducedMotion(reduced) => stack.set_reduced_motion(reduced),
            Effect::SetIncreasedContrast(increased) => stack.set_increased_contrast(increased),
            Effect::SetScreenReader(active) => stack.set_screen_reader(active),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            _ => {}
        }
    }
    effects
}

#[test]
fn reduced_motion_and_increased_contrast_replay_dedup_and_schedule_frames() {
    let mut s = State::default();
    assert!(!s.reduced_motion);
    assert!(!s.increased_contrast);

    // Default `false` emits nothing before any change.
    assert!(run(&mut s, Event::ReducedMotionChanged(false)).is_empty());
    assert!(run(&mut s, Event::IncreasedContrastChanged(false)).is_empty());

    // Arrival before SurfaceCreated stores state, emits Effect, and dedups repeats.
    assert_eq!(
        run(&mut s, Event::ReducedMotionChanged(true)),
        [Effect::SetReducedMotion(true)],
    );
    assert!(run(&mut s, Event::ReducedMotionChanged(true)).is_empty());
    assert_eq!(
        run(&mut s, Event::IncreasedContrastChanged(true)),
        [Effect::SetIncreasedContrast(true)],
    );
    assert!(run(&mut s, Event::IncreasedContrastChanged(true)).is_empty());

    // SurfaceCreated replays cached reduced_motion and increased_contrast.
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    let created = run(
        &mut s,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(has(&created, Effect::SetReducedMotion(true)));
    assert!(has(&created, Effect::SetIncreasedContrast(true)));

    // Finish the initial frame so live toggles schedule fresh frames.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done()).is_empty());

    assert_eq!(
        run(&mut s, Event::ReducedMotionChanged(false)),
        [Effect::SetReducedMotion(false), Effect::ScheduleFrame],
    );
    assert!(run(&mut s, Event::ReducedMotionChanged(false)).is_empty());
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done()).is_empty());

    assert_eq!(
        run(&mut s, Event::IncreasedContrastChanged(false)),
        [Effect::SetIncreasedContrast(false), Effect::ScheduleFrame],
    );
    assert!(run(&mut s, Event::IncreasedContrastChanged(false)).is_empty());
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done()).is_empty());

    // After Destroy, preference updates emit nothing.
    drop(run(&mut s, Event::Destroy));
    assert!(run(&mut s, Event::ReducedMotionChanged(true)).is_empty());
    assert!(run(&mut s, Event::IncreasedContrastChanged(true)).is_empty());
}

#[test]
fn android_stack_propagates_live_reduced_motion_and_increased_contrast_into_cx_and_resets() {
    drop(crate::windows::take_opened());
    let default_env = StackEnv::default();
    assert!(!default_env.reduced_motion);
    assert!(!default_env.increased_contrast);

    #[derive(Default)]
    struct Probe {
        seen_sys_motion: Rc<Cell<bool>>,
        seen_eff_motion: Rc<Cell<bool>>,
        seen_contrast: Rc<Cell<bool>>,
        memo_builds: Rc<Cell<usize>>,
    }

    let seen_sys_motion = Rc::new(Cell::new(false));
    let seen_eff_motion = Rc::new(Cell::new(false));
    let seen_contrast = Rc::new(Cell::new(false));
    let memo_builds = Rc::new(Cell::new(0));
    let init_sys_motion = Rc::clone(&seen_sys_motion);
    let init_eff_motion = Rc::clone(&seen_eff_motion);
    let init_contrast = Rc::clone(&seen_contrast);
    let init_builds = Rc::clone(&memo_builds);

    let app = App::new(AppSpec::new(
        "AccessibilityPrefs",
        (360.0, 800.0),
        Probe::default,
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            s.seen_sys_motion.set(cx.system_reduced_motion());
            s.seen_eff_motion.set(cx.is_reduced_motion());
            s.seen_contrast.set(cx.system_increased_contrast());
            let builds = Rc::clone(&s.memo_builds);
            col().w_full().h_full().child(memo("android-a11y-prefs", 0u8, move || {
                builds.set(builds.get() + 1);
                el().size(120.0, 40.0)
            }))
        },
    ))
    .init(move || Probe {
        seen_sys_motion: init_sys_motion,
        seen_eff_motion: init_eff_motion,
        seen_contrast: init_contrast,
        memo_builds: init_builds,
    });

    let mut machine = State::default();
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Seed both preferences on before SurfaceCreated (mirrors RuneView.init).
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ReducedMotionChanged(true)),
        [Effect::SetReducedMotion(true)],
    );
    assert_eq!(
        drive(&mut machine, &mut stack, Event::IncreasedContrastChanged(true)),
        [Effect::SetIncreasedContrast(true)],
    );
    drop(drive(&mut machine, &mut stack, Event::Started));
    drop(drive(&mut machine, &mut stack, Event::Resumed));
    let created = drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(has(&created, Effect::SetReducedMotion(true)));
    assert!(has(&created, Effect::SetIncreasedContrast(true)));

    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(0.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let core = stack.top_runtime_core().expect("root runtime initialized");
    assert!(core.host.system_reduced_motion());
    assert!(core.reduced_motion);
    assert!(core.system_increased_contrast());
    assert!(seen_sys_motion.get());
    assert!(seen_eff_motion.get());
    assert!(seen_contrast.get());
    assert_eq!(memo_builds.get(), 1);

    // Live toggle: reduced motion turns off while increased contrast stays on.
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ReducedMotionChanged(false)),
        [Effect::SetReducedMotion(false), Effect::ScheduleFrame],
    );
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(1.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let core = stack.top_runtime_core().expect("root runtime after motion reset");
    assert!(!core.host.system_reduced_motion());
    assert!(!core.reduced_motion);
    assert!(core.system_increased_contrast());
    assert!(!seen_sys_motion.get());
    assert!(!seen_eff_motion.get());
    assert!(seen_contrast.get());
    assert_eq!(memo_builds.get(), 2);

    // Live toggle: increased contrast turns off (clean reset of both flags).
    assert_eq!(
        drive(&mut machine, &mut stack, Event::IncreasedContrastChanged(false)),
        [Effect::SetIncreasedContrast(false), Effect::ScheduleFrame],
    );
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(2.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let core = stack.top_runtime_core().expect("root runtime after full reset");
    assert!(!core.host.system_reduced_motion());
    assert!(!core.reduced_motion);
    assert!(!core.system_increased_contrast());
    assert!(!seen_sys_motion.get());
    assert!(!seen_eff_motion.get());
    assert!(!seen_contrast.get());
    assert_eq!(memo_builds.get(), 3);

    // Live toggle back on propagates to newly opened stacked pages via StackEnv.
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ReducedMotionChanged(true)),
        [Effect::SetReducedMotion(true), Effect::ScheduleFrame],
    );
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(3.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));
    assert_eq!(
        drive(&mut machine, &mut stack, Event::IncreasedContrastChanged(true)),
        [Effect::SetIncreasedContrast(true), Effect::ScheduleFrame],
    );
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(4.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let secondary = App::new(AppSpec::new(
        "Details",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ));
    let handle = open_window(WindowSpec::from_app("details", secondary));
    assert!(stack.pump());
    let detail_core = stack.top_runtime_core().expect("secondary page runtime");
    assert!(detail_core.host.system_reduced_motion());
    assert!(detail_core.system_increased_contrast());
    handle.close();
    assert!(stack.pump());
}

#[test]
fn kotlin_and_jni_wire_android_reduced_motion_and_increased_contrast_without_leaks() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let jni_src = include_str!("host/jni.rs");

    // Startup seeding runs before nativeInit and syncs again after nativeInit/nativeReattach.
    let init_start = view_src.find("init {").expect("RuneView init block");
    let init_end = view_src[init_start..]
        .find("override fun onAttachedToWindow()")
        .expect("RuneView onAttachedToWindow");
    let init_body = &view_src[init_start..init_start + init_end];
    let first_sync = init_body
        .find("syncSystemAccessibility()")
        .expect("pre-init syncSystemAccessibility()");
    let native_init_pos = init_body.find("nativeInit(").expect("nativeInit in init");
    let last_sync = init_body
        .rfind("syncSystemAccessibility()")
        .expect("post-init syncSystemAccessibility()");
    assert!(
        first_sync < native_init_pos && native_init_pos < last_sync,
        "RuneView.init must seed accessibility preferences before nativeInit and resync after",
    );

    // API-guarded readers and live ContentObserver + UiModeManager.ContrastChangeListener +
    // AccessibilityManager.TouchExplorationStateChangeListener wiring.
    assert!(
        view_src.contains("Settings.Global.ANIMATOR_DURATION_SCALE")
            && view_src.contains("ValueAnimator.areAnimatorsEnabled()")
            && view_src.contains("high_text_contrast_enabled")
            && view_src.contains("UiModeManager::class.java")
            && view_src.contains("Build.VERSION.SDK_INT < 34")
            && view_src.contains("Build.VERSION.SDK_INT >= 34")
            && view_src.contains("addContrastChangeListener")
            && view_src.contains("removeContrastChangeListener")
            && view_src.contains("isTouchExplorationEnabled")
            && view_src.contains("addTouchExplorationStateChangeListener")
            && view_src.contains("removeTouchExplorationStateChangeListener")
            && view_src.contains("registerContentObserver")
            && view_src.contains("unregisterContentObserver"),
        "RuneView must read and observe reduced motion, increased contrast, and touch exploration",
    );

    // Attach/resume register and detach/teardown unregister cleanly (zero leaks).
    let attach_start = view_src
        .find("override fun onAttachedToWindow()")
        .expect("onAttachedToWindow");
    let attach_end = view_src[attach_start..]
        .find("override fun onDetachedFromWindow()")
        .expect("onDetachedFromWindow");
    let attach_slice = &view_src[attach_start..attach_start + attach_end];
    assert!(
        attach_slice.contains("registerAccessibilityObservers()")
            && attach_slice.contains("syncSystemAccessibility()"),
    );

    let detach_start = attach_start + attach_end;
    let detach_end = view_src[detach_start..]
        .find("override fun onConfigurationChanged(newConfig: Configuration)")
        .expect("onConfigurationChanged");
    let detach_slice = &view_src[detach_start..detach_start + detach_end];
    assert!(detach_slice.contains("unregisterAccessibilityObservers()"));

    let cfg_start = detach_start + detach_end;
    let cfg_end = view_src[cfg_start..]
        .find("override fun getAccessibilityNodeProvider()")
        .expect("getAccessibilityNodeProvider");
    let cfg_slice = &view_src[cfg_start..cfg_start + cfg_end];
    assert!(cfg_slice.contains("syncSystemAccessibility()"));

    let resume_start = view_src.find("fun onResume()").expect("onResume");
    let resume_end = view_src[resume_start..].find("fun onPause()").expect("onPause");
    let resume_slice = &view_src[resume_start..resume_start + resume_end];
    assert!(
        resume_slice.contains("registerAccessibilityObservers()")
            && resume_slice.contains("syncSystemAccessibility()"),
    );

    let teardown_start = view_src
        .find("private fun teardownViewCallbacks()")
        .expect("teardownViewCallbacks");
    let teardown_end = view_src[teardown_start..]
        .find("fun detachForConfigChange(): Long")
        .expect("detachForConfigChange");
    let teardown_slice = &view_src[teardown_start..teardown_start + teardown_end];
    assert!(teardown_slice.contains("unregisterAccessibilityObservers()"));

    // JNI registration, native_init seeding, and event dispatch match the Kotlin external signature.
    assert!(
        jni_src.contains("c\"nativeSystemAccessibility\", c\"(ZFZZZZFZ)V\"")
            && jni_src.contains("set_android_reduced_motion")
            && jni_src.contains("set_android_increased_contrast")
            && jni_src.contains("set_android_screen_reader")
            && jni_src.contains("system_screen_reader_active")
            && jni_src.contains("Event::ReducedMotionChanged")
            && jni_src.contains("Event::IncreasedContrastChanged")
            && jni_src.contains("Event::ScreenReaderChanged"),
        "host/jni.rs must register nativeSystemAccessibility and sync all accessibility preferences",
    );
}

#[test]
fn android_screen_reader_replays_dedups_and_propagates_to_cx_tx_and_stacked_pages() {
    drop(crate::windows::take_opened());
    let mut machine = State::default();
    assert!(!machine.screen_reader);
    assert!(!StackEnv::default().screen_reader);

    // Default `false` emits nothing before any change.
    assert!(run(&mut machine, Event::ScreenReaderChanged(false)).is_empty());

    #[derive(Default)]
    struct Probe {
        seen_cx: Rc<Cell<bool>>,
        seen_tx: Rc<Cell<bool>>,
        reader_builds: Rc<Cell<usize>>,
        sibling_builds: Rc<Cell<usize>>,
    }

    let seen_cx = Rc::new(Cell::new(false));
    let seen_tx = Rc::new(Cell::new(false));
    let reader_builds = Rc::new(Cell::new(0));
    let sibling_builds = Rc::new(Cell::new(0));
    let init_cx = Rc::clone(&seen_cx);
    let init_tx = Rc::clone(&seen_tx);
    let init_reader = Rc::clone(&reader_builds);
    let init_sibling = Rc::clone(&sibling_builds);

    let mut spec = AppSpec::new(
        "AndroidScreenReader",
        (360.0, 800.0),
        Probe::default,
        |s: &Probe, cx: &mut Cx<Probe>| -> El {
            let reader_cell = Rc::clone(&s.seen_cx);
            let reader_count = Rc::clone(&s.reader_builds);
            let sibling_count = Rc::clone(&s.sibling_builds);
            let cx_ref = &*cx;
            let reader_el = memo("sr-reader", 0u8, move || {
                reader_count.set(reader_count.get() + 1);
                reader_cell.set(cx_ref.system_screen_reader());
                el().size(120.0, 40.0)
            });
            let sibling_el = memo("sr-sibling", 0u8, move || {
                sibling_count.set(sibling_count.get() + 1);
                el().size(120.0, 40.0)
            });
            col().w_full().h_full().child(reader_el).child(sibling_el)
        },
    );
    spec.poll = Some(|s: &mut Probe, _: f64, tx: &mut Tx| {
        s.seen_tx.set(tx.system_screen_reader());
        false
    });
    let app = App::new(spec).init(move || Probe {
        seen_cx: init_cx,
        seen_tx: init_tx,
        reader_builds: init_reader,
        sibling_builds: init_sibling,
    });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Arrival before SurfaceCreated stores state, emits Effect, and dedups repeats.
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ScreenReaderChanged(true)),
        [Effect::SetScreenReader(true)],
    );
    assert!(drive(&mut machine, &mut stack, Event::ScreenReaderChanged(true)).is_empty());

    // SurfaceCreated replays cached screen_reader state.
    drop(drive(&mut machine, &mut stack, Event::Started));
    drop(drive(&mut machine, &mut stack, Event::Resumed));
    let created = drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(has(&created, Effect::SetScreenReader(true)));

    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(0.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let core = stack.top_runtime_core().expect("root runtime initialized");
    assert!(core.host.system_screen_reader);
    assert!(seen_cx.get());
    assert!(seen_tx.get());
    assert_eq!((reader_builds.get(), sibling_builds.get()), (1, 1));

    // Live toggle off schedules a frame, updates Cx and Tx, and rebuilds only the reader memo.
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ScreenReaderChanged(false)),
        [Effect::SetScreenReader(false), Effect::ScheduleFrame],
    );
    assert!(drive(&mut machine, &mut stack, Event::ScreenReaderChanged(false)).is_empty());
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(1.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));

    let core = stack.top_runtime_core().expect("root runtime after toggle off");
    assert!(!core.host.system_screen_reader);
    assert!(!seen_cx.get());
    assert!(!seen_tx.get());
    assert_eq!((reader_builds.get(), sibling_builds.get()), (2, 1));

    // Live toggle back on propagates to newly opened stacked pages via StackEnv.
    assert_eq!(
        drive(&mut machine, &mut stack, Event::ScreenReaderChanged(true)),
        [Effect::SetScreenReader(true), Effect::ScheduleFrame],
    );
    drop(drive(&mut machine, &mut stack, Event::Frame));
    stack.step_top_frame(2.0 / 60.0);
    drop(drive(&mut machine, &mut stack, frame_done()));
    assert!(seen_cx.get());
    assert!(seen_tx.get());
    assert_eq!((reader_builds.get(), sibling_builds.get()), (3, 1));

    let secondary = App::new(AppSpec::new(
        "Details",
        (360.0, 800.0),
        || (),
        |_, _| el().w_full().h_full(),
    ));
    let handle = open_window(WindowSpec::from_app("details", secondary));
    assert!(stack.pump());
    let detail_core = stack.top_runtime_core().expect("secondary page runtime");
    assert!(detail_core.host.system_screen_reader);
    handle.close();
    assert!(stack.pump());

    // After Destroy, screen-reader updates emit nothing.
    drop(run(&mut machine, Event::Destroy));
    assert!(run(&mut machine, Event::ScreenReaderChanged(false)).is_empty());
}
