use crate::input::host_events;
use crate::runtime::RuntimeCore;
use crate::window::surface::Win;

/// What a built frame hands the window besides its pixels: secure input, the IME, the cursor,
/// help tags and the clipboard. With `ime_waits` the IME is left as it is (`Host::ime_waits`,
/// or on Windows GPU frames where `sync_ime` runs post-present outside `FrameStage::Redraw`
/// after releasing the DX12 `SurfaceTexture`).
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
pub(in crate::window) fn sync_platform_core(l: &mut Win, rt: &mut RuntimeCore, secure_input: &mut crate::input::secure_input::SecureInput,
    ime: &mut host_events::ImeSync, ime_waits: bool, clipboard: &crate::clipboard::Client, menu_scheme: crate::ColorScheme) {
    let focused = l.window.has_focus();
    secure_input.set(rt.has_secure_focus() && focused);
    l.apply_pointer_lock_core(rt, focused);
    #[cfg(target_os = "macos")]
    let in_live_resize = crate::platform::macos::in_live_resize(&l.window);
    #[cfg(target_os = "macos")]
    l.apply_cursor_core_for_live_resize(rt, focused, in_live_resize);
    #[cfg(not(target_os = "macos"))]
    l.apply_cursor_core(rt, focused);
    #[cfg(target_os = "macos")]
    {
        crate::platform::macos::drop::set_feedback(&l.window, rt.drop_feedback());
        let skip_help = should_skip_macos_help_sync(
            rt.animating,
            rt.a11y_scroll_active(),
            rt.is_app_dragging(),
            rt.has_active_drag_out(),
            rt.pointer_mode().grab != crate::PointerGrab::None,
            in_live_resize,
        );
        if !skip_help {
            l.native.help.sync(&l.window, rt.help_regions(), rt.zoom());
        }
        if let Some(cmd) = rt.take_native_view_focus_command() {
            l.native.native_views.schedule_focus(cmd);
        }
    }
    // The process has one menu theme: the active window's, so its window menu matches it.
    #[cfg(target_os = "windows")]
    {
        if focused {
            let mode = crate::platform::win32::dark_mode::menu_theme_for_window(
                menu_scheme,
                rt.backdrop_dark(),
                rt.env.system_dark,
            );
            crate::platform::win32::dark_mode::set_menu_theme(mode);
        }
        crate::platform::win32::drop_target::set_feedback(&l.window, rt.drop_feedback());
        let no_drag = l.window.fullscreen().is_some() || rt.has_window_modal();
        if l.native.drag_sync.needs_update(
            rt.commit_generation(),
            rt.drag_hit_gen(),
            rt.zoom(),
            rt.env.scale,
            rt.viewport,
            no_drag,
        ) {
            let hits = if no_drag { Vec::new() } else { rt.window_drag_hits() };
            if let Some(frame) = &l.native.frame {
                frame.set_drag_hits(hits);
            } else if let Some(regions) = &l.native.drag_regions {
                regions.set(hits);
            } else if !hits.is_empty() {
                l.native.drag_regions = crate::platform::win32::DragRegions::install(&l.window, hits);
            }
        }
        if let Some(cmd) = rt.take_native_view_focus_command() {
            l.native.native_views.schedule_focus(cmd);
        }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        if l.native.drop_target.is_some() {
            crate::platform::wayland::drop::set_feedback(&l.window, rt.drop_feedback());
            for (_, op) in rt.take_drop_finishes() {
                crate::platform::wayland::drop::finish_drop(&l.window, op);
            }
        } else {
            let _ = rt.take_drop_finishes();
        }
        if let Some(cmd) = rt.take_native_view_focus_command() {
            l.native.native_views.schedule_focus(cmd);
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = rt.take_drop_finishes();
    clipboard.flush_core(rt);
    if !ime_waits { host_events::sync_ime(&l.window, rt, ime, focused); }
}

/// Whether macOS AppKit cursor syncing should be skipped while live resize is active.
///
/// During an active AppKit live window resize (`-[NSWindow inLiveResize]`), cursor syncs from
/// synchronous resize frames, `Host::shell_with_native_dialogs`, pointer moves, window-event
/// hooks, focus transitions, and image-cursor reassert timers must not call
/// `invalidateCursorRectsForView:` or `-[NSCursor set]` mid-drag, or they can clobber AppKit's
/// active outer-edge resize cursor. Skipping leaves `OsCursor`'s last-applied state untouched so
/// the post-resize flush (or next frame / pointer event) applies any pending cursor change cleanly.
#[cfg(any(test, target_os = "macos"))]
pub(super) const fn should_skip_macos_cursor_sync(in_live_resize: bool) -> bool {
    in_live_resize
}

/// Tracks whether a macOS cursor sync or image-cursor reassert was skipped while
/// `-[NSWindow inLiveResize]` was active, so `Host::about_to_wait_in_turn` flushes the cursor
/// once live resize ends even when the window is idle and the pointer has not moved.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::window) enum MacosCursorSync {
    #[default]
    Synced,
    Deferred,
}

/// Outcome of evaluating [`MacosCursorSync`] against the current live-resize flag.
#[cfg(any(test, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CursorSyncAction {
    Apply,
    Defer,
}

