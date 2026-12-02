//! Cross-platform display idle inhibition (`keep_awake`) for native windows.
//!
//! Backed by an explicit state machine ([`machine::State`]) that acquires the platform hold only
//! while the window is shown and `keep_awake` is enabled, and releases it cleanly on disable,
//! hide, close, native window recreation, or drop:
//! - **macOS:** IOKit `IOPMAssertionCreateWithName(kIOPMAssertionTypePreventUserIdleDisplaySleep)`
//! - **Windows:** `SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)`
//!   with per-thread refcounting across multiple windows
//! - **Linux Wayland:** `zwp_idle_inhibit_manager_v1.create_inhibitor(wl_surface)` via `SharedGlobals`
//! - **Linux X11:** D-Bus `org.freedesktop.ScreenSaver.Inhibit` / `UnInhibit` (when `dbus` is enabled)
//! - **Web (`wasm32`):** handled in `platform::web` via the Screen Wake Lock API

pub(crate) mod machine;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland;
#[cfg(any(target_os = "windows", test))]
pub(crate) mod win32;
#[cfg(all(target_os = "linux", feature = "dbus", x11))]
mod x11;

#[cfg(not(target_arch = "wasm32"))]
use machine::{Effect, Event, State, step};

#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
#[allow(dead_code)] // Variants hold RAII platform guards for their Drop impls.
enum PlatformGuard {
    #[default]
    None,
    #[cfg(target_os = "macos")]
    Mac(macos::MacGuard),
    #[cfg(target_os = "windows")]
    Win32(win32::Win32Guard),
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    Wayland(wayland::WaylandGuard),
    #[cfg(all(target_os = "linux", feature = "dbus", x11))]
    X11(x11::X11Guard),
}

/// Per-window idle-inhibit controller owned by `Host`.
///
/// Declared before `Host::win` so dropping `Host` always releases the platform hold (and
/// destroys any Wayland `zwp_idle_inhibitor_v1`) strictly before the native window drops.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct IdleInhibit {
    state: State,
    guard: PlatformGuard,
    logged_failure: bool,
    reason: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl IdleInhibit {
    pub(crate) fn new(requested: bool, reason: impl Into<String>) -> Self {
        Self {
            state: State::new(requested),
            guard: PlatformGuard::None,
            logged_failure: false,
            reason: reason.into(),
        }
    }

    /// Updates whether keep-awake is requested for this window, acquiring or releasing the
    /// platform hold immediately when the window is currently shown.
    pub(crate) fn set_requested(
        &mut self,
        requested: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) {
        self.apply_event(Event::SetRequested(requested), window, wayland);
    }

    /// Synchronizes visibility/surface availability with the state machine.
    pub(crate) fn set_shown(
        &mut self,
        shown: bool,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) {
        let event = if shown && window.is_some() { Event::Shown } else { Event::Hidden };
        self.apply_event(event, window, wayland);
    }

    /// Releases any active platform hold while remembering `requested` for a future show.
    /// Call before destroying or replacing the native window (`self.win = None`).
    pub(crate) fn release(&mut self) {
        self.apply_event(Event::Hidden, None, false);
    }

    fn apply_event(
        &mut self,
        event: Event,
        window: Option<&winit::window::Window>,
        wayland: bool,
    ) {
        for effect in step(&mut self.state, event) {
            match effect {
                Effect::Acquire => self.acquire(window, wayland),
                Effect::Release => self.guard = PlatformGuard::None,
            }
        }
    }

    fn acquire(&mut self, window: Option<&winit::window::Window>, wayland: bool) {
        match acquire_platform(window, wayland, &self.reason) {
            Ok(guard) => {
                self.guard = guard;
            }
            Err(err) => {
                self.guard = PlatformGuard::None;
                let _ = step(&mut self.state, Event::AcquireFailed);
                if !self.logged_failure {
                    self.logged_failure = true;
                    eprintln!("rune: keep_awake unavailable: {err}");
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for IdleInhibit {
    fn drop(&mut self) {
        for effect in step(&mut self.state, Event::Drop) {
            if effect == Effect::Release {
                self.guard = PlatformGuard::None;
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::needless_return)]
fn acquire_platform(
    window: Option<&winit::window::Window>,
    wayland: bool,
    reason: &str,
) -> Result<PlatformGuard, String> {
    #[cfg(target_os = "macos")]
    {
        let _ = (window, wayland);
        return macos::MacGuard::acquire(reason).map(PlatformGuard::Mac);
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (window, wayland, reason);
        return win32::Win32Guard::acquire()
            .map(PlatformGuard::Win32)
            .map_err(str::to_owned);
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        if wayland {
            let window = window.ok_or_else(|| "Wayland window unavailable".to_owned())?;
            return wayland::WaylandGuard::acquire(window)
                .map(PlatformGuard::Wayland)
                .map_err(str::to_owned);
        }
        #[cfg(all(target_os = "linux", feature = "dbus", x11))]
        {
            let app = crate::tooling::app_id().unwrap_or("rune");
            return x11::X11Guard::acquire(app, reason)
                .map(PlatformGuard::X11)
                .map_err(str::to_owned);
        }
        #[cfg(not(all(target_os = "linux", feature = "dbus", x11)))]
        {
            let _ = (window, reason);
            return Ok(PlatformGuard::None);
        }
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    )))]
    {
        let _ = (window, wayland, reason);
        Ok(PlatformGuard::None)
    }
}

#[cfg(test)]
#[path = "idle_inhibit/tests.rs"]
mod tests;
