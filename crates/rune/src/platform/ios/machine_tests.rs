use crate::machine::Attempt;
use crate::{Color, SystemAccent, TouchPhase};

use super::machine::{
    self, Effect, Event, LinkState, State, Surface, keep_link_wake_threshold_secs,
};
use super::pacing::DEFAULT_REFRESH_PERIOD_SECS;
use super::touch::{
    UI_TOUCH_PHASE_BEGAN, UI_TOUCH_PHASE_ENDED, UI_TOUCH_PHASE_MOVED, UI_TOUCH_PHASE_STATIONARY,
};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

#[test]
fn attach_starts_display_link_and_idle_frame_stops_it_for_zero_cpu_rest() {
    let mut s = State::default();

    let fx = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
    assert_eq!(
        fx,
        vec![
            Effect::AttachSurface { viewport: (393.0, 852.0), scale: 3.0 },
            Effect::SetDark(true),
            Effect::SetAccent(SystemAccent::DEFAULT),
            Effect::SetReduceMotion(false),
            Effect::SetIncreasedContrast(false),
            Effect::SetReducedTransparency(false),
            Effect::SetBoldText(false),
            Effect::SetButtonShapes(false),
            Effect::SetDifferentiateWithoutColor(false),
            Effect::SetInvertColors(false),
            Effect::SetTextScale(1.0),
            Effect::SetLargeContentViewerEnabled(false),
            Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0]),
            Effect::SetKeyboardInset(0.0),
            Effect::SetVisible(true),
            Effect::SetActive(true),
            Effect::StartDisplayLink,
        ]
    );
    assert_eq!(s.link, LinkState::Running);

    assert_eq!(
        collect(&mut s, Event::display_link_tick(Some(12.008))),
        vec![Effect::DrawFrame { target_timestamp: Some(12.008) }]
    );
    assert_eq!(
        collect(&mut s, Event::display_link_tick(None)),
        vec![Effect::DrawFrame { target_timestamp: None }]
    );

    // While animating, display link stays running with no redundant StartDisplayLink.
    assert!(
        collect(&mut s, Event::frame_done(true, None)).is_empty()
    );
    assert_eq!(s.link, LinkState::Running);

    // Once settled, display link pauses immediately for 0% CPU at rest.
    assert_eq!(
        collect(&mut s, Event::frame_done(false, None)),
        vec![Effect::StopDisplayLink]
    );
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn background_stops_display_link_cancels_touches_trims_memory_and_foreground_resumes() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: false,
            safe_area: [47.0, 0.0, 34.0, 0.0],
        },
    );
    let _ = collect(
        &mut s,
        Event::Touch {
            id: 7,
            raw_phase: UI_TOUCH_PHASE_BEGAN,
            x: 100.0,
            y: 200.0,
            time_secs: 1.5,
            telemetry: Default::default(),
        },
    );

    // Entering background MUST cancel active touches, stop CADisplayLink, notify hooks, and trim caches.
    let bg = collect(&mut s, Event::Backgrounded);
    assert_eq!(
        bg,
        vec![
            Effect::Touch {
                id: 7,
                phase: TouchPhase::Cancelled,
                x: 0.0,
                y: 0.0,
                time_secs: 0.0,
                telemetry: crate::el::PointerTelemetry::touch(7, None),
            },
            Effect::StopDisplayLink,
            Effect::SetActive(false),
            Effect::SetVisible(false),
            Effect::TrimMemory {
                all: true,
                memory_warning: false,
            },
        ]
    );
    assert!(!s.can_draw());
    assert_eq!(s.link, LinkState::Stopped);

    // A stray display-link tick, wake, or scroll-to-top while backgrounded must never draw or start the link.
    assert!(collect(&mut s, Event::display_link_tick(Some(1.516))).is_empty());
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(collect(&mut s, Event::ScrollToTop).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    // Returning to foreground restores visibility and starts the display link again.
    assert_eq!(
        collect(&mut s, Event::Foregrounded),
        vec![Effect::SetVisible(true), Effect::StartDisplayLink]
    );
    assert_eq!(s.link, LinkState::Running);

    // Becoming active restores focus without restarting an already running link.
    assert_eq!(collect(&mut s, Event::BecomeActive), vec![Effect::SetActive(true)]);
}

