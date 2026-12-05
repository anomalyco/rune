use crate::input::host_events;
use crate::runtime::RuntimeCore;
use crate::window::surface::Win;

/// What a built frame hands the window besides its pixels: secure input, the IME, the cursor,
/// help tags and the clipboard. With `ime_waits` the IME is left as it is (`Host::ime_waits`).
#[cfg_attr(not(target_os = "windows"), allow(unused_variables))]
pub(in crate::window) fn sync_platform_core(l: &mut Win, rt: &mut RuntimeCore, secure_input: &mut crate::input::secure_input::SecureInput,
    ime: &mut host_events::ImeSync, ime_waits: bool, clipboard: &crate::clipboard::Client, menu_scheme: crate::ColorScheme) {
    let focused = l.window.has_focus();
    secure_input.set(rt.has_secure_focus() && focused);
    l.apply_pointer_lock_core(rt, focused);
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
        );
        if !skip_help {
            l.native.help.sync(&l.window, rt.help_regions(), rt.zoom());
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
            rt.tree.drag_hit_gen,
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
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = rt.take_drop_finishes();
    clipboard.flush_core(rt);
    if !ime_waits { host_events::sync_ime(&l.window, rt, ime, focused); }
}

/// Whether macOS AppKit tooltip rect syncing should be skipped for this frame.
///
/// Tooltips never pop up during active scroll motion or pointer drags. Scroll skipping requires
/// `animating` so the settling frame (where `animating` returns to `false`) is guaranteed to
/// re-sync the final tooltip positions; drags always produce a follow-up frame on release.
#[cfg(any(test, target_os = "macos"))]
pub(super) fn should_skip_macos_help_sync(
    animating: bool,
    scrolling: bool,
    app_dragging: bool,
    drag_out: bool,
    pointer_grabbed: bool,
) -> bool {
    (animating && scrolling) || app_dragging || drag_out || pointer_grabbed
}

impl Win {
    /// The runtime's cursor while the pointer is in the window, the arrow once it leaves.
    /// `Hidden` needs focus, so it can't outlive the window being active.
    pub(in crate::window) fn apply_cursor_core(&mut self, rt: &RuntimeCore, focused: bool) {
        let want = crate::window::pointer_lock::resolve_cursor(rt.cursor(), rt.hides_cursor(), focused);
        let grabbed = focused && (rt.pointer_locked() || rt.pointer_mode().grab != crate::PointerGrab::None);
        self.cursor.apply(&self.window, want, rt.pointer().is_some() || grabbed);
    }
}

#[cfg(test)]
mod tests {
    use super::should_skip_macos_help_sync;

    #[test]
    fn macos_help_sync_skips_active_scroll_and_drags_but_runs_on_settle() {
        assert!(!should_skip_macos_help_sync(false, false, false, false, false));
        assert!(should_skip_macos_help_sync(true, true, false, false, false));
        // Settled frame with latched hand.scrolling still syncs so tooltips never stay stale.
        assert!(!should_skip_macos_help_sync(false, true, false, false, false));
        // Non-scroll animation keeps syncing.
        assert!(!should_skip_macos_help_sync(true, false, false, false, false));
        assert!(should_skip_macos_help_sync(false, false, true, false, false));
        assert!(should_skip_macos_help_sync(false, false, false, true, false));
        assert!(should_skip_macos_help_sync(false, false, false, false, true));
    }
}
