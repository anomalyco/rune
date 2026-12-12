use super::{Effect, Event, ImeAnimationEvent, State, step};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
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

fn attached_idle_state() -> State {
    let mut s = State::default();
    drop(run(&mut s, Event::Started));
    drop(run(&mut s, Event::Resumed));
    drop(run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    ));
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    drop(run(
        &mut s,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 0,
            scale: 3.0,
        },
    ));
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    s
}

#[test]
fn ime_animation_start_suppresses_apply_window_insets_jump_while_keeping_safe_area_live() {
    let mut s = attached_idle_state();
    assert!(!s.ime_inset_anim.is_active());
    assert_eq!(s.safe_area, [32.0, 0.0, 24.0, 0.0]);
    assert_eq!(s.keyboard_inset, 0.0);

    // onPrepare / onStart marks an IME animation active without changing keyboard_inset.
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 0.0);

    // onApplyWindowInsets arrives between onPrepare and onStart with the final 900 px (300 dp)
    // end-state IME inset; it must be deferred instead of snapping keyboard_inset up front.
    assert!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert_eq!(s.keyboard_inset, 0.0);

    // Safe-area updates (status/nav bar or cutout changes) still apply immediately mid-animation.
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [120, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        ),
        [Effect::SetSafeArea([40.0, 0.0, 24.0, 0.0]), Effect::ScheduleFrame]
    );
    assert_eq!(s.safe_area, [40.0, 0.0, 24.0, 0.0]);
    assert_eq!(s.keyboard_inset, 0.0);
}

#[test]
fn ime_animation_progress_emits_monotonic_and_clamped_logical_insets() {
    let mut s = attached_idle_state();
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );

    // Negative and zero pixel values clamp to 0.0 dp and emit nothing when unchanged.
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: -24,
                scale: 3.0,
            }),
        )
        .is_empty()
    );
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 0,
                scale: 3.0,
            }),
        )
        .is_empty()
    );

    let mut emitted = Vec::new();
    for (px, expected_dp) in [(150, 50.0), (450, 150.0), (750, 250.0), (900, 300.0)] {
        let fx = run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: px,
                scale: 3.0,
            }),
        );
        assert_eq!(fx, [Effect::SetKeyboardInset(expected_dp), Effect::ScheduleFrame]);
        assert!(!fx.iter().any(|eff| matches!(eff, Effect::ResizeSurface { .. })));
        assert_eq!(s.safe_area, [32.0, 0.0, 24.0, 0.0]);
        assert_eq!(s.keyboard_inset, expected_dp);
        emitted.push(s.keyboard_inset);

        // Duplicate identical sample emits nothing.
        assert!(
            run(
                &mut s,
                Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                    keyboard_px: px,
                    scale: 3.0,
                }),
            )
            .is_empty()
        );
        drop(run(&mut s, Event::Frame));
        drop(run(&mut s, frame_done()));
    }
    assert_eq!(emitted, [50.0, 150.0, 250.0, 300.0]);

    // Ending when already at the settled height is a clean no-op and clears active tracking.
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        )
        .is_empty()
    );
    assert!(!s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 300.0);

    // Non-finite or non-positive scales fall back safely to 1.0 and clamp negatives to 0.0.
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 120,
                scale: f32::NAN,
            }),
        ),
        [Effect::SetKeyboardInset(120.0), Effect::ScheduleFrame]
    );
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: -50,
                scale: 0.0,
            }),
        ),
        [Effect::SetKeyboardInset(0.0), Effect::ScheduleFrame]
    );
}

