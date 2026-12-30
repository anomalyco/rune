//! In-app secure browser authentication sessions: [`Tx::open_auth`](crate::Tx::open_auth) and
//! [`Tx::open_auth_with`](crate::Tx::open_auth_with).
//!
//! iOS and macOS present `ASWebAuthenticationSession` (`AuthenticationServices.framework`), and
//! Android launches Chrome Custom Tabs (with default-browser fallback). Windows, Linux, web,
//! overlays, hidden windows, and default embedded views answer [`AuthResult::Failed`]. Headless
//! runs keep the request open until
//! [`Runtime::resolve_auth_session`](crate::Runtime::resolve_auth_session) answers it.

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;

#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)]
pub mod macos;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[doc(hidden)]
pub mod macos {
    #[inline(always)]
    #[doc(hidden)]
    pub fn forget(_sessions: &super::AuthSessions) {}
}

pub use rune_el::auth_session::{AuthResult, AuthSessionOptions};
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_el::auth_session::{
    APPLE_AUTH_ERROR_CANCELED_LOGIN, APPLE_AUTH_ERROR_DOMAIN, DoneFn, Request,
    check_callback_scheme, map_apple_auth_outcome, matches_callback_scheme,
};
#[allow(unused_imports)]
#[doc(hidden)]
pub use rune_el::runtime_pods::auth_session::{
    AuthSessions, Effect, Event, Pending, Reply, Shown, State, step,
};

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)]
pub fn show_in_window_impl(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: Waker,
) -> bool {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    {
        if let Some(window) = window
            && let Some(shown) = rt.take_auth_session(wake)
        {
            macos::show(shown, window);
        }
        false
    }
    #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
    {
        let _ = (window, wake);
        rt.refuse_auth_session("in-app authentication sessions are not supported on this platform");
        true
    }
}
