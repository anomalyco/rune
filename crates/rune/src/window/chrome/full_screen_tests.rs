use crate::machine::Effects;

use super::{
    Effect, Event, State, TopInsetSample, can_read_titlebar_inset, revealed_top_inset, step,
    toggle_target, window_is_full_screen,
};

#[test]
fn initial_state_maps_os_flags() {
    assert_eq!(State::from_os(false, false), State::Windowed);
    assert!(!State::from_os(false, false).is_full_screen());

    assert_eq!(State::from_os(true, false), State::Entering);
    assert!(State::from_os(true, false).is_full_screen());

    assert_eq!(State::from_os(true, true), State::FullScreen);
    assert!(State::from_os(true, true).is_full_screen());

    assert_eq!(State::from_os(false, true), State::FullScreen);
    assert!(State::from_os(false, true).is_full_screen());
}

#[test]
fn normal_enter_and_exit_flip_at_will_notifications() {
    let mut s = State::Windowed;
    assert!(!s.is_full_screen());

    // Enter starts at WillEnter (green button, Ctrl+Cmd+F, Tx::set_full_screen / toggle).
    assert_eq!(step(&mut s, Event::WillEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Entering);
    assert!(s.is_full_screen());

    // Mid-enter syncs while winit reports fullscreen (before or after styleMask flips) keep Entering.
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: false }),
        Effects::none()
    );
    assert_eq!(s, State::Entering);
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: true }),
        Effects::none()
    );
    assert_eq!(s, State::Entering);

    // DidEnter settles into FullScreen and requests a redraw so live bounds settle.
    assert_eq!(step(&mut s, Event::DidEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::FullScreen);
    assert!(s.is_full_screen());

    // Exit flips at WillExit (Esc, green button, window manager, Tx::set_full_screen(false)).
    assert_eq!(step(&mut s, Event::WillExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Exiting);
    assert!(!s.is_full_screen());

    // Mid-exit syncs while winit still holds fullscreen until windowDidExitFullScreen: stay Exiting.
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: true }),
        Effects::none()
    );
    assert_eq!(s, State::Exiting);
    assert!(!s.is_full_screen());
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: false }),
        Effects::none()
    );
    assert_eq!(s, State::Exiting);

    // DidExit settles into Windowed and requests a redraw so traffic lights and inset restore.
    assert_eq!(step(&mut s, Event::DidExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Windowed);
    assert!(!s.is_full_screen());
}

#[test]
fn failed_enter_recovers_via_did_exit_and_via_os_sync() {
    // Path 1: AppKit posts an unexpected DidExit when entering full screen fails (Chromium).
    let mut s = State::Windowed;
    assert_eq!(step(&mut s, Event::WillEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Entering);
    assert!(s.is_full_screen());

    assert_eq!(step(&mut s, Event::DidExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Windowed);
    assert!(!s.is_full_screen());

    // Path 2: winit's windowDidFailToEnterFullScreen: clears fullscreen without DidExit.
    assert_eq!(step(&mut s, Event::WillEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Entering);
    assert!(s.is_full_screen());

    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: false, style_mask_full_screen: false }),
        Effects::one(Effect::Redraw)
    );
    assert_eq!(s, State::Windowed);
    assert!(!s.is_full_screen());
}

