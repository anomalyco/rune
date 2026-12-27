use crate::input::host_events;
use crate::runtime::RuntimeCore;
use crate::window::surface::Win;

/// What a built frame hands the window besides its pixels: secure input, the IME, the cursor,
/// help tags and the clipboard. With `ime_waits` the IME is left as it is (`Host::ime_waits`,
/// or on Windows GPU frames where `sync_ime` runs post-present outside `FrameStage::Redraw`
/// after releasing the DX12 `SurfaceTexture`).
#[doc(hidden)] pub fn sync_platform_core(l: &mut Win, rt: &mut RuntimeCore, secure_input: &mut crate::input::secure_input::SecureInput,
    ime: &mut host_events::ImeSync, ime_waits: bool, clipboard: &dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient, menu_scheme: crate::ColorScheme) {
    sync_platform_core_inner(l, rt, secure_input, ime, ime_waits, clipboard, menu_scheme, true);
}

/// Variant of [`sync_platform_core`] for callers that already synchronized Win32's layered help
/// tooltip before upload/present (for example drag-resize frames) so a failed popup rendered inline
/// is never retried post-present.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn sync_platform_core_without_tooltip(l: &mut Win, rt: &mut RuntimeCore, secure_input: &mut crate::input::secure_input::SecureInput,
    ime: &mut host_events::ImeSync, ime_waits: bool, clipboard: &dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient, menu_scheme: crate::ColorScheme) {
    sync_platform_core_inner(l, rt, secure_input, ime, ime_waits, clipboard, menu_scheme, false);
}

#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
fn sync_platform_core_inner(l: &mut Win, rt: &mut RuntimeCore, secure_input: &mut crate::input::secure_input::SecureInput,
    ime: &mut host_events::ImeSync, ime_waits: bool, clipboard: &dyn crate::overlay::runtime_hooks::shell_presenters::ClipboardClient, menu_scheme: crate::ColorScheme, sync_tooltip: bool) {
    let focused = l.window.has_focus();
    secure_input.set(rt.has_secure_focus() && focused);
    if focused { rune_el::hooks::set_focus_claims_menu_keys(rt.focus_claims_menu_keys()); }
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
        let no_drag = l.window.fullscreen().is_some() || (rt.has_window_modal() && !rt.has_modal_exempt());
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
        if sync_tooltip {
            let minimized = l.minimized();
            if sync_win32_help_tooltip(&mut l.native.tooltip, &l.window, minimized, rt) {
                l.request_redraw();
            }
        }
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let publish = should_publish_drop_feedback(rt.files_held());
        if l.native.drop_target.is_some() {
            if publish {
                crate::platform::wayland::drop::set_feedback(&l.window, rt.drop_feedback());
            } else {
                l.request_redraw();
            }
            for (_, op) in rt.take_drop_finishes() {
                crate::platform::wayland::drop::finish_drop(&l.window, op);
            }
        } else {
            let _ = rt.take_drop_finishes();
        }
        #[cfg(feature = "x11")]
        if l.native.x11_drag_window.is_some() {
            if !publish {
                l.request_redraw();
            } else if let Some(fb) = rt.drop_feedback() {
                use winit::platform::x11::WindowExtX11;
                l.window.set_x11_dnd_feedback_action_for_gen(
                    x11_dnd_action_from_feedback(fb),
                    l.native.x11_dnd_gen.get(),
                );
            }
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

/// Whether `rt`'s hovered drop feedback is safe to publish to Wayland/X11.
///
/// While `rt.files_held()` is `true`, a queued file enter/move is waiting one frame for the
/// freshly built tree, so `rt.drop_feedback()` still reflects the prior position.
#[inline]
#[doc(hidden)]
pub fn should_publish_drop_feedback(files_held: bool) -> bool {
    !files_held
}

/// Maps runtime [`DropFeedback`] to the X11 XDND action atom reported in `XdndStatus` and
/// `XdndFinished` (`None` when the target rejects the drag).
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "x11"))]
#[inline]
pub(crate) fn x11_dnd_action_from_feedback(
    fb: &crate::el::DropFeedback,
) -> Option<winit::platform::x11::X11DndAction> {
    use rune_transfer::drag_out::DragOperation;
    use winit::platform::x11::X11DndAction;
    let accepted = fb.accepted_operations();
    if accepted.is_empty() {
        return None;
    }
    let op = fb.operation().filter(|&op| accepted.contains(op)).or_else(|| {
        [DragOperation::Copy, DragOperation::Move, DragOperation::Link]
            .into_iter()
            .find(|&op| accepted.contains(op))
    });
    Some(match op {
        Some(DragOperation::Copy) => X11DndAction::Copy,
        Some(DragOperation::Move) => X11DndAction::Move,
        Some(DragOperation::Link) => X11DndAction::Link,
        _ => X11DndAction::Private,
    })
}

