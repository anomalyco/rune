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

pub(crate) mod machine;
#[cfg(any(target_os = "macos", test))]
pub(crate) mod macos;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland;
#[cfg(any(target_os = "windows", test))]
pub(crate) mod win32;
#[cfg(x11)]
mod x11;

/// Live platform status of per-window system shortcut inhibition, read via
/// [`Cx::shortcuts_inhibit_status`](crate::Cx::shortcuts_inhibit_status).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ShortcutsInhibitStatus {
    /// System shortcut inhibition is not currently active (not requested, window unfocused,
    /// hidden, minimized, closed, compositor inactive, or web outside fullscreen).
    #[default]
    Inactive,
    /// System shortcut inhibition is active for this focused window.
    Active,
    /// System shortcut inhibition requires an OS permission that is not currently granted (for
    /// example macOS Accessibility trust). Rune checks trust without prompting.
    PermissionRequired,
    /// The current platform, display server, or browser does not support inhibiting system
    /// shortcuts.
    Unsupported,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "windows", target_os = "macos")), allow(dead_code))]
pub(crate) struct InterceptedKey {
    pub(crate) physical: crate::PhysicalKeyCode,
    pub(crate) mods: crate::Mods,
    pub(crate) pressed: bool,
    pub(crate) repeat: bool,
    pub(crate) logical: Option<crate::Key>,
    pub(crate) logical_modifier: Option<crate::Modifier>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum AcquireError {
    Inactive,
    PermissionRequired,
    Unsupported,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl AcquireError {
    const fn status(self) -> ShortcutsInhibitStatus {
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
enum PlatformGuard {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    Mac(macos::MacGuard),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Guard),
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Wayland(wayland::WaylandGuard),
    #[cfg(x11)]
    X11(x11::X11Guard),
}

/// Per-window system shortcut inhibition controller owned by `Host`.
///
/// Declared before `Host::win` so dropping `Host` always releases any active platform grab,
/// hook, event tap, or Wayland inhibitor strictly before the native window drops.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
pub(crate) struct ShortcutsInhibit {
    state: machine::State,
    guard: PlatformGuard,
    wake: std::sync::Arc<dyn Fn() + Send + Sync>,
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl ShortcutsInhibit {
    pub(crate) fn new(requested: bool, wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            state: machine::State::new(requested),
            guard: PlatformGuard::None,
            wake,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) const fn status(&self) -> ShortcutsInhibitStatus {
        self.state.status()
    }

    pub(crate) fn set_requested(
        &mut self,
        requested: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetRequested(requested), window, wayland)
    }

    pub(crate) fn set_focused(
        &mut self,
        focused: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetFocused(focused), window, wayland)
    }

    pub(crate) fn set_visible(
        &mut self,
        visible: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        let effective = visible && window.is_some();
        self.apply_event(machine::Event::SetVisible(effective), window, wayland)
    }

    pub(crate) fn set_minimized(
        &mut self,
        minimized: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::SetMinimized(minimized), window, wayland)
    }

    /// Immediately releases any held platform grab/hook/tap/inhibitor before closing or
    /// replacing the native window (`self.win = None`).
    pub(crate) fn close(&mut self) -> ShortcutsInhibitStatus {
        self.apply_event(machine::Event::Close, None, false)
    }

    /// Polls asynchronous platform status updates (Wayland `active`/`inactive`, macOS user tap
    /// disable) and drains any keys intercepted by Windows `WH_KEYBOARD_LL` or macOS `CGEventTap`.
    pub(crate) fn poll(&mut self) -> (ShortcutsInhibitStatus, Vec<InterceptedKey>) {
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
            #[cfg(x11)]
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

    fn acquire(&mut self, window: Option<&winit::window::Window>, wayland: bool) {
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
        #[cfg(x11)]
        {
            return x11::X11Guard::acquire(window)
                .map(|(guard, status)| (PlatformGuard::X11(guard), status));
        }
        #[cfg(not(x11))]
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

#[cfg(test)]
mod tests;