#[test]
fn resign_active_and_become_active_toggle_focus_without_stopping_foreground_link() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(s.active);

    assert_eq!(collect(&mut s, Event::ResignActive), vec![Effect::SetActive(false)]);
    assert!(!s.active);
    assert!(s.can_draw());
    assert!(collect(&mut s, Event::ResignActive).is_empty());

    assert_eq!(collect(&mut s, Event::BecomeActive), vec![Effect::SetActive(true)]);
    assert!(s.active);
    assert!(collect(&mut s, Event::BecomeActive).is_empty());
}

#[test]
fn memory_warning_trims_caches_in_foreground_and_background_without_starting_background_link() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    assert_eq!(
        collect(&mut s, Event::MemoryWarning),
        vec![Effect::TrimMemory {
            all: true,
            memory_warning: true,
        }]
    );

    let _ = collect(&mut s, Event::Backgrounded);
    assert_eq!(
        collect(&mut s, Event::MemoryWarning),
        vec![Effect::TrimMemory {
            all: true,
            memory_warning: true,
        }]
    );
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn tint_reduce_motion_and_dynamic_type_persist_before_attach_and_deduplicate_after() {
    let mut s = State::default();
    let purple = SystemAccent::new(
        Color { r: 0.6, g: 0.2, b: 0.9, a: 1.0 },
        Color { r: 0.7, g: 0.3, b: 1.0, a: 1.0 },
    );

    // Events arriving before WindowAttached update state without emitting premature effects.
    assert!(collect(&mut s, Event::TintChanged(purple)).is_empty());
    assert!(collect(&mut s, Event::ReduceMotionChanged(true)).is_empty());
    assert!(collect(&mut s, Event::IncreasedContrastChanged(true)).is_empty());
    for ev in [Event::ReducedTransparencyChanged(true), Event::BoldTextChanged(true), Event::ButtonShapesChanged(true), Event::DifferentiateWithoutColorChanged(true), Event::InvertColorsChanged(true)] {
        assert!(collect(&mut s, ev).is_empty());
    }
    assert!(collect(&mut s, Event::TextScaleChanged(1.5)).is_empty());

    let fx = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(fx.contains(&Effect::SetAccent(purple)));
    assert!(fx.contains(&Effect::SetReduceMotion(true)));
    assert!(fx.contains(&Effect::SetIncreasedContrast(true)));
    for eff in [Effect::SetReducedTransparency(true), Effect::SetBoldText(true), Effect::SetButtonShapes(true), Effect::SetDifferentiateWithoutColor(true), Effect::SetInvertColors(true)] {
        assert!(fx.contains(&eff));
    }
    assert!(fx.contains(&Effect::SetTextScale(1.5)));

    let _ = collect(&mut s, Event::frame_done(false, None));
    assert_eq!(s.link, LinkState::Stopped);

    // Repeating identical values is a no-op.
    assert!(collect(&mut s, Event::TintChanged(purple)).is_empty());
    assert!(collect(&mut s, Event::ReduceMotionChanged(true)).is_empty());
    assert!(collect(&mut s, Event::IncreasedContrastChanged(true)).is_empty());
    for ev in [Event::ReducedTransparencyChanged(true), Event::BoldTextChanged(true), Event::ButtonShapesChanged(true), Event::DifferentiateWithoutColorChanged(true), Event::InvertColorsChanged(true)] {
        assert!(collect(&mut s, ev).is_empty());
    }
    assert!(collect(&mut s, Event::TextScaleChanged(1.5)).is_empty());

    // Changing any preference updates and wakes the display link.
    assert_eq!(
        collect(&mut s, Event::ReduceMotionChanged(false)),
        vec![Effect::SetReduceMotion(false), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    assert_eq!(
        collect(&mut s, Event::IncreasedContrastChanged(false)),
        vec![Effect::SetIncreasedContrast(false), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    assert_eq!(
        collect(&mut s, Event::ReducedTransparencyChanged(false)),
        vec![Effect::SetReducedTransparency(false), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    for (ev, eff) in [(Event::BoldTextChanged(false), Effect::SetBoldText(false)), (Event::ButtonShapesChanged(false), Effect::SetButtonShapes(false)), (Event::DifferentiateWithoutColorChanged(false), Effect::SetDifferentiateWithoutColor(false)), (Event::InvertColorsChanged(false), Effect::SetInvertColors(false))] {
        assert_eq!(collect(&mut s, ev), vec![eff, Effect::StartDisplayLink]);
        assert!(collect(&mut s, Event::frame_done(false, None)).contains(&Effect::StopDisplayLink));
    }

    assert_eq!(
        collect(&mut s, Event::TextScaleChanged(2.0)),
        vec![Effect::SetTextScale(2.0), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    assert_eq!(
        collect(&mut s, Event::TintChanged(SystemAccent::DEFAULT)),
        vec![Effect::SetAccent(SystemAccent::DEFAULT), Effect::StartDisplayLink]
    );
}

#[test]
fn scroll_to_top_emits_only_when_attached_and_foreground() {
    let mut s = State::default();
    assert!(collect(&mut s, Event::ScrollToTop).is_empty());

    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert_eq!(collect(&mut s, Event::ScrollToTop), vec![Effect::ScrollToTop]);

    let _ = collect(&mut s, Event::Backgrounded);
    assert!(collect(&mut s, Event::ScrollToTop).is_empty());
}

#[test]
fn timed_wake_uses_attempt_token_and_ignores_stale_timers() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 2.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );

    let fx = collect(&mut s, Event::frame_done(false, Some(0.5)));
    assert_eq!(s.link, LinkState::Stopped);
    let attempt1 = match fx.as_slice() {
        [Effect::StopDisplayLink, Effect::ScheduleWakeAfter { attempt, secs }] => {
            assert_eq!(*secs, 0.5);
            *attempt
        }
        other => panic!("unexpected effects: {other:?}"),
    };

    // An immediate wake supersedes the timer.
    assert_eq!(collect(&mut s, Event::Wake), vec![Effect::StartDisplayLink]);
    assert_eq!(
        collect(&mut s, Event::frame_done(false, None)),
        vec![Effect::StopDisplayLink]
    );

    // The old timer firing later must be ignored.
    assert!(collect(&mut s, Event::WakeTimer(attempt1)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    // A fresh timer fires when its matching attempt arrives.
    let fx2 = collect(&mut s, Event::frame_done(false, Some(0.25)));
    let attempt2 = match fx2.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_ne!(attempt1, attempt2);
    assert!(collect(&mut s, Event::WakeTimer(Attempt(9999))).is_empty());
    assert_eq!(collect(&mut s, Event::WakeTimer(attempt2)), vec![Effect::DrawFrame { target_timestamp: None }]);
}

#[test]
fn zero_bounds_on_attach_defers_surface_until_layout_subviews() {
    let mut s = State::default();
    let fx = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (0.0, 0.0),
            scale: 3.0,
            dark: false,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
    assert!(fx.is_empty(), "must not attach a 0x0 Metal layer");
    assert_eq!(s.surface, Surface::Detached);
    assert!(!s.can_draw());

    // First real layoutSubviews attaches the Metal layer with stored dark/safe-area state.
    let fx = collect(
        &mut s,
        Event::LayoutChanged {
            viewport: (393.0, 852.0),
            scale: 3.0,
        },
    );
    assert_eq!(
        fx,
        vec![
            Effect::AttachSurface { viewport: (393.0, 852.0), scale: 3.0 },
            Effect::SetDark(false),
            Effect::SetAccent(SystemAccent::DEFAULT),
            Effect::SetReduceMotion(false),
            Effect::SetIncreasedContrast(false),
            Effect::SetReducedTransparency(false),
            Effect::SetBoldText(false),
            Effect::SetButtonShapes(false),
            Effect::SetDifferentiateWithoutColor(false),
            Effect::SetInvertColors(false),
            Effect::SetTextScale(1.0),
            Effect::SetLargeContentViewerEnabled(false),
            Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0]),
            Effect::SetKeyboardInset(0.0),
            Effect::SetVisible(true),
            Effect::SetActive(true),
            Effect::StartDisplayLink,
        ]
    );
    assert!(s.can_draw());

    // Rotation changes viewport and triggers ResizeSurface.
    let _ = collect(&mut s, Event::frame_done(false, None));
    let rot = collect(
        &mut s,
        Event::LayoutChanged {
            viewport: (852.0, 393.0),
            scale: 3.0,
        },
    );
    assert_eq!(
        rot,
        vec![
            Effect::ResizeSurface { viewport: (852.0, 393.0), scale: 3.0 },
            Effect::StartDisplayLink,
        ]
    );

    // Identical layout does not emit a redundant resize or wake when settled.
    let _ = collect(&mut s, Event::frame_done(false, None));
    assert!(
        collect(
            &mut s,
            Event::LayoutChanged {
                viewport: (852.0, 393.0),
                scale: 3.0,
            }
        )
        .is_empty()
    );
}

#[test]
fn safe_area_keyboard_and_dark_mode_deduplicate_and_wake_on_change() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [47.0, 0.0, 34.0, 0.0],
        },
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    // Unchanged values are no-ops.
    assert!(collect(&mut s, Event::SafeAreaChanged([47.0, 0.0, 34.0, 0.0])).is_empty());
    assert!(collect(&mut s, Event::KeyboardInsetChanged(0.0)).is_empty());
    assert!(collect(&mut s, Event::TraitDarkChanged(true)).is_empty());

    // Changing safe area updates and wakes.
    assert_eq!(
        collect(&mut s, Event::SafeAreaChanged([0.0, 47.0, 21.0, 47.0])),
        vec![
            Effect::SetSafeArea([0.0, 47.0, 21.0, 47.0]),
            Effect::StartDisplayLink,
        ]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    // Changing keyboard inset updates and wakes.
    assert_eq!(
        collect(&mut s, Event::KeyboardInsetChanged(310.0)),
        vec![Effect::SetKeyboardInset(310.0), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::frame_done(false, None));

    // Trait collection flip to light updates dark mode and wakes.
    assert_eq!(
        collect(&mut s, Event::TraitDarkChanged(false)),
        vec![Effect::SetDark(false), Effect::StartDisplayLink]
    );
}

#[test]
fn touch_forwarding_skips_stationary_and_wakes_idle_link() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let _ = collect(&mut s, Event::frame_done(false, None));
    assert_eq!(s.link, LinkState::Stopped);

    // Stationary phase is ignored and keeps the display link asleep.
    assert!(
        collect(
            &mut s,
            Event::Touch {
                id: 42,
                raw_phase: UI_TOUCH_PHASE_STATIONARY,
                x: 50.0,
                y: 60.0,
                time_secs: 1.0,
                telemetry: Default::default(),
            }
        )
        .is_empty()
    );
    assert_eq!(s.link, LinkState::Stopped);

    // Began -> Moved -> Ended flow.
    assert_eq!(
        collect(
            &mut s,
            Event::Touch {
                id: 42,
                raw_phase: UI_TOUCH_PHASE_BEGAN,
                x: 50.0,
                y: 60.0,
                time_secs: 1.0,
                telemetry: Default::default(),
            }
        ),
        vec![
            Effect::Touch {
                id: 42,
                phase: TouchPhase::Started,
                x: 50.0,
                y: 60.0,
                time_secs: 1.0,
                telemetry: crate::el::PointerTelemetry::touch(42, None),
            },
            Effect::StartDisplayLink,
        ]
    );
    assert_eq!(
        collect(
            &mut s,
            Event::Touch {
                id: 42,
                raw_phase: UI_TOUCH_PHASE_MOVED,
                x: 55.0,
                y: 80.0,
                time_secs: 1.016,
                telemetry: Default::default(),
            }
        ),
        vec![Effect::Touch {
            id: 42,
            phase: TouchPhase::Moved,
            x: 55.0,
            y: 80.0,
            time_secs: 1.016,
            telemetry: crate::el::PointerTelemetry::touch(42, None),
        }]
    );
    assert_eq!(
        collect(
            &mut s,
            Event::Touch {
                id: 42,
                raw_phase: UI_TOUCH_PHASE_ENDED,
                x: 55.0,
                y: 80.0,
                time_secs: 1.032,
                telemetry: Default::default(),
            }
        ),
        vec![Effect::Touch {
            id: 42,
            phase: TouchPhase::Ended,
            x: 55.0,
            y: 80.0,
            time_secs: 1.032,
            telemetry: crate::el::PointerTelemetry::touch(42, None),
        }]
    );
}

#[test]
fn window_detach_terminate_and_destroy_tear_down_cleanly_and_become_terminal() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );

    assert_eq!(
        collect(&mut s, Event::WindowDetached),
        vec![Effect::StopDisplayLink, Effect::SetVisible(false), Effect::DetachSurface]
    );
    assert_eq!(s.surface, Surface::Detached);
    assert!(!s.window_attached);

    // Reattaching to a window attaches a fresh surface cleanly.
    let reattach = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(matches!(reattach.first(), Some(Effect::AttachSurface { .. })));

    // WillTerminate fires once; Destroy afterwards does not duplicate WillTerminate.
    assert_eq!(collect(&mut s, Event::WillTerminate), vec![Effect::WillTerminate]);
    assert!(collect(&mut s, Event::WillTerminate).is_empty());

    // Destroy stops link, detaches surface, emits Shutdown, and ignores all later events.
    assert_eq!(
        collect(&mut s, Event::Destroy),
        vec![Effect::StopDisplayLink, Effect::DetachSurface, Effect::Shutdown]
    );
    assert!(s.destroyed);
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(collect(&mut s, Event::Foregrounded).is_empty());
    assert!(collect(&mut s, Event::MemoryWarning).is_empty());
    assert!(collect(&mut s, Event::display_link_tick(Some(9.0))).is_empty());
}

#[test]
fn wake_timer_attempts_use_seq_and_ignore_superseded_timers() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert_eq!(
        collect(&mut s, Event::frame_done(false, Some(0.25))),
        vec![
            Effect::StopDisplayLink,
            Effect::ScheduleWakeAfter {
                attempt: Attempt(1),
                secs: 0.25,
            },
        ]
    );
    assert_eq!(collect(&mut s, Event::Wake), vec![Effect::StartDisplayLink]);
    assert_eq!(
        collect(&mut s, Event::frame_done(false, Some(0.5))),
        vec![
            Effect::StopDisplayLink,
            Effect::ScheduleWakeAfter {
                attempt: Attempt(2),
                secs: 0.5,
            },
        ]
    );
    // Superseded `Attempt(1)` is ignored; current `Attempt(2)` draws immediately.
    assert!(collect(&mut s, Event::WakeTimer(Attempt(1))).is_empty());
    assert_eq!(
        collect(&mut s, Event::WakeTimer(Attempt(2))),
        vec![Effect::DrawFrame { target_timestamp: None }]
    );
}

#[test]
fn window_reattach_replays_every_environment_preference_including_keyboard_inset() {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let _ = collect(&mut s, Event::KeyboardInsetChanged(301.0));
    let _ = collect(&mut s, Event::TraitDarkChanged(false));
    let _ = collect(&mut s, Event::SafeAreaChanged([59.0, 0.0, 34.0, 0.0]));

    // A second attach to the already-attached surface replays the stored environment, the
    // keyboard inset included, instead of leaving the host's last value in place.
    let fx = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (390.0, 844.0),
            scale: 3.0,
            dark: false,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
    assert_eq!(
        fx,
        vec![
            Effect::SetDark(false),
            Effect::SetAccent(SystemAccent::DEFAULT),
            Effect::SetReduceMotion(false),
            Effect::SetIncreasedContrast(false),
            Effect::SetReducedTransparency(false),
            Effect::SetBoldText(false),
            Effect::SetButtonShapes(false),
            Effect::SetDifferentiateWithoutColor(false),
            Effect::SetInvertColors(false),
            Effect::SetTextScale(1.0),
            Effect::SetLargeContentViewerEnabled(false),
            Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0]),
            Effect::SetKeyboardInset(301.0),
        ]
    );
}

