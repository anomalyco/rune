/// Native macOS full-screen transition and deferred-hide state machine.
///
/// Calling `-[NSWindow orderOut:]` directly while a window owns a native macOS
/// full-screen Space (or is transitioning into or out of one) leaves macOS
/// stranded on an empty black Space. Instead, `hide()` defers `orderOut:` until
/// full-screen exit finishes via `windowDidExitFullScreen:` (or falls back in
/// `windowDidFailToExitFullScreen:` / `windowDidFailToEnterFullScreen:` so the
/// window never stays wedged).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum FullscreenHideState {
    /// Not in native full-screen (or in non-Space simple fullscreen).
    #[default]
    Windowed,
    /// Native full-screen entry is in flight (`windowWillEnterFullScreen:` fired).
    Entering { hide_after: bool },
    /// Settled in native full-screen (`windowDidEnterFullScreen:` or `FullScreen` style mask).
    FullScreen,
    /// Native full-screen exit was requested or is in flight (`windowWillExitFullScreen:`).
    Exiting { hide_after: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenHideEvent {
    /// `set_visible(false)` / `Win::hide()`.
    Hide {
        /// Whether AppKit currently reports `NSWindowStyleMask::FullScreen`.
        style_mask_fullscreen: bool,
        /// Whether winit's non-Space simple fullscreen mode is active.
        simple_fullscreen: bool,
    },
    /// `set_visible(true)` / `Win::show()` / `cancel_pending_hide()`.
    Show,
    /// `-[NSWindowDelegate windowWillEnterFullScreen:]`.
    WillEnterFullScreen,
    /// `-[NSWindowDelegate windowDidEnterFullScreen:]`.
    DidEnterFullScreen,
    /// `-[NSWindowDelegate windowWillExitFullScreen:]`.
    WillExitFullScreen,
    /// `-[NSWindowDelegate windowDidExitFullScreen:]`.
    DidExitFullScreen,
    /// `-[NSWindowDelegate windowDidFailToEnterFullScreen:]`.
    DidFailToEnterFullScreen,
    /// `-[NSWindowDelegate windowDidFailToExitFullScreen:]`.
    DidFailToExitFullScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FullscreenHideAction {
    /// No immediate AppKit visibility or full-screen call required.
    None,
    /// Call `-[NSWindow orderOut:]` immediately.
    OrderOut,
    /// Exit native full-screen (`set_fullscreen(None)` / `toggleFullScreen:`) and wait
    /// for `windowDidExitFullScreen:` (or `windowDidFailToExitFullScreen:`) to `orderOut:`.
    ExitFullScreen,
}

impl FullscreenHideState {
    pub(crate) fn step(&mut self, event: FullscreenHideEvent) -> FullscreenHideAction {
        let (next, action) = match (*self, event) {
            (
                Self::Windowed | Self::FullScreen,
                FullscreenHideEvent::Hide {
                    style_mask_fullscreen: true,
                    simple_fullscreen: false,
                },
            ) => (Self::Exiting { hide_after: true }, FullscreenHideAction::ExitFullScreen),
            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::Hide { .. }) => {
                (Self::Windowed, FullscreenHideAction::OrderOut)
            },
            (Self::Entering { .. }, FullscreenHideEvent::Hide { .. }) => {
                (Self::Entering { hide_after: true }, FullscreenHideAction::None)
            },
            (Self::Exiting { .. }, FullscreenHideEvent::Hide { .. }) => {
                (Self::Exiting { hide_after: true }, FullscreenHideAction::None)
            },

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::Show) => {
                (*self, FullscreenHideAction::None)
            },
            (Self::Entering { .. }, FullscreenHideEvent::Show) => {
                (Self::Entering { hide_after: false }, FullscreenHideAction::None)
            },
            (Self::Exiting { .. }, FullscreenHideEvent::Show) => {
                (Self::Exiting { hide_after: false }, FullscreenHideAction::None)
            },

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::WillEnterFullScreen) => {
                (Self::Entering { hide_after: false }, FullscreenHideAction::None)
            },
            (
                Self::Entering { hide_after } | Self::Exiting { hide_after },
                FullscreenHideEvent::WillEnterFullScreen,
            ) => (Self::Entering { hide_after }, FullscreenHideAction::None),

            (Self::Entering { hide_after: true }, FullscreenHideEvent::DidEnterFullScreen) => {
                (Self::Exiting { hide_after: true }, FullscreenHideAction::ExitFullScreen)
            },
            (Self::Exiting { hide_after: true }, FullscreenHideEvent::DidEnterFullScreen) => {
                // AppKit aborted an exit by re-delivering DidEnterFullScreen: complete the hide
                // without looping toggleFullScreen:.
                (Self::FullScreen, FullscreenHideAction::OrderOut)
            },
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidEnterFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::None),

            (Self::Windowed | Self::FullScreen, FullscreenHideEvent::WillExitFullScreen) => {
                (Self::Exiting { hide_after: false }, FullscreenHideAction::None)
            },
            (
                Self::Entering { hide_after } | Self::Exiting { hide_after },
                FullscreenHideEvent::WillExitFullScreen,
            ) => (Self::Exiting { hide_after }, FullscreenHideAction::None),

            (
                Self::Entering { hide_after: true } | Self::Exiting { hide_after: true },
                FullscreenHideEvent::DidExitFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::OrderOut),
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidExitFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::None),

            (
                Self::Entering { hide_after: true } | Self::Exiting { hide_after: true },
                FullscreenHideEvent::DidFailToEnterFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::OrderOut),
            (
                Self::Windowed
                | Self::FullScreen
                | Self::Entering { hide_after: false }
                | Self::Exiting { hide_after: false },
                FullscreenHideEvent::DidFailToEnterFullScreen,
            ) => (Self::Windowed, FullscreenHideAction::None),

            (
                Self::Exiting { hide_after: true } | Self::Entering { hide_after: true },
                FullscreenHideEvent::DidFailToExitFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::OrderOut),
            (
                Self::Exiting { hide_after: false }
                | Self::Entering { hide_after: false }
                | Self::FullScreen,
                FullscreenHideEvent::DidFailToExitFullScreen,
            ) => (Self::FullScreen, FullscreenHideAction::None),
            (Self::Windowed, FullscreenHideEvent::DidFailToExitFullScreen) => {
                (Self::Windowed, FullscreenHideAction::None)
            },
        };
        *self = next;
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_windowed_hide_orders_out_immediately() {
        let mut state = FullscreenHideState::default();
        assert_eq!(state, FullscreenHideState::Windowed);
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);

        // Simple fullscreen does not own a macOS Space, so it also orders out immediately.
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: true,
            }),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);
    }

    #[test]
    fn fullscreen_hide_exits_space_before_ordering_out() {
        let mut state = FullscreenHideState::Windowed;
        assert_eq!(
            state.step(FullscreenHideEvent::WillEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::Entering { hide_after: false });
        assert_eq!(
            state.step(FullscreenHideEvent::DidEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::FullScreen);

        // Hiding while in native full-screen must exit full-screen first instead of ordering out.
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(state, FullscreenHideState::Exiting { hide_after: true });

        // Repeated hide while exit is in flight is idempotent (no second toggleFullScreen:).
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::None,
        );
        assert_eq!(
            state.step(FullscreenHideEvent::WillExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::Exiting { hide_after: true });

        // Once AppKit finishes exiting full-screen, orderOut: runs on the desktop Space.
        assert_eq!(
            state.step(FullscreenHideEvent::DidExitFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);
    }

    #[test]
    fn fullscreen_style_mask_guards_unobserved_fullscreen_and_stale_state() {
        // Even if state started Windowed, a live NSWindowStyleMask::FullScreen bit defers orderOut:.
        let mut unobserved = FullscreenHideState::Windowed;
        assert_eq!(
            unobserved.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(unobserved, FullscreenHideState::Exiting { hide_after: true });

        // Conversely, if state thought FullScreen but styleMask already cleared, orderOut directly
        // so toggleFullScreen: cannot accidentally re-enter full-screen.
        let mut stale = FullscreenHideState::FullScreen;
        assert_eq!(
            stale.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(stale, FullscreenHideState::Windowed);
    }

    #[test]
    fn hide_mid_enter_waits_for_entry_then_exits_and_orders_out() {
        let mut state = FullscreenHideState::Windowed;
        assert_eq!(
            state.step(FullscreenHideEvent::WillEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::Entering { hide_after: true });

        // Once entry completes, exit full-screen immediately.
        assert_eq!(
            state.step(FullscreenHideEvent::DidEnterFullScreen),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(state, FullscreenHideState::Exiting { hide_after: true });

        assert_eq!(
            state.step(FullscreenHideEvent::WillExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(
            state.step(FullscreenHideEvent::DidExitFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);
    }

    #[test]
    fn hide_mid_enter_orders_out_when_entry_fails() {
        let mut state = FullscreenHideState::Windowed;
        assert_eq!(
            state.step(FullscreenHideEvent::WillEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::None,
        );
        assert_eq!(
            state.step(FullscreenHideEvent::DidFailToEnterFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);
    }

    #[test]
    fn hide_while_already_exiting_waits_without_retoggling() {
        let mut state = FullscreenHideState::FullScreen;
        assert_eq!(
            state.step(FullscreenHideEvent::WillExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::Exiting { hide_after: false });

        assert_eq!(
            state.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::None,
        );
        assert_eq!(state, FullscreenHideState::Exiting { hide_after: true });

        assert_eq!(
            state.step(FullscreenHideEvent::DidExitFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(state, FullscreenHideState::Windowed);
    }

    #[test]
    fn show_cancels_pending_hide_mid_exit_and_mid_enter() {
        // Cancel mid-exit: DidExitFullScreen lands visibly on desktop Space without orderOut:.
        let mut exiting = FullscreenHideState::FullScreen;
        assert_eq!(
            exiting.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(
            exiting.step(FullscreenHideEvent::WillExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(exiting.step(FullscreenHideEvent::Show), FullscreenHideAction::None);
        assert_eq!(exiting, FullscreenHideState::Exiting { hide_after: false });
        assert_eq!(
            exiting.step(FullscreenHideEvent::DidExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(exiting, FullscreenHideState::Windowed);

        // Cancel mid-enter: DidEnterFullScreen stays in full-screen without exiting.
        let mut entering = FullscreenHideState::Windowed;
        assert_eq!(
            entering.step(FullscreenHideEvent::WillEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(
            entering.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: false,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::None,
        );
        assert_eq!(entering.step(FullscreenHideEvent::Show), FullscreenHideAction::None);
        assert_eq!(entering, FullscreenHideState::Entering { hide_after: false });
        assert_eq!(
            entering.step(FullscreenHideEvent::DidEnterFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(entering, FullscreenHideState::FullScreen);
    }

    #[test]
    fn did_fail_to_exit_fullscreen_falls_back_without_wedging() {
        // Pending hide falls back to OrderOut once so the window does not stay wedged visible.
        let mut pending = FullscreenHideState::FullScreen;
        assert_eq!(
            pending.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(
            pending.step(FullscreenHideEvent::WillExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(
            pending.step(FullscreenHideEvent::DidFailToExitFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(pending, FullscreenHideState::FullScreen);

        // Subsequent fail notification does not double-order-out.
        assert_eq!(
            pending.step(FullscreenHideEvent::DidFailToExitFullScreen),
            FullscreenHideAction::None,
        );

        // Cancelled pending hide stays visible in FullScreen when exit fails.
        let mut cancelled = FullscreenHideState::FullScreen;
        assert_eq!(
            cancelled.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(cancelled.step(FullscreenHideEvent::Show), FullscreenHideAction::None);
        assert_eq!(
            cancelled.step(FullscreenHideEvent::DidFailToExitFullScreen),
            FullscreenHideAction::None,
        );
        assert_eq!(cancelled, FullscreenHideState::FullScreen);

        // Aborted exit delivering DidEnterFullScreen completes the pending hide without looping.
        let mut aborted = FullscreenHideState::FullScreen;
        assert_eq!(
            aborted.step(FullscreenHideEvent::Hide {
                style_mask_fullscreen: true,
                simple_fullscreen: false,
            }),
            FullscreenHideAction::ExitFullScreen,
        );
        assert_eq!(
            aborted.step(FullscreenHideEvent::DidEnterFullScreen),
            FullscreenHideAction::OrderOut,
        );
        assert_eq!(aborted, FullscreenHideState::FullScreen);
        assert_eq!(
            aborted.step(FullscreenHideEvent::DidFailToExitFullScreen),
            FullscreenHideAction::None,
        );
    }
}