#[test]
fn failed_exit_recovers_when_staying_full_screen_or_dumped_out() {
    // Path 1: AppKit aborts exit and stays in full screen, posting DidEnter.
    let mut s = State::FullScreen;
    assert_eq!(step(&mut s, Event::WillExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Exiting);
    assert!(!s.is_full_screen());

    assert_eq!(step(&mut s, Event::DidEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::FullScreen);
    assert!(s.is_full_screen());

    // Path 2: AppKit dumps the window out of full screen without animation and posts DidExit.
    assert_eq!(step(&mut s, Event::WillExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Exiting);
    assert!(!s.is_full_screen());

    assert_eq!(step(&mut s, Event::DidExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Windowed);
    assert!(!s.is_full_screen());
}

#[test]
fn duplicate_notifications_do_not_request_spurious_redraws() {
    let mut s = State::Windowed;
    assert_eq!(step(&mut s, Event::WillExit), Effects::none());
    assert_eq!(step(&mut s, Event::DidExit), Effects::none());

    assert_eq!(step(&mut s, Event::WillEnter), Effects::one(Effect::Redraw));
    assert_eq!(step(&mut s, Event::WillEnter), Effects::none());

    assert_eq!(step(&mut s, Event::DidEnter), Effects::one(Effect::Redraw));
    assert_eq!(step(&mut s, Event::DidEnter), Effects::none());
    assert_eq!(step(&mut s, Event::WillEnter), Effects::none());

    assert_eq!(step(&mut s, Event::WillExit), Effects::one(Effect::Redraw));
    assert_eq!(step(&mut s, Event::WillExit), Effects::none());

    assert_eq!(step(&mut s, Event::DidExit), Effects::one(Effect::Redraw));
    assert_eq!(step(&mut s, Event::DidExit), Effects::none());
}

#[test]
fn rapid_reversals_and_missed_notifications_reconcile() {
    // Reversal mid-enter and mid-exit.
    let mut s = State::Entering;
    assert_eq!(step(&mut s, Event::WillExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Exiting);
    assert!(!s.is_full_screen());

    assert_eq!(step(&mut s, Event::WillEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Entering);
    assert!(s.is_full_screen());

    // Missed WillEnter / WillExit.
    s = State::Windowed;
    assert_eq!(step(&mut s, Event::DidEnter), Effects::one(Effect::Redraw));
    assert_eq!(s, State::FullScreen);
    assert_eq!(step(&mut s, Event::DidExit), Effects::one(Effect::Redraw));
    assert_eq!(s, State::Windowed);

    // Sync does not flip Windowed prematurely when only winit has set its pending ivar.
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: false }),
        Effects::none()
    );
    assert_eq!(s, State::Windowed);

    // Sync recovers missed DidEnter when styleMask already reports FullScreen.
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: true, style_mask_full_screen: true }),
        Effects::one(Effect::Redraw)
    );
    assert_eq!(s, State::FullScreen);

    // Sync recovers missed DidExit from FullScreen or Exiting when both OS flags clear.
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: false, style_mask_full_screen: false }),
        Effects::one(Effect::Redraw)
    );
    assert_eq!(s, State::Windowed);

    s = State::Exiting;
    assert_eq!(
        step(&mut s, Event::Sync { winit_full_screen: false, style_mask_full_screen: false }),
        Effects::one(Effect::Redraw)
    );
    assert_eq!(s, State::Windowed);
}

#[test]
fn adopted_panels_never_report_or_toggle_full_screen() {
    for state in [State::Windowed, State::Entering, State::FullScreen, State::Exiting] {
        assert!(!window_is_full_screen(state, true));
        assert_eq!(toggle_target(state, true), None);
        assert_eq!(window_is_full_screen(state, false), state.is_full_screen());
        assert_eq!(toggle_target(state, false), Some(!state.is_full_screen()));
    }
    // Mid-transition toggle reverses the target direction rather than reading stale winit state.
    assert_eq!(toggle_target(State::Entering, false), Some(false));
    assert_eq!(toggle_target(State::Exiting, false), Some(true));
}

#[test]
fn titlebar_inset_guard_zeros_entering_and_detached_buttons() {
    // Entering returns false (0.0 inset) immediately even before styleMask flips or buttons hide.
    assert!(!can_read_titlebar_inset(State::Entering, false, true, true, true));
    assert!(!can_read_titlebar_inset(State::FullScreen, false, true, true, true));
    assert!(!can_read_titlebar_inset(State::FullScreen, true, true, true, true));

    // Exiting returns false while styleMask still has FullScreen OR button is detached in
    // AppKit's full-screen titlebar window.
    assert!(!can_read_titlebar_inset(State::Exiting, true, true, true, true));
    assert!(!can_read_titlebar_inset(State::Exiting, false, true, true, false));
    assert!(can_read_titlebar_inset(State::Exiting, false, true, true, true));

    // Windowed requires FullSizeContentView, visible button, and button attached to this window.
    assert!(can_read_titlebar_inset(State::Windowed, false, true, true, true));
    assert!(!can_read_titlebar_inset(State::Windowed, true, true, true, true));
    assert!(!can_read_titlebar_inset(State::Windowed, false, false, true, true));
    assert!(!can_read_titlebar_inset(State::Windowed, false, true, false, true));
    assert!(!can_read_titlebar_inset(State::Windowed, false, true, true, false));
}

