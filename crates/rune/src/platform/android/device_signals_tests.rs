//! Host-runnable tests for opt-in `App::on_shake` / `App::on_screenshot` (`Runtime::shake`,
//! `Runtime::screenshot`, Android `machine` gating, `PageStack` subscription mask and topmost
//! dispatch, and Kotlin/JNI wiring invariants).

use std::sync::{Arc, Mutex};

use crate::{App, AppSpec, Env, WindowSpec, el};

use super::machine::{Effect, Event, State, step};
use super::stack::PageStack;

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

#[test]
fn runtime_shake_and_screenshot_are_opt_in_and_dispatch_when_registered() {
    #[derive(Default)]
    struct S {
        shakes: usize,
        screenshots: usize,
    }

    let spec = AppSpec::new("None", (200.0, 120.0), S::default, |_, _| el());
    let mut plain = App::new(spec).headless_runtime((200.0, 120.0), Env::default());
    plain.frame(0.0);
    assert!(!plain.shake());
    assert!(!plain.screenshot());
    assert_eq!((plain.state.shakes, plain.state.screenshots), (0, 0));

    let spec = AppSpec::new("Signals", (200.0, 120.0), S::default, |_, _| el());
    let mut rt = App::new(spec)
        .on_shake(|s, _| s.shakes += 1)
        .on_screenshot(|s, _| s.screenshots += 1)
        .headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert!(rt.shake());
    assert!(rt.screenshot());
    assert!(rt.shake());
    assert_eq!((rt.state.shakes, rt.state.screenshots), (2, 1));
    assert!(rt.core().commit.dirty);
}

#[test]
fn runtime_shake_and_screenshot_respect_panic_recovery() {
    let spec = AppSpec::new("Panic", (200.0, 120.0), || 0usize, |_, _| el());
    let mut rt = App::new(spec)
        .recover_panics(true)
        .on_shake(|_, _| panic!("shake boom"))
        .on_screenshot(|n, _| *n += 1)
        .headless_runtime((200.0, 120.0), Env::default());
    rt.frame(0.0);
    assert!(rt.shake());
    assert!(rt.core().is_panicked());
    // While latched in a caught panic, subsequent signals are suppressed.
    assert!(!rt.screenshot());
    assert_eq!(rt.state, 0);
}

#[test]
fn android_machine_gates_shake_on_resumed_and_screenshot_on_started() {
    let mut s = State::default();
    assert!(run(&mut s, Event::Shake).is_empty());
    assert!(run(&mut s, Event::Screenshot).is_empty());

    // Started (visible, not yet resumed): screenshot allowed, shake suppressed.
    let _ = run(&mut s, Event::Started);
    assert!(run(&mut s, Event::Shake).is_empty());
    assert_eq!(run(&mut s, Event::Screenshot), vec![Effect::Screenshot]);

    // Resumed: both allowed.
    let _ = run(&mut s, Event::Resumed);
    assert_eq!(run(&mut s, Event::Shake), vec![Effect::Shake]);
    assert_eq!(run(&mut s, Event::Screenshot), vec![Effect::Screenshot]);

    // Paused (still started): shake suppressed, screenshot still allowed (e.g. power menu).
    let _ = run(&mut s, Event::Paused);
    assert!(run(&mut s, Event::Shake).is_empty());
    assert_eq!(run(&mut s, Event::Screenshot), vec![Effect::Screenshot]);

    // Stopped: both suppressed.
    let _ = run(&mut s, Event::Stopped);
    assert!(run(&mut s, Event::Shake).is_empty());
    assert!(run(&mut s, Event::Screenshot).is_empty());

    // Detached for config change or destroyed: both suppressed.
    let _ = run(&mut s, Event::Started);
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::DetachForConfigChange);
    assert!(run(&mut s, Event::Shake).is_empty());
    assert!(run(&mut s, Event::Screenshot).is_empty());

    let _ = run(&mut s, Event::ReattachActivity);
    let _ = run(&mut s, Event::Started);
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::Destroy);
    assert!(run(&mut s, Event::Shake).is_empty());
    assert!(run(&mut s, Event::Screenshot).is_empty());
}