#[test]
fn short_wake_keeps_display_link_running_without_stop_or_timer() {
    let mut s = State::default();
    let attached = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(attached.contains(&Effect::StartDisplayLink));
    assert_eq!(s.link, LinkState::Running);

    // Consecutive 120 Hz poll-driven wakes (~8 ms ahead) keep CADisplayLink running smoothly.
    for tick in [1.008, 1.016, 1.025] {
        assert_eq!(
            collect(&mut s, Event::display_link_tick(Some(tick))),
            vec![Effect::DrawFrame { target_timestamp: Some(tick) }]
        );
        assert!(collect(&mut s, Event::frame_done(false, Some(0.008))).is_empty());
        assert_eq!(s.link, LinkState::Running);
        assert_eq!(s.wake_timer, None);
    }

    // Zero, negative, 60 Hz, and exact-threshold delays all keep the link running.
    for delay in [-0.001, 0.0, 1.0 / 60.0, keep_link_wake_threshold_secs(DEFAULT_REFRESH_PERIOD_SECS)] {
        assert!(
            collect(&mut s, Event::frame_done(false, Some(delay)))
            .is_empty(),
            "delay {delay} should keep display link running"
        );
        assert_eq!(s.link, LinkState::Running);
        assert_eq!(s.wake_timer, None);
    }

    // Once motion ends with no wake, the display link stops immediately.
    assert_eq!(
        collect(&mut s, Event::frame_done(false, None)),
        vec![Effect::StopDisplayLink]
    );
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn wake_above_threshold_stops_display_link_and_schedules_timer() {
    for delay in [keep_link_wake_threshold_secs(DEFAULT_REFRESH_PERIOD_SECS) + 0.001, 0.5] {
        let mut s = State::default();
        let _attached = collect(
            &mut s,
            Event::WindowAttached {
                viewport: (393.0, 852.0),
                scale: 3.0,
                dark: true,
                safe_area: [0.0; 4],
            },
        );
        let fx = collect(&mut s, Event::frame_done(false, Some(delay)));
        assert_eq!(s.link, LinkState::Stopped);
        assert_eq!(
            fx,
            vec![
                Effect::StopDisplayLink,
                Effect::ScheduleWakeAfter {
                    attempt: Attempt(1),
                    secs: delay,
                },
            ]
        );
        assert_eq!(s.wake_timer, Some(Attempt(1)));
    }
}

#[test]
fn short_wake_from_stopped_link_starts_link_and_supersedes_prior_timer() {
    let mut s = State::default();
    let _attached = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    let stopped = collect(&mut s, Event::frame_done(false, Some(0.5)));
    let old_attempt = match stopped.as_slice() {
        [Effect::StopDisplayLink, Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_eq!(s.link, LinkState::Stopped);

    // An imminent wake while stopped restarts the link immediately and drops the older timer.
    assert_eq!(
        collect(&mut s, Event::frame_done(false, Some(0.008))),
        vec![Effect::StartDisplayLink]
    );
    assert_eq!(s.link, LinkState::Running);
    assert_eq!(s.wake_timer, None);

    // Settling again leaves the superseded timer ignored.
    assert_eq!(
        collect(&mut s, Event::frame_done(false, None)),
        vec![Effect::StopDisplayLink]
    );
    assert!(collect(&mut s, Event::WakeTimer(old_attempt)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn non_finite_wake_and_idle_frame_stop_link_and_clear_timer() {
    let mut s = State::default();
    let _attached = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );

    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            collect(&mut s, Event::frame_done(false, Some(bad))),
            vec![Effect::StopDisplayLink],
            "non-finite wake {bad:?} must stop display link without scheduling a timer"
        );
        assert_eq!(s.link, LinkState::Stopped);
        assert_eq!(s.wake_timer, None);
        assert_eq!(collect(&mut s, Event::Wake), vec![Effect::StartDisplayLink]);
    }

    // A settled FrameDone with no wake clears any still-armed wake timer.
    let armed = collect(&mut s, Event::frame_done(false, Some(0.5)));
    let stale = match armed.as_slice() {
        [Effect::StopDisplayLink, Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert!(
        collect(&mut s, Event::frame_done(false, None)).is_empty()
    );
    assert_eq!(s.wake_timer, None);
    assert!(collect(&mut s, Event::WakeTimer(stale)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn background_while_short_wake_keeps_link_running_preserves_pending_wake() {
    let mut s = State::default();
    let _attached = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(collect(&mut s, Event::frame_done(false, Some(0.008))).is_empty());
    assert_eq!(s.link, LinkState::Running);

    let bg = collect(&mut s, Event::Backgrounded);
    assert!(bg.contains(&Effect::StopDisplayLink));
    assert_eq!(s.link, LinkState::Stopped);
    assert!(s.pending_wake);

    assert_eq!(
        collect(&mut s, Event::Foregrounded),
        vec![Effect::SetVisible(true), Effect::StartDisplayLink]
    );
    assert_eq!(s.link, LinkState::Running);
    assert!(!s.pending_wake);
}

#[test]
fn display_features_deduplicate_sanitize_wake_and_replay_on_attach() {
    let mut s = State::default();
    assert!(s.display_features.is_empty());
    assert!(collect(&mut s, Event::DisplayFeaturesChanged(Vec::new())).is_empty());

    let fold = crate::DisplayFeature::fold(
        [390.0, 0.0, 0.0, 844.0],
        crate::DisplayFeatureOrientation::Vertical,
        crate::DisplayFeatureState::HalfOpened,
    );
    // Before attach: records feature and emits SetDisplayFeatures without starting display link.
    assert_eq!(
        collect(&mut s, Event::DisplayFeaturesChanged(vec![fold])),
        vec![Effect::SetDisplayFeatures(vec![fold])],
    );

    let attached = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (780.0, 844.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    assert!(attached.contains(&Effect::SetDisplayFeatures(vec![fold])));

    // Stop display link to confirm subsequent change wakes it.
    let idle = collect(&mut s, Event::frame_done(false, None));
    assert!(idle.contains(&Effect::StopDisplayLink));
    assert_eq!(s.link, LinkState::Stopped);

    let mut dup = fold;
    dup.bounds = [390.0, -2.0, f32::NAN, 844.0];
    assert!(collect(&mut s, Event::DisplayFeaturesChanged(vec![dup])).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    let cleared = collect(&mut s, Event::DisplayFeaturesChanged(Vec::new()));
    assert_eq!(cleared, vec![Effect::SetDisplayFeatures(Vec::new()), Effect::StartDisplayLink]);
    assert!(s.display_features.is_empty());
}

#[test]
fn host_paused_survives_foreground_and_become_active_until_host_resumed() {
    let mut s = State::default();
    let _ = collect(&mut s, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    assert_eq!(collect(&mut s, Event::HostPaused), vec![Effect::StopDisplayLink, Effect::SetActive(false), Effect::SetVisible(false)]);
    assert!(collect(&mut s, Event::HostPaused).is_empty());
    assert!(s.host_paused && s.foreground && !s.active && !s.visible && !s.can_draw());

    // App backgrounding trims once without re-emitting visibility/focus loss and preserves host_paused.
    assert_eq!(collect(&mut s, Event::Backgrounded), vec![Effect::TrimMemory { all: true, memory_warning: false }]);
    assert!(s.host_paused && !s.foreground && !s.app_active);
    assert!(collect(&mut s, Event::Foregrounded).is_empty());
    assert!(collect(&mut s, Event::BecomeActive).is_empty());
    assert!(s.host_paused && s.foreground && s.app_active && !s.active && !s.visible && !s.can_draw());

    assert_eq!(collect(&mut s, Event::HostResumed), vec![Effect::SetVisible(true), Effect::SetActive(true), Effect::StartDisplayLink]);
    assert!(collect(&mut s, Event::HostResumed).is_empty());
    assert!(!s.host_paused && s.active && s.visible && s.can_draw());
}

#[test]
fn host_resumed_while_app_backgrounded_waits_for_foreground() {
    let mut s = State::default();
    let _ = collect(&mut s, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    let _ = collect(&mut s, Event::HostPaused);
    let _ = collect(&mut s, Event::Backgrounded);
    assert!(collect(&mut s, Event::HostResumed).is_empty());
    assert!(!s.host_paused && !s.foreground && !s.visible && !s.active && !s.can_draw());
    assert_eq!(collect(&mut s, Event::Foregrounded), vec![Effect::SetVisible(true), Effect::StartDisplayLink]);
    assert!(!s.active && s.visible && s.can_draw());
    assert_eq!(collect(&mut s, Event::BecomeActive), vec![Effect::SetActive(true)]);

    // Pausing or backgrounding before attach/reattach keeps visible and active false for attach_layer.
    let mut cold = State::default();
    assert!(collect(&mut cold, Event::HostPaused).is_empty());
    let attached = collect(&mut cold, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    assert!(!attached.iter().any(|e| matches!(e, Effect::SetVisible(_) | Effect::SetActive(_) | Effect::StartDisplayLink)));
    assert!(!cold.visible && !cold.active && !cold.can_draw());
    assert_eq!(collect(&mut cold, Event::HostResumed), vec![Effect::SetVisible(true), Effect::SetActive(true), Effect::StartDisplayLink]);
    let _ = collect(&mut cold, Event::HostPaused);
    let _ = collect(&mut cold, Event::WindowDetached);
    let reattached = collect(&mut cold, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    assert!(!reattached.iter().any(|e| matches!(e, Effect::SetVisible(_) | Effect::SetActive(_) | Effect::StartDisplayLink)));
    assert!(!cold.visible && !cold.active && !cold.can_draw());
    let mut bg_cold = State::default();
    bg_cold.foreground = false;
    let bg_attached = collect(&mut bg_cold, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    assert!(!bg_attached.iter().any(|e| matches!(e, Effect::SetVisible(_) | Effect::SetActive(_) | Effect::StartDisplayLink)));
    assert!(!bg_cold.visible && !bg_cold.active && !bg_cold.can_draw());
}

#[test]
fn host_resumed_while_app_active_restores_visibility_and_focus_without_extra_become_active() {
    let mut s = State::default();
    let _ = collect(&mut s, Event::WindowAttached { viewport: (393.0, 852.0), scale: 3.0, dark: true, safe_area: [0.0; 4] });
    let _ = collect(&mut s, Event::HostPaused);
    assert_eq!(collect(&mut s, Event::HostResumed), vec![Effect::SetVisible(true), Effect::SetActive(true), Effect::StartDisplayLink]);

    // If ResignActive arrived while host-paused, resuming restores visibility without claiming focus.
    let _ = collect(&mut s, Event::HostPaused);
    assert!(collect(&mut s, Event::ResignActive).is_empty());
    assert_eq!(collect(&mut s, Event::HostResumed), vec![Effect::SetVisible(true), Effect::StartDisplayLink]);
    assert!(s.visible && !s.active && s.can_draw());
    assert_eq!(collect(&mut s, Event::BecomeActive), vec![Effect::SetActive(true)]);
}
