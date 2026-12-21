//! Per-window system shortcut inhibition (`App::inhibit_shortcuts`, `WindowSpec::inhibit_shortcuts`,
//! `SharedWindowSpec::inhibit_shortcuts`, `Tx::set_inhibit_shortcuts`,
//! `WindowHandle::set_inhibit_shortcuts`).
//!
//! Off by default (`false`): Rune makes zero platform grabs, hooks, event taps, or protocol
//! requests unless a window explicitly opts in. While opted in, focused, visible, and not
//! minimized, each platform engages its native mechanism and releases immediately on blur, hide,
//! minimize, close, drop, or `set_inhibit_shortcuts(false)`:
//! - **Linux Wayland:** `zwp_keyboard_shortcuts_inhibit_manager_v1` on the toplevel's
//!   `wl_surface` (reusing `SharedGlobals`, reflecting compositor `active`/`inactive` events).
//! - **Linux X11 (`x11`):** `XGrabKeyboard` while focused, `XUngrabKeyboard` immediately on
//!   blur/unmap/disable.
//! - **Windows:** focused-only `WH_KEYBOARD_LL` hook forwarding intercepted system chords
//!   (`VK_LWIN`/`VK_RWIN`, `Alt+Tab`, `Alt+Esc`) into the focused window's key stream and
//!   returning non-zero to suppress OS shell handling.
//! - **macOS:** silently checks `AXIsProcessTrusted()` without prompting
//!   ([`ShortcutsInhibitStatus::PermissionRequired`] when false); when trusted and focused,
//!   installs a session `CGEventTap` forwarding intercepted shortcuts and disabling immediately
//!   on blur/resign-key/drop.
//! - **Web (`wasm32`):** `navigator.keyboard.lock()` while focused in fullscreen
//!   (`Active` on resolve, `Inactive` outside fullscreen, `Unsupported` when absent) and
//!   `navigator.keyboard.unlock()` on blur, fullscreen exit, hide, disable, or destroy.

#[doc(hidden)] pub mod machine;
#[cfg(any(target_os = "macos", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod macos;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
#[doc(hidden)] pub mod wayland;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod win32;
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
mod x11;

pub use rune_core::system_prefs::ShortcutsInhibitStatus;

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
#[doc(hidden)] pub struct InterceptedKey {
    #[doc(hidden)] pub physical: rune_el::shortcuts::PhysicalKeyCode,
    #[doc(hidden)] pub mods: crate::Mods,
    #[doc(hidden)] pub pressed: bool,
    #[doc(hidden)] pub repeat: bool,
    #[doc(hidden)] pub logical: Option<crate::Key>,
    #[doc(hidden)] pub logical_modifier: Option<crate::Modifier>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
#[doc(hidden)] pub enum AcquireError {
    Inactive,
    PermissionRequired,
    Unsupported,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl AcquireError {
    #[doc(hidden)] pub const fn status(self) -> ShortcutsInhibitStatus {
        match self {
            Self::Inactive => ShortcutsInhibitStatus::Inactive,
            Self::PermissionRequired => ShortcutsInhibitStatus::PermissionRequired,
            Self::Unsupported => ShortcutsInhibitStatus::Unsupported,
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Default)]
#[allow(dead_code)]
#[doc(hidden)] pub enum PlatformGuard {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    Mac(macos::MacGuard),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Guard),
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Wayland(wayland::WaylandGuard),
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    X11(x11::X11Guard),
}

