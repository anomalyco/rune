//! Platform-specific configuration structs and extension traits.
//!
//! All attribute structs and extension traits are compiled unconditionally so cross-platform code
//! and unit tests can build and verify every platform contract on any host OS.

pub mod macos;
mod macos_quit_key;
pub mod stylus;
pub mod wayland;
pub mod wayland_color;
pub mod web;
pub mod windows;
pub mod x11;
mod x11_dnd;

pub use macos::{MacOSEventLoopConfig, MacOSWindowAttributes};
pub use wayland::WaylandWindowAttributes;
pub use web::{WebCanvasHandle, WebEventLoopConfig, WebWindowAttributes};
pub use windows::{WindowsEventLoopConfig, WindowsWindowAttributes};
pub use x11::X11WindowAttributes;

/// Display server preference for Unix desktop backends (last builder call wins).
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, Hash)]
pub enum UnixBackendPreference {
    /// Auto-detect Wayland first and fall back to X11.
    #[default]
    Auto,
    /// Require Wayland.
    Wayland,
    /// Require X11.
    X11,
}

/// Shared Linux/Unix event-loop configuration stored in [`EventLoopBuilder::unix`](crate::event_loop::EventLoopBuilder::unix).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UnixEventLoopConfig {
    pub backend: UnixBackendPreference,
    pub any_thread: bool,
}

/// Hardware scancode conversion trait re-exported under `platform::scancode`.
pub mod scancode {
    pub use crate::keyboard::scancode::{
        PhysicalKeyExtScancode, from_evdev_scancode, from_macos_scancode, from_win32_scancode,
        from_xkb_keycode, to_evdev_scancode, to_macos_scancode, to_win32_scancode,
        to_win32_scancode_with_layout,
    };
}

/// Modifier-supplemental key event trait re-exported under `platform::modifier_supplement`.
pub mod modifier_supplement {
    pub use crate::keyboard::KeyEventExtModifierSupplement;
}

/// XDG/X11 startup-notification activation token extension traits.
pub mod startup_notify {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::event_loop::{ActiveEventLoop, NotSupportedError};
    use crate::window::{ActivationToken, AsyncRequestSerial, Window, WindowAttributes};

    /// Environment variable carrying X11 startup-notification tokens.
    pub const X11_STARTUP_ID_VAR: &str = "DESKTOP_STARTUP_ID";
    /// Environment variable carrying Wayland `xdg-activation-v1` tokens.
    pub const WAYLAND_ACTIVATION_TOKEN_VAR: &str = "XDG_ACTIVATION_TOKEN";

    static TOKEN_CONSUMED: AtomicBool = AtomicBool::new(false);
    static ENV_RESET_HOOK: Mutex<Option<fn()>> = Mutex::new(None);

    /// Registers a backend hook that unsets `DESKTOP_STARTUP_ID` and `XDG_ACTIVATION_TOKEN` in
    /// the process environment when [`reset_activation_token_env`] is called.
    pub fn register_env_reset_hook(hook: fn()) {
        *ENV_RESET_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Reads the startup activation token from the process environment unless already consumed
    /// via [`reset_activation_token_env`].
    pub fn read_activation_token_env(is_wayland: bool) -> Option<ActivationToken> {
        if TOKEN_CONSUMED.load(Ordering::Acquire) {
            return None;
        }
        let var = if is_wayland { WAYLAND_ACTIVATION_TOKEN_VAR } else { X11_STARTUP_ID_VAR };
        rune_core::env::var(var)
            .filter(|v| !v.is_empty())
            .map(ActivationToken::from_raw)
    }

    /// Marks startup activation tokens consumed and invokes the registered backend hook to clear
    /// `DESKTOP_STARTUP_ID` / `XDG_ACTIVATION_TOKEN` so child processes do not inherit them.
    pub fn reset_activation_token_env() {
        TOKEN_CONSUMED.store(true, Ordering::Release);
        let hook = *ENV_RESET_HOOK.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = hook {
            f();
        }
    }

    /// Startup-notification helpers on [`ActiveEventLoop`].
    pub trait EventLoopExtStartupNotify {
        /// Reads a startup activation token from the active session environment, if present.
        fn read_token_from_env(&self) -> Option<ActivationToken>;
    }

    impl EventLoopExtStartupNotify for ActiveEventLoop {
        #[inline]
        fn read_token_from_env(&self) -> Option<ActivationToken> {
            #[cfg(all(
                unix,
                not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "android",
                    target_os = "redox",
                )),
                any(feature = "wayland", feature = "wayland-core", feature = "x11"),
            ))]
            {
                self.inner.read_activation_token_from_env()
            }
            #[cfg(not(all(
                unix,
                not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "android",
                    target_os = "redox",
                )),
                any(feature = "wayland", feature = "wayland-core", feature = "x11"),
            )))]
            {
                None
            }
        }
    }

    /// Startup-notification helpers on [`Window`].
    pub trait WindowExtStartupNotify {
        /// Requests a fresh activation token asynchronously (`WindowEvent::ActivationTokenDone`).
        fn request_activation_token(&self) -> Result<AsyncRequestSerial, NotSupportedError>;
    }

    impl WindowExtStartupNotify for Window {
        #[inline]
        fn request_activation_token(&self) -> Result<AsyncRequestSerial, NotSupportedError> {
            #[cfg(all(
                unix,
                not(any(
                    target_os = "macos",
                    target_os = "ios",
                    target_os = "android",
                    target_os = "redox",
                )),
                any(feature = "wayland", feature = "wayland-core"),
            ))]
            if let Some(w) = self.inner.as_wayland() {
                return w.request_activation_token();
            }
            Err(NotSupportedError::new())
        }
    }

    /// Startup-notification builders on [`WindowAttributes`].
    pub trait WindowAttributesExtStartupNotify {
        /// Attaches a startup activation token to be applied when mapping the new window.
        fn with_activation_token(self, token: ActivationToken) -> Self;
    }

    impl WindowAttributesExtStartupNotify for WindowAttributes {
        #[inline]
        fn with_activation_token(mut self, token: ActivationToken) -> Self {
            self.activation_token = Some(token);
            self
        }
    }
}