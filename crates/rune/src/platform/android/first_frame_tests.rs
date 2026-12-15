//! Unit tests for Android `FirstFrameLatch` (one-shot first-frame notification and reset across
//! `DetachForConfigChange` -> `ReattachActivity`) and the Kotlin/JNI `RuneView.onFirstFrame` /
//! opt-in `RuneSplash` contract.

#[cfg(target_os = "android")]
use super::host::FirstFrameLatch;
#[cfg(not(target_os = "android"))]
use super::host_first_frame::FirstFrameLatch;
use super::machine::{self, Effect, Event, State};

#[test]
fn latch_ignores_missed_frames_fires_once_on_first_draw_and_resets_across_config_change() {
    let mut state = State::default();
    let mut latch = FirstFrameLatch::new();
    assert!(!latch.is_notified());

    // Bring lifecycle to an active attached surface.
    let _ = machine::step(
        &mut state,
        Event::SurfaceCreated { viewport: (1080, 2400), scale: 3.0 },
    );
    let _ = machine::step(&mut state, Event::Started);
    let _ = machine::step(&mut state, Event::Resumed);

    // Missed or skipped frames (`drew == false`) must never trip the first-frame latch.
    for _ in 0..3 {
        assert!(!latch.on_frame_outcome(false));
        assert!(!latch.is_notified());
    }

    // The first presented frame (`drew == true`) fires strictly once.
    assert!(latch.on_frame_outcome(true));
    assert!(latch.is_notified());
    assert!(!latch.on_frame_outcome(true));
    assert!(!latch.on_frame_outcome(false));
    assert!(latch.is_notified());

    // Configuration change detaches the Activity/RuneView and resets the latch for the recreated
    // RuneView so its `onFirstFrame` / opt-in splash never hangs waiting forever.
    let detach_effects = machine::step(&mut state, Event::DetachForConfigChange);
    assert!(detach_effects.iter().any(|e| matches!(e, Effect::DetachHost)));
    latch.reset();
    assert!(!latch.is_notified());

    let reattach_effects = machine::step(&mut state, Event::ReattachActivity);
    assert!(reattach_effects.is_empty());
    latch.reset();
    assert!(!latch.is_notified());

    // Recreated RuneView again ignores `drew == false`, fires once on first `drew == true`, and
    // stays latched on subsequent frames.
    assert!(!latch.on_frame_outcome(false));
    assert!(!latch.is_notified());
    assert!(latch.on_frame_outcome(true));
    assert!(latch.is_notified());
    assert!(!latch.on_frame_outcome(true));
}

#[test]
fn kotlin_and_jni_host_wire_on_first_frame_and_opt_in_splash_safely() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let splash_src = include_str!("../../../android/src/main/java/dev/rune/RuneSplash.kt");
    let host_mod_src = include_str!("host/mod.rs");
    let host_emit_src = include_str!("host/emit.rs");
    let host_jni_src = include_str!("host/jni.rs");
    let first_frame_src = include_str!("host/first_frame.rs");

    // 1. RuneView exposes `hasPresentedFirstFrame`, `onFirstFrame` (firing immediately if already
    // presented), and the JNI callback `onFirstFramePresented()`.
    assert!(view_src.contains("val hasPresentedFirstFrame: Boolean"));
    assert!(view_src.contains("var onFirstFrame: (() -> Unit)? = null"));
    assert!(view_src.contains("fun onFirstFramePresented()"));
    assert!(view_src.contains("mainHandler.post { onFirstFramePresented() }"));

    // 2. RuneActivity exposes `META_SPLASH`, opt-in `createSplashView(): View?` (default null),
    // keeps `setContentView(runeView)` on the no-splash path, wraps in `RuneSplash` when non-null,
    // and clears `runeView.onFirstFrame = null` in `onDestroy()`.
    assert!(activity_src.contains("const val META_SPLASH: String = \"dev.rune.splash\""));
    assert!(activity_src.contains("protected open fun createSplashView(): View?"));
    assert!(activity_src.contains("setContentView(runeView)"));
    assert!(activity_src.contains("RuneSplash.wrapWithSplash(this, runeView, splashView)"));
    assert!(
        activity_src.matches("runeView.onFirstFrame = null").count() >= 2,
        "RuneActivity.onDestroy must clear runeView.onFirstFrame in both config-change and destroy paths",
    );

    // 3. RuneSplash supports `"banner"` and `@drawable/...` resId inside a FrameLayout, 150 ms
    // fade out, instant removal when ANIMATOR_DURATION_SCALE == 0f, and removeView.
    assert!(splash_src.contains("const val FADE_DURATION_MS: Long = 150L"));
    assert!(splash_src.contains("const val VALUE_BANNER: String = \"banner\""));
    assert!(splash_src.contains("FrameLayout"));
    assert!(splash_src.contains("Settings.Global.ANIMATOR_DURATION_SCALE"));
    assert!(splash_src.contains("container.removeView(splashView)"));

    // 4. Rust host binds optional `onFirstFramePresented()V`, resets on reattach, and invokes JNI
    // strictly AFTER releasing the `HOST` RefCell borrow.
    assert!(first_frame_src.contains(r#"bridge::method_id(env, cls, c"onFirstFramePresented", c"()V")"#));
    assert!(host_mod_src.contains("first_frame::lookup_method(env, cls)"));
    assert!(host_mod_src.contains("self.first_frame.reset()"));
    assert!(host_jni_src.contains("host.reset_view_state_for_reattach()"));

    let host_borrow_end = host_emit_src
        .find("    if let Some(sync) = pending_exclude_from_capture")
        .expect("end of HOST.with borrow in host/emit.rs");
    let invoke_pos = host_emit_src
        .find("super::first_frame::invoke_first_frame_presented(env, pending_first_frame)")
        .expect("invoke_first_frame_presented call in host/emit.rs");
    assert!(
        invoke_pos > host_borrow_end,
        "onFirstFramePresented() MUST run strictly AFTER releasing the HOST RefCell borrow",
    );
}