/// Per-window system shortcut inhibition controller owned by `Host`.
///
/// Declared before `Host::win` so dropping `Host` always releases any active platform grab,
/// hook, event tap, or Wayland inhibitor strictly before the native window drops.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub struct ShortcutsInhibit {
    #[doc(hidden)] pub state: machine::State,
    guard: PlatformGuard,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ShortcutsInhibit {
    #[doc(hidden)] pub fn new(requested: bool, wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            state: machine::State::new(requested),
            guard: PlatformGuard::None,
            wake,
        }
    }

    #[doc(hidden)] pub fn set_requested(
        &mut self,
        requested: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetRequested(requested), window, wayland)
    }

    #[doc(hidden)] pub fn set_focused(
        &mut self,
        focused: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetFocused(focused), window, wayland)
    }

    #[doc(hidden)] pub fn set_visible(
        &mut self,
        visible: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        let effective = visible && window.is_some();
        self.apply_event(machine::Event::SetVisible(effective), window, wayland)
    }

    #[doc(hidden)] pub fn set_minimized(
        &mut self,
        minimized: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetMinimized(minimized), window, wayland)
    }

    /// Immediately releases any held platform grab/hook/tap/inhibitor before closing or
    /// replacing the native window (`self.win = None`).
    #[doc(hidden)] pub fn close(&mut self) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::Close, None, false)
    }

    /// Polls asynchronous platform status updates (Wayland `active`/`inactive`, macOS user tap
    /// disable) and drains any keys intercepted by Windows `WH_KEYBOARD_LL` or macOS `CGEventTap`.
    #[doc(hidden)] pub fn poll(&mut self) -> (ShortcutsInhibitStatus, Vec<InterceptedKey>) {
        #[allow(unused_mut)]
        let mut keys = Vec::new();
        #[allow(unused_mut)]
        let mut drop_dead_guard = false;
        let next_status = match &mut self.guard {
            PlatformGuard::None => None,
            #[cfg(target_os = "macos")]
            PlatformGuard::Mac(guard) => {
                keys = guard.drain_keys();
                Some(guard.poll_status())
            }
            #[cfg(target_os = "windows")]
            PlatformGuard::Win32(guard) => {
                keys = guard.drain_keys();
                None
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            PlatformGuard::Wayland(guard) => match guard.poll() {
                Ok(status) => Some(status),
                Err(()) => {
                    drop_dead_guard = true;
                    None
                }
            },
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
            PlatformGuard::X11(_) => None,
        };
        if drop_dead_guard {
            self.guard = PlatformGuard::None;
            let _ = machine::step(&mut self.state, machine::Event::Close);
        } else if let Some(status) = next_status {
            for effect in machine::step(&mut self.state, machine::Event::PlatformStatus(status)) {
                if effect == machine::Effect::Release {
                    self.guard = PlatformGuard::None;
                }
            }
        }
        (self.state.status(), keys)
    }

    fn apply_event(
        &mut self,
        event: machine::Event,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        for effect in machine::step(&mut self.state, event) {
            match effect {
                machine::Effect::Acquire => self.acquire(window, wayland),
                machine::Effect::Release => self.guard = PlatformGuard::None,
            }
        }
        self.state.status()
    }

    #[doc(hidden)] pub fn acquire(&mut self, window: Option<&winit::window::Window>, wayland: bool) {
        let Some(window) = window else {
            self.guard = PlatformGuard::None;
            let _ = machine::step(
                &mut self.state,
                machine::Event::AcquireOutcome {
                    held: false,
                    status: ShortcutsInhibitStatus::Inactive,
                },
            );
            return;
        };
        match acquire_platform(window, wayland, &self.wake) {
            Ok((guard, status)) => {
                self.guard = guard;
                let _ = machine::step(
                    &mut self.state,
                    machine::Event::AcquireOutcome { held: true, status },
                );
            }
            Err(err) => {
                self.guard = PlatformGuard::None;
                let _ = machine::step(
                    &mut self.state,
                    machine::Event::AcquireOutcome {
                        held: false,
                        status: err.status(),
                    },
                );
            }
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl Drop for ShortcutsInhibit {
    fn drop(&mut self) {
        for effect in machine::step(&mut self.state, machine::Event::Drop) {
            if effect == machine::Effect::Release {
                self.guard = PlatformGuard::None;
            }
        }
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[allow(clippy::needless_return)]
fn acquire_platform(
    window: &winit::window::Window,
    wayland: bool,
    wake: &std::sync::Arc<dyn Fn() + Send + Sync>,
) -> Result<(PlatformGuard, ShortcutsInhibitStatus), AcquireError> {
    #[cfg(target_os = "macos")]
    {
        let _ = wayland;
        return macos::MacGuard::acquire(window, wake.clone())
            .map(|(guard, status)| (PlatformGuard::Mac(guard), status));
    }
    #[cfg(target_os = "windows")]
    {
        let _ = wayland;
        return win32::Win32Guard::acquire(window, wake.clone())
            .map(|(guard, status)| (PlatformGuard::Win32(guard), status));
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        let _ = wake;
        if wayland {
            return wayland::WaylandGuard::acquire(window)
                .map(|(guard, status)| (PlatformGuard::Wayland(guard), status));
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        {
            return x11::X11Guard::acquire(window)
                .map(|(guard, status)| (PlatformGuard::X11(guard), status));
        }
        #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
        {
            let _ = window;
            return Err(AcquireError::Unsupported);
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )))]
    {
        let _ = (window, wayland, wake);
        Err(AcquireError::Unsupported)
    }
}