#[cfg(any(test, target_os = "macos"))]
impl MacosCursorSync {
    /// Whether at least one cursor sync or reassert was skipped during live resize and has not
    /// yet been flushed after resize ended.
    pub(super) const fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred)
    }

    /// Evaluates a cursor-sync request (`sync_platform_core`, `shell_with_native_dialogs`,
    /// pointer move, window-event hook, or focus change).
    pub(super) fn on_sync(&mut self, in_live_resize: bool) -> CursorSyncAction {
        if should_skip_macos_cursor_sync(in_live_resize) {
            *self = Self::Deferred;
            CursorSyncAction::Defer
        } else {
            *self = Self::Synced;
            CursorSyncAction::Apply
        }
    }

    /// Evaluates a timer-driven image-cursor reassert. Never clears a pending `Deferred` state
    /// on its own so a stale pre-resize image cursor is not reasserted before the full
    /// post-resize cursor sync resolves `rt.cursor()`.
    pub(super) fn on_reassert(&mut self, in_live_resize: bool) -> CursorSyncAction {
        if should_skip_macos_cursor_sync(in_live_resize) {
            *self = Self::Deferred;
            CursorSyncAction::Defer
        } else if self.is_deferred() {
            CursorSyncAction::Defer
        } else {
            CursorSyncAction::Apply
        }
    }

    /// Consumes a deferred sync once AppKit has exited live resize (called from
    /// `Host::about_to_wait_in_turn`).
    pub(super) fn on_post_resize_poll(&mut self, in_live_resize: bool) -> CursorSyncAction {
        if self.is_deferred() && !should_skip_macos_cursor_sync(in_live_resize) {
            *self = Self::Synced;
            CursorSyncAction::Apply
        } else {
            CursorSyncAction::Defer
        }
    }

    /// Clears any deferred state during unconditional teardown cursor reset.
    pub(super) fn on_teardown_reset(&mut self) {
        *self = Self::Synced;
    }
}

/// Whether macOS AppKit tooltip rect syncing should be skipped for this frame.
///
/// Tooltips never pop up during active scroll motion, pointer drags, or AppKit live window resize.
/// Skipping during live resize avoids `removeToolTip:` / `addToolTipRect:` churn against AppKit's
/// tracking-rect table on every resize pixel. Scroll skipping requires `animating` so the settling
/// frame (where `animating` returns to `false`) is guaranteed to re-sync the final tooltip
/// positions; drags produce a follow-up frame on release, and `NativeHelp` keeps the last synced
/// regions unchanged while skipped so the next regular frame after live resize re-syncs cleanly.
#[cfg(any(test, target_os = "macos"))]
pub(super) const fn should_skip_macos_help_sync(
    animating: bool,
    scrolling: bool,
    app_dragging: bool,
    drag_out: bool,
    pointer_grabbed: bool,
    in_live_resize: bool,
) -> bool {
    (animating && scrolling) || app_dragging || drag_out || pointer_grabbed || in_live_resize
}

