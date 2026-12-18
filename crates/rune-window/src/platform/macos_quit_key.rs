//! Pure cross-platform state machine and types for macOS pre-menu Command-Q interception.

use crate::window::WindowId;

/// Phase of a macOS pre-menu Command-Q gesture intercepted before AppKit invokes the Quit menu.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum QuitKeyPhase {
    /// Initial `⌘Q` press while a Rune window is key.
    Pressed,
    /// The `Q` key was released while `⌘` was still held after a consumed press.
    Released,
    /// The held gesture was cancelled (`⌘` lifted before `Q`, focus loss, app deactivation,
    /// modal/menu tracking, or another key press).
    Cancelled,
}

/// Enables or disables macOS pre-menu Command-Q interception in `-[NSApplication sendEvent:]`.
///
/// Defaults to disabled (`false`). No-op on non-macOS targets or when the `macos` feature is off.
pub fn set_quit_key_interception(enabled: bool) {
    #[cfg(all(target_os = "macos", feature = "macos"))]
    crate::macos::quit_key::set_armed(enabled);
    #[cfg(not(all(target_os = "macos", feature = "macos")))]
    let _ = enabled;
}

/// Returns `true` when `NSEventModifierFlags` bits have Command set and Shift/Control/Option clear.
#[doc(hidden)]
pub const fn is_command_only(bits: usize) -> bool {
    const SHIFT: usize = 1 << 17;
    const CONTROL: usize = 1 << 18;
    const OPTION: usize = 1 << 19;
    const COMMAND: usize = 1 << 20;
    (bits & (SHIFT | CONTROL | OPTION | COMMAND)) == COMMAND
}

/// Returns `true` when `charactersIgnoringModifiers` is `q`/`Q`, falling back to `kVK_ANSI_Q`.
#[doc(hidden)]
pub fn is_quit_key_chars(chars: Option<&str>, key_code: u16) -> bool {
    match chars {
        Some(s) => s.eq_ignore_ascii_case("q"),
        None => key_code == 0x0C,
    }
}

/// Pure event input fed into [`QuitKeyTracker`] by macOS `sendEvent:`.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum QuitKeyInput {
    QuitKeyDown {
        window: Option<WindowId>,
        is_repeat: bool,
        blocked: bool,
    },
    QuitKeyUp,
    OtherKeyDown,
    FlagsChanged {
        command_held: bool,
    },
    ResignKey(WindowId),
    Cancel,
}

/// Action returned by [`QuitKeyTracker::step`].
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub enum QuitKeyAction {
    /// Do not dispatch; forward the OS event to AppKit.
    PassThrough,
    /// Do not dispatch; swallow the OS event.
    Swallow,
    /// The tracker has already transitioned to the held state for `window` under `generation`.
    /// Commit the tracker to storage before synchronously dispatching `Pressed`, then pass
    /// `generation` and the handler's `consumed` result to [`QuitKeyTracker::finish_press`] on the
    /// current tracker so nested events (cancel/release/reset) are never overwritten.
    DispatchPressed { window: WindowId, generation: u64 },
    /// Emit a follow-up `Released` or `Cancelled` event and optionally swallow the OS event.
    Emit {
        window: WindowId,
        phase: QuitKeyPhase,
        swallow: bool,
    },
}

#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
enum TrackerState {
    #[default]
    Idle,
    Held(WindowId),
    CancelledWaitingUp,
}

/// Pure state machine tracking an active macOS pre-menu Command-Q hold gesture.
///
/// Uses a monotonic `generation` token so a synchronous `Pressed` dispatch that experiences a
/// reentrant cancellation, release, or reset cannot overwrite the newer state upon returning.
/// After cancellation while `Q` may still be physically held, transitions to
/// `CancelledWaitingUp` so subsequent `⌘Q` repeats are suppressed until physical `Q` key-up.
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct QuitKeyTracker {
    state: TrackerState,
    generation: u64,
}

impl QuitKeyTracker {
    pub const fn new() -> Self {
        Self {
            state: TrackerState::Idle,
            generation: 0,
        }
    }

    pub const fn is_active(self) -> bool {
        matches!(self.state, TrackerState::Held(_))
    }

    pub const fn is_suppressing_repeats(self) -> bool {
        matches!(self.state, TrackerState::CancelledWaitingUp)
    }