#[test]
fn ime_animation_end_reconciles_short_progress_cancelled_and_zero_frame_animations() {
    // 1. Progress stops slightly short of the settled target -> End reconciles cleanly.
    let mut s = attached_idle_state();
    drop(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)));
    drop(run(
        &mut s,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 900,
            scale: 3.0,
        },
    ));
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 840,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(280.0), Effect::ScheduleFrame]
    );
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]
    );
    assert!(!s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 300.0);

    // 2. Cancelled mid-show with explicit settled 0 px -> never sticks at intermediate height.
    let mut cancelled = attached_idle_state();
    drop(run(&mut cancelled, Event::ImeInsetAnimation(ImeAnimationEvent::Start)));
    drop(run(
        &mut cancelled,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 900,
            scale: 3.0,
        },
    ));
    drop(run(
        &mut cancelled,
        Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
            keyboard_px: 360,
            scale: 3.0,
        }),
    ));
    drop(run(&mut cancelled, Event::Frame));
    drop(run(&mut cancelled, frame_done()));
    assert_eq!(cancelled.keyboard_inset, 120.0);
    assert_eq!(
        run(
            &mut cancelled,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: Some(0),
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(0.0), Effect::ScheduleFrame]
    );
    assert!(!cancelled.ime_inset_anim.is_active());
    assert_eq!(cancelled.keyboard_inset, 0.0);

    // 3. Zero-frame animation (e.g. animator duration scale 0) skips Progress -> End applies target.
    let mut instant = attached_idle_state();
    drop(run(&mut instant, Event::ImeInsetAnimation(ImeAnimationEvent::Start)));
    drop(run(
        &mut instant,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 900,
            scale: 3.0,
        },
    ));
    assert_eq!(instant.keyboard_inset, 0.0);
    assert_eq!(
        run(
            &mut instant,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]
    );
    assert_eq!(instant.keyboard_inset, 300.0);
}

#[test]
fn ime_animation_interrupted_show_to_hide_reversal_never_snaps_or_sticks() {
    let mut s = attached_idle_state();

    // Show animation starts and reaches halfway (150 dp of 300 dp).
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 450,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(150.0), Effect::ScheduleFrame]
    );
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));

    // Mid-show, keyboard is dismissed: overlapping hide animation prepares before show ends.
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 0,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    // Old show animation ends while hide animation is still active -> must NOT snap to 0.0!
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        )
        .is_empty()
    );
    assert!(s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 150.0);

    // Hide animation slides smoothly down toward 0.
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 300,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(100.0), Effect::ScheduleFrame]
    );
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 90,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(30.0), Effect::ScheduleFrame]
    );
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));

    // Final hide animation ends before a 0 px Progress tick -> reconciles cleanly to 0.0!
    assert_eq!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(0.0), Effect::ScheduleFrame]
    );
    assert!(!s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 0.0);

    // Non-animated insets dispatch (API < 30 or settled resize) resumes applying immediately.
    drop(run(&mut s, Event::Frame));
    drop(run(&mut s, frame_done()));
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 600,
                scale: 3.0,
            },
        ),
        [Effect::SetKeyboardInset(200.0), Effect::ScheduleFrame]
    );
    assert_eq!(s.keyboard_inset, 200.0);
}

#[test]
fn ime_animation_resets_on_config_change_detach_and_tolerates_stray_end() {
    let mut s = attached_idle_state();

    // Stray End with no active animation never underflows.
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        )
        .is_empty()
    );
    assert!(!s.ime_inset_anim.is_active());

    // Start animation, then detach for an Activity configuration change before onEnd arrives.
    drop(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)));
    drop(run(
        &mut s,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 900,
            scale: 3.0,
        },
    ));
    drop(run(
        &mut s,
        Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
            keyboard_px: 450,
            scale: 3.0,
        }),
    ));
    assert!(s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 150.0);

    drop(run(&mut s, Event::DetachForConfigChange));
    assert!(!s.ime_inset_anim.is_active());

    // Recreated RuneView reattaches and receives fresh settled InsetsChanged -> applies right away.
    drop(run(&mut s, Event::ReattachActivity));
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 0,
                scale: 3.0,
            },
        ),
        [Effect::SetKeyboardInset(0.0)]
    );
    assert_eq!(s.keyboard_inset, 0.0);

    // Destroyed host ignores further IME animation callbacks.
    drop(run(&mut s, Event::Destroy));
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(
        run(
            &mut s,
            Event::ImeInsetAnimation(ImeAnimationEvent::Progress {
                keyboard_px: 300,
                scale: 3.0,
            }),
        )
        .is_empty()
    );
}