/// Synchronizes the Win32 layered `El::help` popup strictly when the owner `HWND` hosts actual
/// child `HWND`s (`GetWindow(_, GW_CHILD) != null`), keeping DirectComposition-only `Under`
/// native views on the inline swapchain path.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn sync_win32_help_tooltip(
    tooltip: &mut crate::platform::win32::tooltip::HelpTooltip,
    window: &winit::window::Window,
    minimized: bool,
    rt: &mut RuntimeCore,
) -> bool {
    if rt.help_instances().is_empty() && !tooltip.is_initialized() {
        return false;
    }
    let has_child_hwnds = crate::platform::win32::tooltip::has_child_hwnds(window);
    let visible_owner = !minimized && crate::platform::win32::is_visible(window);
    tooltip.sync_window(window, rt, has_child_hwnds, visible_owner)
}

/// Whether macOS AppKit cursor syncing should be skipped while live resize is active.
///
/// During an active AppKit live window resize (`-[NSWindow inLiveResize]`), cursor syncs from
/// synchronous resize frames, `Host::shell_with_native_dialogs`, pointer moves, window-event
/// hooks, focus transitions, and image-cursor reassert timers must not call
/// `invalidateCursorRectsForView:` or `-[NSCursor set]` mid-drag, or they can clobber AppKit's
/// active outer-edge resize cursor. Skipping leaves `OsCursor`'s last-applied state untouched so
/// the post-resize flush (or next frame / pointer event) applies any pending cursor change cleanly.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub const fn should_skip_macos_cursor_sync(in_live_resize: bool) -> bool {
    in_live_resize
}

/// Tracks whether a macOS cursor sync or image-cursor reassert was skipped while
/// `-[NSWindow inLiveResize]` was active, so `Host::about_to_wait_in_turn` flushes the cursor
/// once live resize ends even when the window is idle and the pointer has not moved.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum MacosCursorSync {
    #[default]
    Synced,
    Deferred,
}

/// Outcome of evaluating [`MacosCursorSync`] against the current live-resize flag.
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CursorSyncAction {
    Apply,
    Defer,
}

#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
impl MacosCursorSync {
    /// Whether at least one cursor sync or reassert was skipped during live resize and has not
    /// yet been flushed after resize ended.
    #[doc(hidden)] pub const fn is_deferred(self) -> bool {
        matches!(self, Self::Deferred)
    }

    /// Evaluates a cursor-sync request (`sync_platform_core`, `shell_with_native_dialogs`,
    /// pointer move, window-event hook, or focus change).
    #[doc(hidden)] pub fn on_sync(&mut self, in_live_resize: bool) -> CursorSyncAction {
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
    #[doc(hidden)] pub fn on_reassert(&mut self, in_live_resize: bool) -> CursorSyncAction {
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
    #[doc(hidden)] pub fn on_post_resize_poll(&mut self, in_live_resize: bool) -> CursorSyncAction {
        if self.is_deferred() && !should_skip_macos_cursor_sync(in_live_resize) {
            *self = Self::Synced;
            CursorSyncAction::Apply
        } else {
            CursorSyncAction::Defer
        }
    }

    /// Clears any deferred state during unconditional teardown cursor reset.
    #[doc(hidden)] pub fn on_teardown_reset(&mut self) {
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
#[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
#[doc(hidden)] pub const fn should_skip_macos_help_sync(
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
    #[doc(hidden)] pub fn apply_cursor_core(&mut self, rt: &RuntimeCore, focused: bool) {
        #[cfg(target_os = "macos")]
        {
            let in_live_resize = crate::platform::macos::in_live_resize(&self.window);
            self.apply_cursor_core_for_live_resize(rt, focused, in_live_resize);
        }
        #[cfg(not(target_os = "macos"))]
        self.apply_cursor_core_unchecked(rt, focused);
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn apply_cursor_core_for_live_resize(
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
    #[doc(hidden)] pub fn flush_deferred_cursor_core(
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
            let _ = event_loop;
        }
    }

    /// Reasserts an active macOS image cursor on timer wake unless AppKit live resize is active
    /// or a deferred post-resize cursor sync is still pending.
    #[doc(hidden)] pub fn reassert_cursor_core(&mut self) {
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
        self.cursor.reassert(&self.window);
    }

    /// Unconditionally resets the window's cursor during window hide, close, recreation, or
    /// terminal GPU loss (never deferred by macOS live-resize guarding).
    #[doc(hidden)] pub fn reset_cursor_core(&mut self, rt: &RuntimeCore) {
        #[cfg(target_os = "macos")]
        self.native.cursor_sync.on_teardown_reset();
        self.apply_cursor_core_unchecked(rt, false);
    }

    #[doc(hidden)] pub fn apply_cursor_core_unchecked(&mut self, rt: &RuntimeCore, focused: bool) {
        let want = crate::window::pointer_lock::resolve_cursor(rt.cursor(), rt.hides_cursor(), focused);
        let grabbed = focused && (rt.pointer_locked() || rt.pointer_mode().grab != crate::PointerGrab::None);
        self.cursor.apply(&self.window, want, rt.pointer().is_some() || rt.pointer_hook_inside() || grabbed);
    }
}