impl Win {
    /// The runtime's cursor while the pointer is in the window, the arrow once it leaves.
    /// `Hidden` needs focus, so it can't outlive the window being active.
    ///
    /// On macOS, defers while `-[NSWindow inLiveResize]` is active without advancing
    /// `OsCursor`'s applied snapshot so callers outside `sync_platform_core` cannot call
    /// `invalidateCursorRectsForView:` mid-resize.
    pub(in crate::window) fn apply_cursor_core(&mut self, rt: &RuntimeCore, focused: bool) {
        #[cfg(target_os = "macos")]
        {
            let in_live_resize = crate::platform::macos::in_live_resize(&self.window);
            self.apply_cursor_core_for_live_resize(rt, focused, in_live_resize);
        }
        #[cfg(not(target_os = "macos"))]
        self.apply_cursor_core_unchecked(rt, focused);
    }

    #[cfg(target_os = "macos")]
    fn apply_cursor_core_for_live_resize(
        &mut self,
        rt: &RuntimeCore,
        focused: bool,
        in_live_resize: bool,
    ) {
        if self.native.cursor_sync.on_sync(in_live_resize) == CursorSyncAction::Defer {
            return;
        }
        self.apply_cursor_core_unchecked(rt, focused);
    }

    /// Flushes a macOS cursor sync deferred during live resize once `-[NSWindow inLiveResize]`
    /// clears, even when the window is idle and receives no redraw or pointer motion.
    #[cfg(target_os = "macos")]
    pub(in crate::window) fn flush_deferred_cursor_core(
        &mut self,
        event_loop: &winit::event_loop::ActiveEventLoop,
        rt: &RuntimeCore,
    ) {
        if !self.native.cursor_sync.is_deferred() {
            return;
        }
        let in_live_resize = crate::platform::macos::in_live_resize(&self.window);
        if self.native.cursor_sync.on_post_resize_poll(in_live_resize) == CursorSyncAction::Apply {
            let focused = self.window.has_focus();
            self.apply_cursor_core_unchecked(rt, focused);
            crate::cursor::os::make_pending(event_loop);
        }
    }

    /// Reasserts an active macOS image cursor on timer wake unless AppKit live resize is active
    /// or a deferred post-resize cursor sync is still pending.
    pub(in crate::window) fn reassert_cursor_core(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.cursor.holds_image_cursor() {
                return;
            }
            let in_live_resize = crate::platform::macos::in_live_resize(&self.window);
            if self.native.cursor_sync.on_reassert(in_live_resize) == CursorSyncAction::Defer {
                return;
            }
        }
        self.cursor.reassert();
    }

    /// Unconditionally resets the window's cursor during window hide, close, recreation, or
    /// terminal GPU loss (never deferred by macOS live-resize guarding).
    pub(in crate::window) fn reset_cursor_core(&mut self, rt: &RuntimeCore) {
        #[cfg(target_os = "macos")]
        self.native.cursor_sync.on_teardown_reset();
        self.apply_cursor_core_unchecked(rt, false);
    }

    fn apply_cursor_core_unchecked(&mut self, rt: &RuntimeCore, focused: bool) {
        let want = crate::window::pointer_lock::resolve_cursor(rt.cursor(), rt.hides_cursor(), focused);
        let grabbed = focused && (rt.pointer_locked() || rt.pointer_mode().grab != crate::PointerGrab::None);
        self.cursor.apply(&self.window, want, rt.pointer().is_some() || rt.pointer_hook_inside() || grabbed);
    }
}

#[cfg(test)]
mod tests {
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
}