#[test]
fn ime_animation_cancelled_before_start_never_leaks_or_suppresses_settled_insets() {
    // 1. Android API 30 quirk: onPrepare followed by end-state onApplyWindowInsets, then
    // cancelled before onStart (delivering neither onStart nor onEnd). active_count must remain 0
    // and subsequent settled InsetsChanged updates must apply immediately.
    let mut s = attached_idle_state();
    assert!(run(&mut s, Event::ImeInsetAnimation(ImeAnimationEvent::Prepare)).is_empty());
    assert!(!s.ime_inset_anim.is_active());
    assert!(s.ime_inset_anim.is_prepared());

    // Single in-between InsetsChanged is deferred once so normal animations never snap up front.
    assert!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert!(!s.ime_inset_anim.is_active());
    assert!(!s.ime_inset_anim.is_prepared());
    assert_eq!(s.keyboard_inset, 0.0);

    // No onStart and no onEnd arrive; a subsequent settled InsetsChanged must NOT be suppressed.
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 600,
                scale: 3.0,
            },
        ),
        [Effect::SetKeyboardInset(200.0), Effect::ScheduleFrame]
    );
    assert!(!s.ime_inset_anim.is_active());
    assert_eq!(s.keyboard_inset, 200.0);

    // 2. When the single-frame fallback cancels a prepared animation after an in-between
    // InsetsChanged with no subsequent InsetsChanged, CancelPrepare reconciles the deferred inset.
    let mut deferred = attached_idle_state();
    assert!(run(&mut deferred, Event::ImeInsetAnimation(ImeAnimationEvent::Prepare)).is_empty());
    assert!(
        run(
            &mut deferred,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert_eq!(
        run(&mut deferred, Event::ImeInsetAnimation(ImeAnimationEvent::CancelPrepare)),
        [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]
    );
    assert!(!deferred.ime_inset_anim.is_active());
    assert!(!deferred.ime_inset_anim.is_prepared());
    assert_eq!(deferred.keyboard_inset, 300.0);

    // 3. Cancelled pre-start with no intermediate InsetsChanged: CancelPrepare clears `prepared`
    // so the very next settled InsetsChanged applies immediately instead of being deferred.
    let mut no_insets = attached_idle_state();
    assert!(run(&mut no_insets, Event::ImeInsetAnimation(ImeAnimationEvent::Prepare)).is_empty());
    assert!(no_insets.ime_inset_anim.is_prepared());
    assert!(
        run(&mut no_insets, Event::ImeInsetAnimation(ImeAnimationEvent::CancelPrepare)).is_empty()
    );
    assert!(!no_insets.ime_inset_anim.is_active());
    assert!(!no_insets.ime_inset_anim.is_prepared());
    assert_eq!(
        run(
            &mut no_insets,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 600,
                scale: 3.0,
            },
        ),
        [Effect::SetKeyboardInset(200.0), Effect::ScheduleFrame]
    );
    assert_eq!(no_insets.keyboard_inset, 200.0);

    // 4. Normal Prepare -> InsetsChanged -> Start -> End still preserves deferred reconciliation.
    let mut normal = attached_idle_state();
    assert!(run(&mut normal, Event::ImeInsetAnimation(ImeAnimationEvent::Prepare)).is_empty());
    assert!(
        run(
            &mut normal,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert!(run(&mut normal, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(normal.ime_inset_anim.is_active());
    assert_eq!(normal.keyboard_inset, 0.0);
    assert_eq!(
        run(
            &mut normal,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]
    );
    assert!(!normal.ime_inset_anim.is_active());
    assert_eq!(normal.keyboard_inset, 300.0);

    // 5. CancelPrepare while another started animation is still running does not prematurely snap.
    let mut overlapping = attached_idle_state();
    assert!(run(&mut overlapping, Event::ImeInsetAnimation(ImeAnimationEvent::Start)).is_empty());
    assert!(
        run(
            &mut overlapping,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert!(run(&mut overlapping, Event::ImeInsetAnimation(ImeAnimationEvent::Prepare)).is_empty());
    assert!(
        run(&mut overlapping, Event::ImeInsetAnimation(ImeAnimationEvent::CancelPrepare)).is_empty()
    );
    assert!(overlapping.ime_inset_anim.is_active());
    assert!(!overlapping.ime_inset_anim.is_prepared());
    assert_eq!(overlapping.keyboard_inset, 0.0);
    assert_eq!(
        run(
            &mut overlapping,
            Event::ImeInsetAnimation(ImeAnimationEvent::End {
                settled_keyboard_px: None,
                scale: 3.0,
            }),
        ),
        [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]
    );
    assert!(!overlapping.ime_inset_anim.is_active());
    assert_eq!(overlapping.keyboard_inset, 300.0);
}

#[test]
fn rune_view_and_jni_wire_api_30_window_insets_animation_callback_with_fallback() {
    let view_src = include_str!("../../../../android/src/main/java/dev/rune/RuneView.kt");
    let host_insets_src = include_str!("../host/insets.rs");
    let host_jni_src = include_str!("../host/jni.rs");

    assert!(
        view_src.contains("import android.view.WindowInsetsAnimation")
            && view_src.contains("installWindowInsetsAnimationCallback()")
            && view_src.contains("if (Build.VERSION.SDK_INT < 30) return")
            && view_src.contains("WindowInsetsAnimation.Callback(DISPATCH_MODE_CONTINUE_ON_SUBTREE)")
            && view_src.contains("override fun onPrepare(animation: WindowInsetsAnimation)")
            && view_src.contains("override fun onStart(")
            && view_src.contains("override fun onProgress(")
            && view_src.contains("override fun onEnd(animation: WindowInsetsAnimation)")
            && view_src.contains("WindowInsets.Type.ime()")
            && view_src.contains("setWindowInsetsAnimationCallback(null)")
            && view_src.contains("private external fun nativeImeAnimationPrepare()")
            && view_src.contains("private external fun nativeImeAnimationCancelPrepare()")
            && view_src.contains("private external fun nativeImeAnimationStart()")
            && view_src.contains("private external fun nativeImeAnimationProgress(imeBottom: Int, density: Float)")
            && view_src.contains("private external fun nativeImeAnimationEnd(settledImeBottom: Int, density: Float)"),
        "RuneView must wire API 30+ WindowInsetsAnimation.Callback with clean API < 30 fallback and teardown",
    );

    let on_prepare_start = view_src
        .find("override fun onPrepare(animation: WindowInsetsAnimation)")
        .expect("RuneView must override onPrepare");
    let on_start_pos = view_src[on_prepare_start..]
        .find("override fun onStart(")
        .expect("RuneView must override onStart after onPrepare");
    let on_prepare_body = &view_src[on_prepare_start..on_prepare_start + on_start_pos];
    assert!(
        !on_prepare_body.contains("activeImeAnimations.add")
            && !on_prepare_body.contains("nativeImeAnimationStart()")
            && on_prepare_body.contains("nativeImeAnimationPrepare()"),
        "onPrepare must not register activeImeAnimations or call nativeImeAnimationStart (API 30 pre-start cancel delivers no onEnd)",
    );

    assert!(
        host_jni_src.contains("super::insets::native_methods()")
            && host_insets_src.contains("c\"nativeImeAnimationPrepare\"")
            && host_insets_src.contains("c\"nativeImeAnimationCancelPrepare\"")
            && host_insets_src.contains("c\"nativeImeAnimationStart\"")
            && host_insets_src.contains("c\"nativeImeAnimationProgress\"")
            && host_insets_src.contains("c\"nativeImeAnimationEnd\""),
        "Android JNI bridge must register all five IME animation native methods",
    );
}