#[test]
fn revealed_top_inset_is_zero_outside_settled_full_screen_and_when_hidden() {
    let base = TopInsetSample {
        window_frame: [0.0, 0.0, 1440.0, 900.0],
        content_layout_rect: [0.0, 0.0, 1440.0, 848.0],
        has_detached_titlebar_window: true,
        detached_titlebar_rect: Some([0.0, 848.0, 1440.0, 28.0]),
        menu_bar_height: 24.0,
    };

    // Windowed, Entering, and Exiting always report 0.0 even if AppKit still holds a rect.
    assert_eq!(revealed_top_inset(State::Windowed, false, base), 0.0);
    assert_eq!(revealed_top_inset(State::Windowed, true, base), 0.0);
    assert_eq!(revealed_top_inset(State::Entering, true, base), 0.0);
    assert_eq!(revealed_top_inset(State::Exiting, true, base), 0.0);
    assert_eq!(revealed_top_inset(State::FullScreen, false, base), 0.0);

    // Hidden detached titlebar (not visible / alpha 0) reports 0.0 even with inset contentLayoutRect.
    let hidden = TopInsetSample { detached_titlebar_rect: None, ..base };
    assert_eq!(revealed_top_inset(State::FullScreen, true, hidden), 0.0);

    // Parked above the top edge of the window reports 0.0.
    let parked = TopInsetSample { detached_titlebar_rect: Some([0.0, 900.0, 1440.0, 28.0]), ..base };
    assert_eq!(revealed_top_inset(State::FullScreen, true, parked), 0.0);
}

