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

    let platform_sync = read("../rune-host/src/window/chrome/platform_sync.rs");
    let apply_start = platform_sync
        .find("pub fn apply_cursor_core(")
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
        .find("pub fn reset_cursor_core(")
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

    let close = read("../rune-host/src/window/host/lifecycle/close.rs");
    assert_eq!(close.matches("reset_cursor_core(").count(), 2, "close and hide paths must use reset_cursor_core");
    assert!(!close.contains("apply_cursor_core("), "close.rs must not go through live-resize-deferred apply_cursor_core");

    let transparency = read("../rune-host/src/window/host/lifecycle/transparency.rs");
    assert!(transparency.contains("w.reset_cursor_core(self.app.rt());"));
    assert!(!transparency.contains("apply_cursor_core("));

    let gpu_loss = read("../rune-host/src/window/host/gpu_loss.rs");
    assert!(gpu_loss.contains("w.reset_cursor_core(self.app.rt());"));
    assert!(!gpu_loss.contains("apply_cursor_core("));

    let any_host = format!(
        "{}\n{}",
        read("../rune-host/src/window/host/any_host.rs"),
        read("../rune-host/src/window/host/any_host/turn.rs"),
    );
    assert!(any_host.contains("w.reassert_cursor_core();"));
    assert!(any_host.contains("w.flush_deferred_cursor_core(event_loop, self.app.rt());"));

    let os_cursor = read("../rune-host/src/input/cursor/os.rs");
    assert!(
        !os_cursor.contains("PENDING")
            && !os_cursor.contains("make_pending")
            && os_cursor.contains("Cursor::Hidden => clear::set(window),")
            && os_cursor.contains("CustomCursor::from_source(source)"),
        "OsCursor must apply hidden cursors directly on demand with no deferred queue bypassing platform_sync",
    );

    let sync_start = platform_sync
        .find("pub fn sync_platform_core(")
        .expect("find sync_platform_core");
    let sync_end = platform_sync[sync_start..]
        .find("pub const fn should_skip_macos_cursor_sync(")
        .expect("find end of sync_platform_core");
    let sync_body = &platform_sync[sync_start..sync_start + sync_end];
    assert!(
        sync_body.contains("let in_live_resize = crate::platform::macos::in_live_resize(&l.window);")
            && sync_body.contains("l.apply_cursor_core_for_live_resize(rt, focused, in_live_resize);"),
        "sync_platform_core must guard macOS cursor sync on in_live_resize",
    );

    let flush_start = platform_sync
        .find("pub fn flush_deferred_cursor_core(")
        .expect("find Win::flush_deferred_cursor_core");
    let gated_body = &platform_sync[apply_end..flush_start];
    assert!(
        gated_body.contains("self.native.cursor_sync.on_sync(in_live_resize) == CursorSyncAction::Defer")
            && gated_body.contains("return;"),
        "Win::apply_cursor_core_for_live_resize must return early when on_sync defers",
    );
    let flush_end = platform_sync[flush_start..]
        .find("pub fn reassert_cursor_core(")
        .expect("find end of Win::flush_deferred_cursor_core");
    let flush_body = &platform_sync[flush_start..flush_start + flush_end];
    assert!(
        flush_body.contains("crate::platform::macos::in_live_resize(&self.window)")
            && flush_body.contains("self.native.cursor_sync.on_post_resize_poll(in_live_resize)"),
        "Win::flush_deferred_cursor_core must re-check in_live_resize before flushing",
    );

    let reassert_start = flush_start + flush_end;
    let reassert_end = platform_sync[reassert_start..]
        .find("pub fn reset_cursor_core(")
        .expect("find end of Win::reassert_cursor_core");
    let reassert_body = &platform_sync[reassert_start..reassert_start + reassert_end];
    assert!(
        reassert_body.contains("crate::platform::macos::in_live_resize(&self.window)")
            && reassert_body.contains("self.native.cursor_sync.on_reassert(in_live_resize)"),
        "Win::reassert_cursor_core must defer image-cursor reasserts while in_live_resize",
    );
    assert_eq!(
        platform_sync.matches("self.cursor.apply(").count(),
        1,
        "platform_sync.rs must funnel OsCursor::apply exclusively through apply_cursor_core_unchecked",
    );

    let macos_cursor = read("../rune-host/src/platform/macos/cursor.rs");
    assert!(
        macos_cursor
            .contains("winit::platform::macos::ns_cursor_for_icon(crate::cursor::os::icon(other))"),
        "platform::macos::cursor must delegate standard icons to rune-window's ns_cursor_for_icon",
    );
    assert!(
        macos_cursor.contains("rects.step_window_cursor(")
            && macos_cursor.contains("rects.step_reassert(")
            && os_cursor.contains("window_cursor(window, &mut self.macos_rects, next)")
            && os_cursor.contains("reassert(window, &mut self.macos_rects, image)"),
        "macOS cursor rects must be gated on per-window MacosCursorRects ownership instead of re-enabling external disableCursorRects",
    );
    let rw_macos_platform = read("../rune-window/src/platform/macos.rs");
    assert!(
        rw_macos_platform.contains("crate::macos::cursor::cursor_from_icon(icon)"),
        "rune-window ns_cursor_for_icon must forward to cursor_from_icon",
    );
    let rw_macos_cursor = read("../rune-window/src/macos/cursor.rs");
    assert!(rw_macos_cursor.contains("sel!(columnResizeCursor)"));
    assert!(rw_macos_cursor.contains("sel!(rowResizeCursor)"));
}
