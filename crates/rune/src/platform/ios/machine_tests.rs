use crate::TouchPhase;
use crate::machine::Attempt;

use super::machine::{self, Effect, Event, LinkState, State, Surface};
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
            Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0]),
            Effect::SetKeyboardInset(0.0),
            Effect::StartDisplayLink,
        ]
    );
    assert_eq!(s.link, LinkState::Running);

    assert_eq!(collect(&mut s, Event::DisplayLinkTick), vec![Effect::DrawFrame]);

    // While animating, display link stays running with no redundant StartDisplayLink.
    assert!(
        collect(&mut s, Event::FrameDone { animating: true, wake_after_secs: None }).is_empty()
    );
    assert_eq!(s.link, LinkState::Running);

    // Once settled, display link pauses immediately for 0% CPU at rest.
    assert_eq!(
        collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None }),
        vec![Effect::StopDisplayLink]
    );
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn background_stops_display_link_cancels_touches_and_foreground_resumes() {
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
        },
    );

    // Entering background MUST cancel active touches and stop CADisplayLink before Metal forbids drawables.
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
            },
            Effect::StopDisplayLink,
        ]
    );
    assert!(!s.can_draw());
    assert_eq!(s.link, LinkState::Stopped);

    // A stray display-link tick or wake while backgrounded must never draw or start the link.
    assert!(collect(&mut s, Event::DisplayLinkTick).is_empty());
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    // Returning to foreground starts the display link again because a wake was pending.
    assert_eq!(collect(&mut s, Event::Foregrounded), vec![Effect::StartDisplayLink]);
    assert_eq!(s.link, LinkState::Running);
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

    let fx = collect(
        &mut s,
        Event::FrameDone {
            animating: false,
            wake_after_secs: Some(0.5),
        },
    );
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
        collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None }),
        vec![Effect::StopDisplayLink]
    );

    // The old timer firing later must be ignored.
    assert!(collect(&mut s, Event::WakeTimer(attempt1)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    // A fresh timer fires when its matching attempt arrives.
    let fx2 = collect(
        &mut s,
        Event::FrameDone {
            animating: false,
            wake_after_secs: Some(0.25),
        },
    );
    let attempt2 = match fx2.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_ne!(attempt1, attempt2);
    assert!(collect(&mut s, Event::WakeTimer(Attempt(9999))).is_empty());
    assert_eq!(collect(&mut s, Event::WakeTimer(attempt2)), vec![Effect::StartDisplayLink]);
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
            Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0]),
            Effect::SetKeyboardInset(0.0),
            Effect::StartDisplayLink,
        ]
    );
    assert!(s.can_draw());

    // Rotation changes viewport and triggers ResizeSurface.
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });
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
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });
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
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });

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
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });

    // Changing keyboard inset updates and wakes.
    assert_eq!(
        collect(&mut s, Event::KeyboardInsetChanged(310.0)),
        vec![Effect::SetKeyboardInset(310.0), Effect::StartDisplayLink]
    );
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });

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
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });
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
            }
        ),
        vec![
            Effect::Touch {
                id: 42,
                phase: TouchPhase::Started,
                x: 50.0,
                y: 60.0,
                time_secs: 1.0,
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
            }
        ),
        vec![Effect::Touch {
            id: 42,
            phase: TouchPhase::Moved,
            x: 55.0,
            y: 80.0,
            time_secs: 1.016,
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
            }
        ),
        vec![Effect::Touch {
            id: 42,
            phase: TouchPhase::Ended,
            x: 55.0,
            y: 80.0,
            time_secs: 1.032,
        }]
    );
}

#[test]
fn window_detach_and_destroy_tear_down_cleanly_and_become_terminal() {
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
        vec![Effect::StopDisplayLink, Effect::DetachSurface]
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

    // Destroy stops link, detaches surface, emits Shutdown, and ignores all later events.
    assert_eq!(
        collect(&mut s, Event::Destroy),
        vec![Effect::StopDisplayLink, Effect::DetachSurface, Effect::Shutdown]
    );
    assert!(s.destroyed);
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(collect(&mut s, Event::Foregrounded).is_empty());
    assert!(collect(&mut s, Event::DisplayLinkTick).is_empty());
}
