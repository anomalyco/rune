use super::{
    CursorSyncAction, MacosCursorSync, should_skip_macos_cursor_sync,
    should_skip_macos_help_sync,
};

#[test]
fn macos_help_sync_skips_active_scroll_and_drags_but_runs_on_settle() {
    assert!(!should_skip_macos_help_sync(false, false, false, false, false, false));
    assert!(should_skip_macos_help_sync(true, true, false, false, false, false));
    // Settled frame with latched hand.scrolling still syncs so tooltips never stay stale.
    assert!(!should_skip_macos_help_sync(false, true, false, false, false, false));
    // Non-scroll animation keeps syncing.
    assert!(!should_skip_macos_help_sync(true, false, false, false, false, false));
    assert!(should_skip_macos_help_sync(false, false, true, false, false, false));
    assert!(should_skip_macos_help_sync(false, false, false, true, false, false));
    assert!(should_skip_macos_help_sync(false, false, false, false, true, false));
    // Live window resize skips tooltip rect churn even when idle otherwise, and resumes once ended.
    assert!(should_skip_macos_help_sync(false, false, false, false, false, true));
}

#[test]
fn macos_cursor_and_help_sync_skip_live_resize_without_poisoning_post_resize_sync() {
    struct SyncSim {
        cursor: crate::el::Cursor,
        help: Vec<([f32; 4], &'static str)>,
        cursor_calls: usize,
        help_calls: usize,
    }

    impl SyncSim {
        fn step(
            &mut self,
            in_live_resize: bool,
            want_cursor: crate::el::Cursor,
            want_help: &[([f32; 4], &'static str)],
        ) {
            if !should_skip_macos_cursor_sync(in_live_resize) && self.cursor != want_cursor {
                self.cursor = want_cursor;
                self.cursor_calls += 1;
            }
            if !should_skip_macos_help_sync(false, false, false, false, false, in_live_resize)
                && self.help.as_slice() != want_help
            {
                self.help = want_help.to_vec();
                self.help_calls += 1;
            }
        }
    }

    assert!(!should_skip_macos_cursor_sync(false));
    assert!(should_skip_macos_cursor_sync(true));

    let initial_help = [([0.0f32, 0.0, 80.0, 24.0], "Old")];
    let resized_help = [([12.0f32, 0.0, 92.0, 24.0], "New")];
    let mut sim = SyncSim {
        cursor: crate::el::Cursor::Default,
        help: initial_help.to_vec(),
        cursor_calls: 0,
        help_calls: 0,
    };

    // Mid-resize synchronous frames must neither invoke AppKit nor advance cached snapshots.
    sim.step(true, crate::el::Cursor::Text, &resized_help);
    sim.step(true, crate::el::Cursor::Pointer, &resized_help);
    assert_eq!(sim.cursor_calls, 0);
    assert_eq!(sim.help_calls, 0);
    assert_eq!(sim.cursor, crate::el::Cursor::Default);
    assert_eq!(sim.help.as_slice(), initial_help.as_slice());

    // First regular frame after `windowDidEndLiveResize:` sees the unchanged pre-resize cache
    // and syncs both cursor and tooltips cleanly.
    sim.step(false, crate::el::Cursor::Pointer, &resized_help);
    assert_eq!(sim.cursor_calls, 1);
    assert_eq!(sim.help_calls, 1);
    assert_eq!(sim.cursor, crate::el::Cursor::Pointer);
    assert_eq!(sim.help.as_slice(), resized_help.as_slice());

    // Steady-state frame does not re-sync unchanged values.
    sim.step(false, crate::el::Cursor::Pointer, &resized_help);
    assert_eq!(sim.cursor_calls, 1);
    assert_eq!(sim.help_calls, 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_macos_reset_cursor_rects_preserves_edge_resize_and_patch_matches() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let view = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/view.rs"),
    )
    .expect("read vendor/winit macOS view.rs")
    .replace("\r\n", "\n");
    let delegate = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/window_delegate.rs"),
    )
    .expect("read vendor/winit macOS window_delegate.rs")
    .replace("\r\n", "\n");
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");

    let start = view
        .find("fn reset_cursor_rects(&self)")
        .expect("find WinitView::reset_cursor_rects");
    let end = view[start..]
        .find("unsafe impl NSTextInputClient for WinitView")
        .map_or(view.len(), |offset| start + offset);
    let body = &view[start..end];
    assert!(
        body.contains("let is_default_arrow = cursor_state.visible && cursor_state.cursor == default_cursor();"),
        "reset_cursor_rects must detect default visible arrowCursor so NSThemeFrame owns edge-resize cursors",
    );
    assert!(
        body.contains("cursor_rect_inset_flags(window.styleMask())"),
        "reset_cursor_rects must derive edge insets from the hosting window's NSWindowStyleMask",
    );
    assert!(
        body.contains("None => {},")
            && body.contains("Some((CursorRectKind::Invisible, rect)) => {")
            && body.contains("self.addCursorRect_cursor(rect, &invisible_cursor());")
            && body.contains("Some((CursorRectKind::Custom, rect)) => {")
            && body.contains("self.addCursorRect_cursor(rect, &cursor_state.cursor);"),
        "reset_cursor_rects must skip default visible arrowCursor while preserving hidden and custom cursor rects",
    );

    let set_cursor_start = delegate
        .find("pub fn set_cursor(&self, cursor: Cursor)")
        .expect("find WindowDelegate::set_cursor");
    let set_cursor_end = delegate[set_cursor_start..]
        .find("pub fn set_cursor_grab")
        .map_or(delegate.len(), |offset| set_cursor_start + offset);
    let set_cursor_body = &delegate[set_cursor_start..set_cursor_end];
    assert!(
        set_cursor_body.contains("if view.cursor_icon() == cursor {")
            && set_cursor_body.contains("view.set_cursor_icon(cursor);")
            && set_cursor_body.contains("self.window().invalidateCursorRectsForView(&view);"),
        "WindowDelegate::set_cursor must invalidate cursor rects on non-arrow -> arrow transitions",
    );

    for needle in [
        "+    NSWindowStyleMask,",
        "+            let is_default_arrow = cursor_state.visible && cursor_state.cursor == default_cursor();",
        "+                    cursor_rect_inset_flags(window.styleMask())",
        "+            match cursor_rect_action(",
        "+                None => {},",
        "+                Some((CursorRectKind::Invisible, rect)) => {",
        "+                    self.addCursorRect_cursor(rect, &invisible_cursor());",
        "+                Some((CursorRectKind::Custom, rect)) => {",
        "+                    self.addCursorRect_cursor(rect, &cursor_state.cursor);",
        "+const MACOS_RESIZE_EDGE_INSET: f64 = 4.0;",
        "+fn cursor_rect_inset_flags(mask: NSWindowStyleMask) -> (bool, bool) {",
        "+fn cursor_rect_action(",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}

#[test]
fn macos_cursor_sync_defers_during_live_resize_and_flushes_once_on_exit() {
    let mut sync = MacosCursorSync::default();
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_sync(false), CursorSyncAction::Apply);
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Defer);

    // Repeated calls during live resize (sync_platform_core, shell_with_native_dialogs,
    // cursor move, window-event hook, focus transitions) all defer and latch Deferred.
    for _ in 0..5 {
        assert_eq!(sync.on_sync(true), CursorSyncAction::Defer);
        assert!(sync.is_deferred());
    }
    // Polling before AppKit exits live resize stays deferred.
    assert_eq!(sync.on_post_resize_poll(true), CursorSyncAction::Defer);
    assert!(sync.is_deferred());

    // Idle post-resize turn (no redraw or pointer motion) flushes exactly once.
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Apply);
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Defer);

    // If a regular frame or pointer event syncs first after live resize, the subsequent
    // idle poll does not duplicate it.
    assert_eq!(sync.on_sync(true), CursorSyncAction::Defer);
    assert_eq!(sync.on_sync(false), CursorSyncAction::Apply);
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Defer);
}