#[test]
fn page_stack_tracks_signal_mask_and_dispatches_to_topmost_subscriber() {
    let log: Arc<Mutex<Vec<&'static str>>> = Arc::new(Mutex::new(Vec::new()));

    // Unsubscribed app reports mask 0.
    let mut empty = PageStack::new(Arc::new(|| {}));
    empty.set_host_visible(true);
    empty.set_host_focused(true);
    let plain = App::new(AppSpec::new("Plain", (360.0, 800.0), || (), |_, _| el()));
    empty.set_initial(vec![WindowSpec::from_app("main", plain).into()]);
    assert_eq!(empty.device_signal_mask(), 0);
    assert!(!empty.dispatch_shake());
    assert!(!empty.dispatch_screenshot());

    // Root subscribes to shake + screenshot; verify mask before and after first frame.
    let l1 = Arc::clone(&log);
    let root = App::new(AppSpec::new(
        "Root",
        (360.0, 800.0),
        || Arc::new(Mutex::new(Vec::<&'static str>::new())),
        |_, _| el(),
    ))
    .init(move || l1)
    .on_shake(|l, _| l.lock().unwrap().push("root:shake"))
    .on_screenshot(|l, _| l.lock().unwrap().push("root:screenshot"));
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_viewport((360.0, 800.0), 2.0);
    stack.set_initial(vec![WindowSpec::from_app("root", root).into()]);
    // Mask is reported even before the first frame initializes the runtime.
    assert_eq!(stack.device_signal_mask(), 0b11);
    stack.step_top_frame(0.0);
    assert_eq!(stack.device_signal_mask(), 0b11);

    assert!(stack.dispatch_shake());
    assert!(stack.dispatch_screenshot());
    assert_eq!(*log.lock().unwrap(), vec!["root:shake", "root:screenshot"]);

    // Shake-only mask is 0b01; screenshot-only mask is 0b10.
    let mut shake_only = PageStack::new(Arc::new(|| {}));
    shake_only.set_initial(vec![WindowSpec::from_app(
        "s",
        App::new(AppSpec::new("S", (360.0, 800.0), || (), |_, _| el())).on_shake(|_, _| {}),
    )
    .into()]);
    assert_eq!(shake_only.device_signal_mask(), 0b01);

    let mut shot_only = PageStack::new(Arc::new(|| {}));
    shot_only.set_initial(vec![WindowSpec::from_app(
        "c",
        App::new(AppSpec::new("C", (360.0, 800.0), || (), |_, _| el())).on_screenshot(|_, _| {}),
    )
    .into()]);
    assert_eq!(shot_only.device_signal_mask(), 0b10);
}

#[test]
fn android_kotlin_and_jni_device_signal_guards_are_wired() {
    let signals_kt = include_str!("../../../android/src/main/java/dev/rune/RuneDeviceSignals.kt");
    assert!(signals_kt.contains("Build.VERSION.SDK_INT < 34"));
    assert!(signals_kt.contains("android.permission.DETECT_SCREEN_CAPTURE"));
    assert!(signals_kt.contains("checkSelfPermission(PERMISSION_DETECT_SCREEN_CAPTURE)"));
    assert!(signals_kt.contains("registerScreenCaptureCallback"));
    assert!(signals_kt.contains("unregisterScreenCaptureCallback"));
    assert!(signals_kt.contains("SensorManager.SENSOR_DELAY_UI"));
    assert!(signals_kt.contains("unregisterListener(listener)"));

    let view_kt = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    assert!(view_kt.contains("fun setDeviceSignalMask(mask: Int)"));
    assert!(view_kt.contains("deviceSignals.onStart()"));
    assert!(view_kt.contains("deviceSignals.onResume()"));
    assert!(view_kt.contains("deviceSignals.onPause()"));
    assert!(view_kt.contains("deviceSignals.onStop()"));
    assert!(view_kt.contains("deviceSignals.teardown()"));
    assert!(view_kt.contains("private external fun nativeShake()"));
    assert!(view_kt.contains("private external fun nativeScreenshot()"));

    let host_mod = include_str!("host/mod.rs");
    assert!(host_mod.contains("self.device_signal_mask = 0;"));
    let signals_rs = include_str!("host/signals.rs");
    assert!(signals_rs.contains(r#"c"setDeviceSignalMask", c"(I)V""#));
    assert!(signals_rs.contains(r#"c"nativeShake", c"()V""#));
    assert!(signals_rs.contains(r#"c"nativeScreenshot", c"()V""#));
}
