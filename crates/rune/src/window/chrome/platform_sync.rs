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
        if rt.zoom() == 1.0 {
            l.native.help.sync(&l.window, rt.help_regions());
        } else {
            // Window points: the view's times its zoom.
            let regions: Vec<([f32; 4], String)> = rt.help_regions().iter().map(|(r, t)| (rt.to_window(*r), t.clone())).collect();
            l.native.help.sync(&l.window, &regions);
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
        let fullscreen = l.window.fullscreen().is_some();
        if l.native.drag_sync.needs_update(rt.commit_generation(), rt.zoom(), fullscreen, rt.animating) {
            let hits = if fullscreen { Vec::new() } else { rt.window_drag_hits() };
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

impl Win {
    /// The runtime's cursor while the pointer is in the window, the arrow once it leaves.
    /// `Hidden` needs focus, so it can't outlive the window being active.
    pub(in crate::window) fn apply_cursor_core(&mut self, rt: &RuntimeCore, focused: bool) {
        let want = crate::window::pointer_lock::resolve_cursor(rt.cursor(), rt.hides_cursor(), focused);
        let grabbed = focused && (rt.pointer_locked() || rt.pointer_mode().grab != crate::PointerGrab::None);
        self.cursor.apply(&self.window, want, rt.pointer().is_some() || grabbed);
    }
}