    pub const fn needs_events(self) -> bool {
        !matches!(self.state, TrackerState::Idle)
    }

    fn transition(&mut self, next: TrackerState) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.state = next;
        self.generation
    }

    /// Resets the tracker to idle while advancing `generation` so any in-flight `Pressed`
    /// completion cannot restore a stale hold.
    pub fn reset(&mut self) {
        self.transition(TrackerState::Idle);
    }

    /// Transitions `self` for `input`. Always commit `self` before executing the returned action.
    pub fn step(&mut self, input: QuitKeyInput) -> QuitKeyAction {
        match (self.state, input) {
            (
                TrackerState::Idle,
                QuitKeyInput::QuitKeyDown {
                    window: Some(window),
                    is_repeat: false,
                    blocked: false,
                },
            ) => {
                let generation = self.transition(TrackerState::Held(window));
                QuitKeyAction::DispatchPressed { window, generation }
            }
            (TrackerState::Idle, _) => QuitKeyAction::PassThrough,
            (
                TrackerState::Held(window),
                QuitKeyInput::QuitKeyDown {
                    is_repeat,
                    blocked: true,
                    ..
                },
            ) => {
                self.transition(TrackerState::CancelledWaitingUp);
                QuitKeyAction::Emit {
                    window,
                    phase: QuitKeyPhase::Cancelled,
                    swallow: is_repeat,
                }
            }
            (TrackerState::Held(_), QuitKeyInput::QuitKeyDown { blocked: false, .. }) => {
                QuitKeyAction::Swallow
            }
            (TrackerState::Held(window), QuitKeyInput::QuitKeyUp) => {
                self.transition(TrackerState::Idle);
                QuitKeyAction::Emit {
                    window,
                    phase: QuitKeyPhase::Released,
                    swallow: true,
                }
            }
            (
                TrackerState::Held(window),
                QuitKeyInput::FlagsChanged {
                    command_held: false,
                },
            ) => {
                self.transition(TrackerState::CancelledWaitingUp);
                QuitKeyAction::Emit {
                    window,
                    phase: QuitKeyPhase::Cancelled,
                    swallow: false,
                }
            }
            (TrackerState::Held(_), QuitKeyInput::FlagsChanged { command_held: true }) => {
                QuitKeyAction::PassThrough
            }
            (TrackerState::Held(window), QuitKeyInput::OtherKeyDown | QuitKeyInput::Cancel) => {
                self.transition(TrackerState::CancelledWaitingUp);
                QuitKeyAction::Emit {
                    window,
                    phase: QuitKeyPhase::Cancelled,
                    swallow: false,
                }
            }
            (TrackerState::Held(window), QuitKeyInput::ResignKey(id)) if window == id => {
                self.transition(TrackerState::CancelledWaitingUp);
                QuitKeyAction::Emit {
                    window,
                    phase: QuitKeyPhase::Cancelled,
                    swallow: false,
                }
            }
            (TrackerState::Held(_), QuitKeyInput::ResignKey(_)) => QuitKeyAction::PassThrough,
            (
                TrackerState::CancelledWaitingUp,
                QuitKeyInput::QuitKeyDown {
                    is_repeat: true, ..
                },
            ) => QuitKeyAction::Swallow,
            (
                TrackerState::CancelledWaitingUp,
                QuitKeyInput::QuitKeyDown {
                    window: Some(window),
                    is_repeat: false,
                    blocked: false,
                },
            ) => {
                let generation = self.transition(TrackerState::Held(window));
                QuitKeyAction::DispatchPressed { window, generation }
            }
            (
                TrackerState::CancelledWaitingUp,
                QuitKeyInput::QuitKeyDown {
                    is_repeat: false, ..
                },
            ) => {
                self.transition(TrackerState::Idle);
                QuitKeyAction::PassThrough
            }
            (TrackerState::CancelledWaitingUp, QuitKeyInput::QuitKeyUp) => {
                self.transition(TrackerState::Idle);
                QuitKeyAction::Swallow
            }
            (
                TrackerState::CancelledWaitingUp,
                QuitKeyInput::OtherKeyDown
                | QuitKeyInput::FlagsChanged { .. }
                | QuitKeyInput::ResignKey(_)
                | QuitKeyInput::Cancel,
            ) => QuitKeyAction::PassThrough,
        }
    }

    /// Finalizes a synchronous `Pressed` dispatch using the `generation` returned by
    /// [`QuitKeyAction::DispatchPressed`]. Returns `true` when the originating `KeyDown` should be
    /// swallowed.
    ///
    /// If a nested event changed the tracker while `Pressed` was executing (`self.generation !=
    /// generation`), the newer state is preserved untouched.
    pub fn finish_press(&mut self, generation: u64, consumed: bool) -> bool {
        if self.generation != generation || !matches!(self.state, TrackerState::Held(_)) {
            return consumed;
        }
        if consumed {
            true
        } else {
            self.transition(TrackerState::Idle);
            false
        }
    }
}