#[test]
fn macos_cursor_reassert_defers_during_live_resize_and_waits_for_full_post_resize_sync() {
    let mut sync = MacosCursorSync::default();
    assert_eq!(sync.on_reassert(false), CursorSyncAction::Apply);

    // Timer reassert mid-resize must defer and mark Deferred without advancing state.
    assert_eq!(sync.on_reassert(true), CursorSyncAction::Defer);
    assert!(sync.is_deferred());

    // Even once live resize ends, a timer wake firing before about_to_wait must not
    // reassert a potentially stale pre-resize image cursor or clear Deferred.
    assert_eq!(sync.on_reassert(false), CursorSyncAction::Defer);
    assert!(sync.is_deferred());

    // Full post-resize flush resolves the current cursor and returns to steady state.
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Apply);
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_reassert(false), CursorSyncAction::Apply);
}

#[test]
fn macos_cursor_teardown_reset_clears_deferred_state() {
    let mut sync = MacosCursorSync::default();
    assert_eq!(sync.on_sync(true), CursorSyncAction::Defer);
    assert!(sync.is_deferred());
    sync.on_teardown_reset();
    assert!(!sync.is_deferred());
    assert_eq!(sync.on_post_resize_poll(false), CursorSyncAction::Defer);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn macos_cursor_guard_covers_apply_cursor_core_and_preserves_teardown_paths() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |rel: &str| {
        std::fs::read_to_string(manifest.join(rel))
            .unwrap_or_else(|e| panic!("read {rel}: {e}"))
            .replace("\r\n", "\n")
    };

    let platform_sync = read("src/window/chrome/platform_sync.rs");
    let apply_start = platform_sync
        .find("pub(in crate::window) fn apply_cursor_core(")
        .expect("find Win::apply_cursor_core");
    let apply_end = platform_sync[apply_start..]
        .find("fn apply_cursor_core_for_live_resize(")
        .map_or(platform_sync.len(), |offset| apply_start + offset);
    let apply_body = &platform_sync[apply_start..apply_end];
    assert!(
        apply_body.contains("crate::platform::macos::in_live_resize(&self.window)")
            && apply_body.contains("self.apply_cursor_core_for_live_resize(rt, focused, in_live_resize);"),
        "Win::apply_cursor_core must guard macOS live resize centrally so shell/pointer/hook/focus callers cannot bypass it",
    );

    let reset_start = platform_sync
        .find("pub(in crate::window) fn reset_cursor_core(")
        .expect("find Win::reset_cursor_core");
    let reset_end = platform_sync[reset_start..]
        .find("fn apply_cursor_core_unchecked(")
        .map_or(platform_sync.len(), |offset| reset_start + offset);
    let reset_body = &platform_sync[reset_start..reset_end];
    assert!(
        reset_body.contains("self.native.cursor_sync.on_teardown_reset();")
            && reset_body.contains("self.apply_cursor_core_unchecked(rt, false);")
            && !reset_body.contains("in_live_resize"),
        "Win::reset_cursor_core must reset unconditionally during teardown",
    );

    let close = read("src/window/host/lifecycle/close.rs");
    assert_eq!(close.matches("reset_cursor_core(").count(), 2, "close and hide paths must use reset_cursor_core");
    assert!(!close.contains("apply_cursor_core("), "close.rs must not go through live-resize-deferred apply_cursor_core");

    let transparency = read("src/window/host/lifecycle/transparency.rs");
    assert!(transparency.contains("w.reset_cursor_core(self.app.rt());"));
    assert!(!transparency.contains("apply_cursor_core("));

    let gpu_loss = read("src/window/host/gpu_loss.rs");
    assert!(gpu_loss.contains("w.reset_cursor_core(self.app.rt());"));
    assert!(!gpu_loss.contains("apply_cursor_core("));

    let any_host = format!(
        "{}\n{}",
        read("src/window/host/any_host.rs"),
        read("src/window/host/any_host/turn.rs"),
    );
    assert!(any_host.contains("w.reassert_cursor_core();"));
    assert!(any_host.contains("w.flush_deferred_cursor_core(event_loop, self.app.rt());"));

    let os_cursor = read("src/input/cursor/os.rs");
    assert!(os_cursor.contains("crate::platform::macos::in_live_resize(&window)"));

    let macos_cursor = read("src/platform/macos/cursor.rs");
    assert!(macos_cursor.contains("sel!(columnResizeCursor)"));
    assert!(macos_cursor.contains("sel!(rowResizeCursor)"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn vendored_winit_macos_installs_mouse_moved_tracking_area_and_patch_matches() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo = std::fs::read_to_string(manifest.join("../../vendor/winit/Cargo.toml"))
        .expect("read vendor/winit/Cargo.toml")
        .replace("\r\n", "\n");
    let view = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/view.rs"),
    )
    .expect("read vendor/winit macOS view.rs")
    .replace("\r\n", "\n");
    let patch = std::fs::read_to_string(manifest.join("../../vendor/winit.patch"))
        .expect("read vendor/winit.patch")
        .replace("\r\n", "\n");

    assert!(
        cargo.contains("\"NSTrackingArea\","),
        "vendor/winit/Cargo.toml must enable the objc2-app-kit NSTrackingArea feature",
    );

    let new_start = view
        .find("pub(super) fn new(")
        .expect("find WinitView::new");
    let new_end = view[new_start..]
        .find("fn window(&self)")
        .map_or(view.len(), |offset| new_start + offset);
    let new_body = &view[new_start..new_end];
    assert!(
        new_body.contains("NSTrackingArea::initWithRect_options_owner_userInfo(")
            && new_body.contains("NSTrackingArea::alloc(),")
            && new_body.contains("NSRect::ZERO,")
            && new_body.contains("mouse_moved_tracking_options(),")
            && new_body.contains("Some(&this),")
            && new_body.contains("this.addTrackingArea(&tracking_area)"),
        "WinitView::new must install an NSTrackingArea covering the visible rect for mouseMoved:",
    );

    assert!(
        view.contains("fn mouse_moved_tracking_options() -> NSTrackingAreaOptions")
            && view.contains("NSTrackingAreaOptions::MouseMoved")
            && view.contains("NSTrackingAreaOptions::ActiveAlways")
            && view.contains("NSTrackingAreaOptions::InVisibleRect"),
        "mouse_moved_tracking_options must combine MouseMoved | ActiveAlways | InVisibleRect",
    );

    let window = std::fs::read_to_string(
        manifest.join("../../vendor/winit/src/platform_impl/macos/window.rs"),
    )
    .expect("read vendor/winit macOS window.rs")
    .replace("\r\n", "\n");
    assert!(
        view.contains("pub(super) fn mouse_motion_if_changed(&self, event: &NSEvent)"),
        "WinitView::mouse_motion_if_changed must be pub(super) for WinitWindow::sendEvent: forwarding",
    );
    assert!(
        window.contains("#[unsafe(method(sendEvent:))]")
            && window.contains("NSEventType::MouseMoved")
            && window.contains("winit_view.mouse_motion_if_changed(event)"),
        "WinitWindow::sendEvent: must forward subview MouseMoved events to WinitView::mouse_motion_if_changed",
    );

    for needle in [
        "+    \"NSTrackingArea\",",
        "+    NSTextInputContext, NSTrackingArea, NSTrackingAreaOptions, NSTrackingRectTag, NSView,",
        "+            NSTrackingArea::initWithRect_options_owner_userInfo(",
        "+                mouse_moved_tracking_options(),",
        "+        this.addTrackingArea(&tracking_area);",
        "+fn mouse_moved_tracking_options() -> NSTrackingAreaOptions {",
        "+    NSTrackingAreaOptions::MouseMoved",
        "+        | NSTrackingAreaOptions::ActiveAlways",
        "+        | NSTrackingAreaOptions::InVisibleRect",
        "+    pub(super) fn mouse_motion_if_changed(&self, event: &NSEvent) {",
        "+        #[unsafe(method(sendEvent:))]",
        "+                            winit_view.mouse_motion_if_changed(event);",
    ] {
        assert!(
            patch.contains(needle),
            "vendor/winit.patch must record `{needle}` so scripts/vendor-winit.sh preserves the fix",
        );
    }
}
