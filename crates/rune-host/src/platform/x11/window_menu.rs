//! The window manager's window menu for a custom titlebar on X11, through GTK's
//! `_GTK_SHOW_WINDOW_MENU` client message, which Mutter, KWin, Xfwm and others advertise in
//! `_NET_SUPPORTED`. winit's X11 `show_window_menu` does nothing, so Rune sends it itself on the
//! shared X11 connection (`platform::x11::query`), and only when the window manager advertises it.

/// The XI2 virtual core pointer, the device GTK names in `data.l[0]` for a mouse press. Window
/// managers read only the position.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub const CORE_POINTER: u32 = 2;

/// The five 32-bit words of a `_GTK_SHOW_WINDOW_MENU` `ClientMessage`, as GTK sends them: the
/// device, then the root-window pixel the menu opens at.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn show_window_menu_data(root_x: i32, root_y: i32) -> [u32; 5] {
    [CORE_POINTER, root_x as u32, root_y as u32, 0, 0]
}

/// Whether `supported` (`_NET_SUPPORTED`'s atoms) lists `atom`.
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn advertised(supported: &[u32], atom: u32) -> bool {
    atom != 0 && supported.contains(&atom)
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod native {
    use winit::platform::x11::WindowExtX11;

    /// Where the menu opens.
    #[derive(Clone, Copy, Debug, PartialEq)]
    #[doc(hidden)] pub enum At {
        /// A pixel of the window.
        Window(i32, i32),
        /// Wherever the pointer is now.
        Pointer,
    }

    /// Whether the window manager shows `window`'s window menu on request. `false` off X11.
    #[doc(hidden)] pub fn has_window_menu(window: &winit::window::Window) -> bool {
        window.has_x11_gtk_window_menu()
    }

    /// Asks the window manager to open `window`'s window menu `at` directly on `rune-window`'s
    /// primary X11 connection.
    #[doc(hidden)] pub fn show_window_menu(window: &winit::window::Window, at: At) -> bool {
        let offset = match at {
            At::Window(x, y) => Some((x, y)),
            At::Pointer => None,
        };
        window.show_x11_window_menu_at_root_or_offset(offset)
    }
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
#[doc(hidden)] pub use native::{At, has_window_menu, show_window_menu};