#[cfg(test)]
mod quit_key_tests {
    use super::*;

    fn press(t: &mut QuitKeyTracker, window: WindowId, consumed: bool) -> bool {
        match t.step(QuitKeyInput::QuitKeyDown {
            window: Some(window),
            is_repeat: false,
            blocked: false,
        }) {
            QuitKeyAction::DispatchPressed {
                window: w,
                generation,
            } => {
                assert_eq!(w, window);
                t.finish_press(generation, consumed)
            }
            other => panic!("expected DispatchPressed, got {other:?}"),
        }
    }

    #[test]
    fn tracker_consume_repeat_release_passthrough_and_helpers() {
        let w1 = WindowId(1);
        let mut t = QuitKeyTracker::new();
        assert!(!t.is_active());
        assert!(!t.needs_events());

        // Pass-through reverts cleanly to Idle without swallowing.
        assert!(!press(&mut t, w1, false));
        assert!(!t.is_active());
        assert!(!t.needs_events());

        // Blocked, repeat, or missing window while idle pass through without dispatching.
        for input in [
            QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: true,
                blocked: false,
            },
            QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: false,
                blocked: true,
            },
            QuitKeyInput::QuitKeyDown {
                window: None,
                is_repeat: false,
                blocked: false,
            },
        ] {
            assert_eq!(t.step(input), QuitKeyAction::PassThrough);
        }

        // Consumed press swallows press + repeats; Q key-up while Cmd held emits Released.
        assert!(press(&mut t, w1, true));
        assert!(t.is_active());
        assert_eq!(
            t.step(QuitKeyInput::FlagsChanged { command_held: true }),
            QuitKeyAction::PassThrough
        );
        assert_eq!(
            t.step(QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: true,
                blocked: false,
            }),
            QuitKeyAction::Swallow
        );
        assert_eq!(
            t.step(QuitKeyInput::QuitKeyUp),
            QuitKeyAction::Emit {
                window: w1,
                phase: QuitKeyPhase::Released,
                swallow: true,
            }
        );
        assert!(!t.needs_events());

        // Modifier & key helpers.
        assert!(is_command_only(1 << 20));
        assert!(!is_command_only((1 << 20) | (1 << 17)));
        assert!(!is_command_only((1 << 20) | (1 << 18)));
        assert!(!is_command_only((1 << 20) | (1 << 19)));
        assert!(!is_command_only(0));
        assert!(is_quit_key_chars(Some("q"), 0));
        assert!(is_quit_key_chars(Some("Q"), 0));
        assert!(!is_quit_key_chars(Some("w"), 0x0C));
        assert!(is_quit_key_chars(None, 0x0C));
        assert!(!is_quit_key_chars(None, 0x0D));
    }

    #[test]
    fn tracker_command_lift_emits_cancelled_not_released() {
        let w1 = WindowId(1);
        let mut t = QuitKeyTracker::new();
        assert!(press(&mut t, w1, true));

        assert_eq!(
            t.step(QuitKeyInput::FlagsChanged {
                command_held: false
            }),
            QuitKeyAction::Emit {
                window: w1,
                phase: QuitKeyPhase::Cancelled,
                swallow: false,
            }
        );
        assert!(!t.is_active());
        assert!(t.is_suppressing_repeats());

        // Pressing Cmd back down while Q is still repeating must stay suppressed until key-up.
        assert_eq!(
            t.step(QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: true,
                blocked: false,
            }),
            QuitKeyAction::Swallow
        );
        assert_eq!(t.step(QuitKeyInput::QuitKeyUp), QuitKeyAction::Swallow);
        assert!(!t.needs_events());
    }

    #[test]
    fn tracker_suppresses_repeats_after_cancel_until_key_up() {
        let w1 = WindowId(1);
        let w2 = WindowId(2);
        let mut t = QuitKeyTracker::new();

        for (cancel_input, expected_swallow) in [
            (QuitKeyInput::OtherKeyDown, false),
            (QuitKeyInput::ResignKey(w1), false),
            (QuitKeyInput::Cancel, false),
            (
                QuitKeyInput::QuitKeyDown {
                    window: Some(w1),
                    is_repeat: true,
                    blocked: true,
                },
                true,
            ),
        ] {
            assert!(press(&mut t, w1, true));
            assert_eq!(
                t.step(QuitKeyInput::ResignKey(w2)),
                QuitKeyAction::PassThrough
            );
            assert_eq!(
                t.step(cancel_input),
                QuitKeyAction::Emit {
                    window: w1,
                    phase: QuitKeyPhase::Cancelled,
                    swallow: expected_swallow,
                }
            );
            assert!(t.is_suppressing_repeats());

            // Subsequent repeats (blocked or unblocked) are swallowed instead of leaking to AppKit.
            for blocked in [false, true] {
                assert_eq!(
                    t.step(QuitKeyInput::QuitKeyDown {
                        window: Some(w1),
                        is_repeat: true,
                        blocked,
                    }),
                    QuitKeyAction::Swallow
                );
            }

            // Physical Q key-up clears suppression and re-arms fresh presses.
            assert_eq!(t.step(QuitKeyInput::QuitKeyUp), QuitKeyAction::Swallow);
            assert!(!t.needs_events());
        }

        // If Q key-up was dropped while cancelled, a fresh non-repeat Cmd+Q starts a new press.
        assert!(press(&mut t, w1, true));
        let _ = t.step(QuitKeyInput::Cancel);
        assert!(t.is_suppressing_repeats());
        assert!(press(&mut t, w1, true));
        assert!(t.is_active());
    }

    #[test]
    fn tracker_reentrant_cancel_during_pressed_is_not_overwritten() {
        let w1 = WindowId(1);

        // Nested resign-key during Pressed dispatch while handler returns Consume.
        let mut t = QuitKeyTracker::new();
        let QuitKeyAction::DispatchPressed { generation, .. } = t.step(QuitKeyInput::QuitKeyDown {
            window: Some(w1),
            is_repeat: false,
            blocked: false,
        }) else {
            panic!("expected DispatchPressed");
        };
        assert_eq!(
            t.step(QuitKeyInput::ResignKey(w1)),
            QuitKeyAction::Emit {
                window: w1,
                phase: QuitKeyPhase::Cancelled,
                swallow: false,
            }
        );
        assert!(t.finish_press(generation, true));
        assert!(!t.is_active());
        assert!(t.is_suppressing_repeats());

        // Nested key-up during Pressed dispatch must stay Idle even when handler returns Consume.
        let mut t2 = QuitKeyTracker::new();
        let QuitKeyAction::DispatchPressed { generation: g2, .. } =
            t2.step(QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: false,
                blocked: false,
            })
        else {
            panic!("expected DispatchPressed");
        };
        assert_eq!(
            t2.step(QuitKeyInput::QuitKeyUp),
            QuitKeyAction::Emit {
                window: w1,
                phase: QuitKeyPhase::Released,
                swallow: true,
            }
        );
        assert!(t2.finish_press(g2, true));
        assert!(!t2.needs_events());

        // Nested reset (disarm) during Pressed dispatch must stay Idle, and returning PassThrough
        // after a nested cancel must preserve CancelledWaitingUp.
        let mut t3 = QuitKeyTracker::new();
        let QuitKeyAction::DispatchPressed { generation: g3, .. } =
            t3.step(QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: false,
                blocked: false,
            })
        else {
            panic!("expected DispatchPressed");
        };
        let _ = t3.step(QuitKeyInput::Cancel);
        assert!(!t3.finish_press(g3, false));
        assert!(t3.is_suppressing_repeats());

        let mut t4 = QuitKeyTracker::new();
        let QuitKeyAction::DispatchPressed { generation: g4, .. } =
            t4.step(QuitKeyInput::QuitKeyDown {
                window: Some(w1),
                is_repeat: false,
                blocked: false,
            })
        else {
            panic!("expected DispatchPressed");
        };
        t4.reset();
        assert!(t4.finish_press(g4, true));
        assert!(!t4.needs_events());
    }
}