#[test]
fn revealed_top_inset_tracks_slide_notch_multi_monitor_and_content_layout_fallback() {
    // Non-notched Mac: 24 pt menu bar + 28 pt titlebar sliding down from hidden to revealed.
    let make = |rect: Option<[f64; 4]>| TopInsetSample {
        window_frame: [0.0, 0.0, 1440.0, 900.0],
        content_layout_rect: [0.0, 0.0, 1440.0, 900.0],
        has_detached_titlebar_window: true,
        detached_titlebar_rect: rect,
        menu_bar_height: 24.0,
    };
    assert_eq!(revealed_top_inset(State::FullScreen, true, make(Some([0.0, 886.0, 1440.0, 28.0]))), 14.0);
    assert_eq!(revealed_top_inset(State::FullScreen, true, make(Some([0.0, 848.0, 1440.0, 28.0]))), 52.0);
    // Titlebar window spanning menu bar + titlebar gives the exact same 52 pt overlap.
    assert_eq!(revealed_top_inset(State::FullScreen, true, make(Some([0.0, 848.0, 1440.0, 52.0]))), 52.0);

    // Notched Mac: full-screen window starts below the 37 pt notch (945 pt tall); only the 28 pt
    // titlebar overlaps the window's content.
    let notched = TopInsetSample {
        window_frame: [0.0, 0.0, 1512.0, 945.0],
        content_layout_rect: [0.0, 0.0, 1512.0, 945.0],
        has_detached_titlebar_window: true,
        detached_titlebar_rect: Some([0.0, 917.0, 1512.0, 28.0]),
        menu_bar_height: 37.0,
    };
    assert_eq!(revealed_top_inset(State::FullScreen, true, notched), 28.0);

    // Secondary display with negative Y coordinates (below primary display).
    let multi = TopInsetSample {
        window_frame: [1920.0, -1080.0, 1920.0, 1080.0],
        content_layout_rect: [0.0, 0.0, 1920.0, 1080.0],
        has_detached_titlebar_window: true,
        detached_titlebar_rect: Some([1920.0, -52.0, 1920.0, 28.0]),
        menu_bar_height: 24.0,
    };
    assert_eq!(revealed_top_inset(State::FullScreen, true, multi), 52.0);

    // Reject detached titlebars on another display or unplaced at screen origin (0, 0).
    let other_display = TopInsetSample { detached_titlebar_rect: Some([0.0, -52.0, 1440.0, 28.0]), ..multi };
    assert_eq!(revealed_top_inset(State::FullScreen, true, other_display), 0.0);
    let unplaced = TopInsetSample { detached_titlebar_rect: Some([0.0, 0.0, 1440.0, 28.0]), ..make(None) };
    assert_eq!(revealed_top_inset(State::FullScreen, true, unplaced), 0.0);

    // Without a detached titlebar window, fall back to contentLayoutRect's top inset.
    let fallback = TopInsetSample {
        window_frame: [0.0, 0.0, 1440.0, 900.0],
        content_layout_rect: [0.0, 0.0, 1440.0, 848.0],
        has_detached_titlebar_window: false,
        detached_titlebar_rect: None,
        menu_bar_height: 24.0,
    };
    assert_eq!(revealed_top_inset(State::FullScreen, true, fallback), 52.0);
    let fallback_hidden = TopInsetSample { content_layout_rect: [0.0, 0.0, 1440.0, 900.0], ..fallback };
    assert_eq!(revealed_top_inset(State::FullScreen, true, fallback_hidden), 0.0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_macos_fullscreen_hide_defers_order_out_and_patch_matches() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let fullscreen_hide = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/fullscreen_hide.rs"),
    )
    .expect("read vendor/winit macOS fullscreen_hide.rs")
    .replace("\r\n", "\n");
    let delegate = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/window_delegate.rs"),
    )
    .expect("read vendor/winit macOS window_delegate.rs")
    .replace("\r\n", "\n");
    let winit_macos = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform/macos.rs"),
    )
    .expect("read vendor/winit macOS platform/macos.rs")
    .replace("\r\n", "\n");
    let rune_macos = std::fs::read_to_string(
        manifest.join("src/platform/macos.rs"),
    )
    .expect("read crates/rune/src/platform/macos.rs")
    .replace("\r\n", "\n");
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");

    for needle in [
        "pub(crate) enum FullscreenHideState {",
        "pub(crate) enum FullscreenHideEvent {",
        "pub(crate) enum FullscreenHideAction {",
        "FullscreenHideAction::ExitFullScreen",
        "FullscreenHideAction::OrderOut",
        "FullscreenHideEvent::DidExitFullScreen",
        "FullscreenHideEvent::DidFailToExitFullScreen",
        "FullscreenHideEvent::DidFailToEnterFullScreen",
        "fn normal_windowed_hide_orders_out_immediately()",
        "fn fullscreen_hide_exits_space_before_ordering_out()",
        "fn show_cancels_pending_hide_mid_exit_and_mid_enter()",
        "fn did_fail_to_exit_fullscreen_falls_back_without_wedging()",
    ] {
        assert!(
            fullscreen_hide.contains(needle),
            "vendor/winit macOS fullscreen_hide.rs must define `{needle}`",
        );
    }

    for needle in [
        "fullscreen_hide: Cell<FullscreenHideState>,",
        "self.step_fullscreen_hide(FullscreenHideEvent::WillEnterFullScreen)",
        "self.step_fullscreen_hide(FullscreenHideEvent::WillExitFullScreen)",
        "self.step_fullscreen_hide(FullscreenHideEvent::DidEnterFullScreen)",
        "self.step_fullscreen_hide(FullscreenHideEvent::DidExitFullScreen)",
        "self.step_fullscreen_hide(FullscreenHideEvent::DidFailToEnterFullScreen)",
        "#[unsafe(method(windowDidFailToExitFullScreen:))]",
        "self.step_fullscreen_hide(FullscreenHideEvent::DidFailToExitFullScreen)",
        "pub fn cancel_pending_hide(&self)",
        "self.window().styleMask().contains(NSWindowStyleMask::FullScreen)",
        "FullscreenHideAction::ExitFullScreen => {",
        "FullscreenHideAction::OrderOut => self.window().orderOut(None),",
    ] {
        assert!(
            delegate.contains(needle),
            "WindowDelegate must wire `{needle}` so hiding a native full-screen window exits its Space before orderOut:",
        );
    }

    assert!(
        winit_macos.contains("fn cancel_pending_hide(&self);"),
        "WindowExtMacOS must expose cancel_pending_hide for non-activating show paths",
    );
    assert!(
        rune_macos.contains("window.cancel_pending_hide();"),
        "Rune macOS show_without_focus / order_front must cancel pending deferred hides",
    );

    for needle in [
        "diff --git a/src/platform_impl/macos/fullscreen_hide.rs b/src/platform_impl/macos/fullscreen_hide.rs",
        "+    fullscreen_hide: Cell<FullscreenHideState>,",
        "+        #[unsafe(method(windowDidFailToExitFullScreen:))]",
        "+    pub fn cancel_pending_hide(&self) {",
        "+    fn cancel_pending_hide(&self);",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_macos_constraints_hidden_fullscreen_and_headless_guards_match_patch() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let delegate = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/window_delegate.rs"),
    )
    .expect("read vendor/winit macOS window_delegate.rs")
    .replace("\r\n", "\n");
    let monitor = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/monitor.rs"),
    )
    .expect("read vendor/winit macOS monitor.rs")
    .replace("\r\n", "\n");
    let event_loop = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/event_loop.rs"),
    )
    .expect("read vendor/winit macOS event_loop.rs")
    .replace("\r\n", "\n");
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");

    // #7285: min/max inner size clamping skips non-restored windows and preserves top-left.
    for needle in [
        "fn clamped_frame_preserving_top_left(",
        "fn clamp_inner_size_if_restored(&self, clamp: impl FnOnce(NSSize) -> NSSize)",
        "window.isMiniaturized()",
        "window.isZoomed()",
        "self.ivars().pending_fullscreen.borrow().is_some()",
        ".frameRectForContentRect(NSRect::new(NSPoint::new(0.0, 0.0), clamped_content))",
        "window.setFrame_display(new_frame, window.isVisible());",
        "fn clamped_frame_preserves_top_left_when_growing_or_shrinking_height()",
    ] {
        assert!(
            delegate.contains(needle),
            "macOS window_delegate.rs must contain `{needle}` for #7285",
        );
    }

    // #7284: hidden set_fullscreen defers into pending_fullscreen, clears on set_visible(false)
    // so a subsequent reveal does not enter fullscreen, flushes on reveal in cancel_pending_hide,
    // and preserves deferred set_maximized(true) across windowWillEnterFullScreen:.
    for needle in [
        "pending_fullscreen: RefCell<Option<Fullscreen>>,",
        "deferred_maximized: Cell<Option<bool>>,",
        "self.ivars().pending_fullscreen.replace(None);",
        "delegate.set_fullscreen_inner(attrs.fullscreen.map(Into::into), attrs.visible);",
        "if let Some(fullscreen) = self.ivars().pending_fullscreen.take() {",
        "self.set_fullscreen_inner(Some(fullscreen), true);",
        ".or_else(|| self.ivars().pending_fullscreen.borrow().clone())",
        "fn set_fullscreen_inner(&self, fullscreen: Option<Fullscreen>, allow_while_hidden: bool)",
        "fn fullscreen_entry_maximized(",
        "fn fullscreen_entry_maximized_preserves_deferred_request_over_native_zoom()",
    ] {
        assert!(
            delegate.contains(needle),
            "macOS window_delegate.rs must contain `{needle}` for #7284",
        );
    }
    // Hidden set_fullscreen(Some) -> set_visible(false) -> reveal must clear pending_fullscreen.
    let set_visible_false_block = delegate
        .split("pub fn set_visible(&self, visible: bool)")
        .nth(1)
        .and_then(|s| s.split("false => {").nth(1))
        .and_then(|s| s.split("pub fn is_visible").next())
        .expect("locate set_visible(false) arm in window_delegate.rs");
    assert!(
        set_visible_false_block.contains("self.ivars().initial_fullscreen.set(false);")
            && set_visible_false_block.contains("self.ivars().pending_fullscreen.replace(None);")
            && set_visible_false_block.contains("self.ivars().deferred_maximized.set(None);"),
        "set_visible(false) must clear initial_fullscreen, pending_fullscreen, and deferred_maximized so a later reveal does not enter fullscreen",
    );

    // #7280: headless / disconnected screen guards without panicking, resolving screen before
    // self.is_zoomed() mutates borderless style masks in set_maximized.
    for needle in [
        "let Some(screen) = self.window().screen().or_else(|| NSScreen::mainScreen(mtm))",
        "let Some(new_screen) = monitor.ns_screen(mtm) else {",
        "if self.window().screen().as_deref() != Some(&*new_screen) {",
    ] {
        assert!(
            delegate.contains(needle),
            "macOS window_delegate.rs must contain `{needle}` for #7280",
        );
    }
    let set_maximized_body = delegate
        .split("pub fn set_maximized(&self, maximized: bool)")
        .nth(1)
        .and_then(|s| s.split("pub(crate) fn fullscreen(&self)").next())
        .expect("locate set_maximized body in window_delegate.rs");
    let screen_lookup_pos = set_maximized_body
        .find("self.window().screen().or_else(|| NSScreen::mainScreen(mtm))")
        .expect("set_maximized must resolve screen");
    let is_zoomed_pos = set_maximized_body
        .find("let is_zoomed = self.is_zoomed();")
        .expect("set_maximized must call self.is_zoomed()");
    assert!(
        screen_lookup_pos < is_zoomed_pos,
        "set_maximized must resolve non-resizable screen before calling self.is_zoomed()",
    );
    assert!(
        !delegate.contains(".expect(\"no screen found\")")
            && !delegate.contains(".expect(\"expected screen to be available\")"),
        "macOS window_delegate.rs must not panic when NSScreen is unavailable",
    );
    assert!(
        monitor.contains("pub fn primary_monitor() -> Option<MonitorHandle>")
            && monitor.contains("if display_id == 0 {")
            && !monitor.contains(".expect(\"invalid display ID\")"),
        "macOS monitor.rs must return Option and skip invalid display IDs without panicking",
    );
    assert!(
        event_loop.contains("pub fn primary_monitor(&self) -> Option<MonitorHandle> {\n        monitor::primary_monitor()\n    }"),
        "macOS event_loop.rs must forward Option<MonitorHandle> from monitor::primary_monitor",
    );

    for needle in [
        "+    pending_fullscreen: RefCell<Option<Fullscreen>>,",
        "+    fn clamp_inner_size_if_restored(&self, clamp: impl FnOnce(NSSize) -> NSSize) {",
        "+fn clamped_frame_preserving_top_left(",
        "+pub fn primary_monitor() -> Option<MonitorHandle> {",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record macOS hardening `{needle}`",
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_x11_dpi_hints_and_windows_focus_maximize_dpi_match_patch() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let x11_window = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/linux/x11/window.rs"),
    )
    .expect("read vendor/winit X11 window.rs")
    .replace("\r\n", "\n");
    let win_window = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/windows/window.rs"),
    )
    .expect("read vendor/winit Windows window.rs")
    .replace("\r\n", "\n");
    let win_util = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/windows/util.rs"),
    )
    .expect("read vendor/winit Windows util.rs")
    .replace("\r\n", "\n");
    let win_event_loop = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/windows/event_loop.rs"),
    )
    .expect("read vendor/winit Windows event_loop.rs")
    .replace("\r\n", "\n");
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");

    // #7279: X11 WM_NORMAL_HINTS uses absolute new_scale_factor while physical size uses ratio.
    for needle in [
        "fn dpi_normal_hints(",
        "cast_size_to_hint(size, new_scale_factor)",
        "fn adjust_size_for_dpi(",
        "fn dpi_normal_hints_uses_absolute_new_scale_factor()",
    ] {
        assert!(
            x11_window.contains(needle),
            "X11 window.rs must contain `{needle}` for #7279",
        );
    }

    // #7276: Windows force_window_active uses AllowSetForegroundWindow without SendInput(VK_LMENU).
    assert!(
        win_window.contains("AllowSetForegroundWindow(GetCurrentProcessId())")
            && !win_window.contains("SendInput(")
            && !win_window.contains("VK_LMENU"),
        "Windows window.rs must replace SendInput(VK_LMENU) with AllowSetForegroundWindow(GetCurrentProcessId())",
    );

    // #7273: Windows WM_DPICHANGED refits still-maximized windows to rcWork + DPI frame overhang.
    for needle in [
        "pub(crate) static GET_SYSTEM_METRICS_FOR_DPI: Lazy<Option<GetSystemMetricsForDpi>> =",
        "pub(crate) fn maximized_outer_rect(rc_work: RECT, frame_x: i32, frame_y: i32) -> RECT",
        "pub(crate) fn maximized_frame_overhang(dpi: u32) -> (i32, i32)",
        "fn maximized_outer_rect_expands_work_area_by_frame_overhang()",
    ] {
        assert!(
            win_util.contains(needle),
            "Windows util.rs must contain `{needle}` for #7273",
        );
    }
    for needle in [
        "let still_maximized: bool;",
        "should_refit_maximized_on_dpi_change(",
        "WindowFlags::MARKER_EXCLUSIVE_FULLSCREEN | WindowFlags::MARKER_BORDERLESS_FULLSCREEN",
        "fn maximized_dpi_refit_excludes_fullscreen_windows()",
        "MonitorFromRect(&suggested_rect, MONITOR_DEFAULTTONEAREST)",
        "util::maximized_frame_overhang(new_dpi_x)",
        "util::maximized_outer_rect(monitor_info.rcWork, fx, fy)",
        "SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED",
    ] {
        assert!(
            win_event_loop.contains(needle),
            "Windows event_loop.rs must contain `{needle}` for #7273",
        );
    }

    for needle in [
        "+fn dpi_normal_hints(",
        "+    if unsafe { AllowSetForegroundWindow(GetCurrentProcessId()) } != 0 {",
        "+pub(crate) fn maximized_outer_rect(rc_work: RECT, frame_x: i32, frame_y: i32) -> RECT {",
        "+            let (new_outer_rect, swp_flags) = if still_maximized {",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record cross-platform hardening `{needle}`",
        );
    }
}
