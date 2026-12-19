//! The system's share sheet: [`Tx::share`](crate::Tx::share). iOS shows `UIActivityViewController`, macOS an
//! `NSSharingServicePicker` beside the element it is anchored to, Android `Intent.createChooser`
//! (serving local files read-only through `dev.rune.RuneShareProvider`), and the web
//! `navigator.share` where the browser has it. Windows, Linux, overlays and embedded views without
//! host support answer [`ShareError::Unsupported`]. Headless runs keep the request until a test or
//! driver answers it with [`Runtime::resolve_share`](crate::Runtime::resolve_share).

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
use crate::runtime::Waker;

#[doc(hidden)] pub mod incoming;
#[cfg(all(feature = "desktop-shell", target_os = "macos"))]
#[doc(hidden)] pub mod macos;
#[cfg(all(not(feature = "desktop-shell"), target_os = "macos"))]
#[doc(hidden)] pub mod macos {
    #[inline(always)]
    #[doc(hidden)] pub fn forget(_sharing: &super::Sharing) {}
}
#[cfg(all(feature = "desktop-shell", target_arch = "wasm32"))]
#[doc(hidden)] pub mod web;
#[cfg(all(not(feature = "desktop-shell"), target_arch = "wasm32"))]
#[doc(hidden)] pub mod web {
    #[inline(always)]
    #[doc(hidden)] pub fn show(shown: super::Shown) {
        shown.reply.send(Err(super::ShareError::Unsupported(
            "share sheet requires the `desktop-shell` feature".into(),
        )));
    }
}

pub use incoming::SharedContent;

pub use rune_el::share::{Share, ShareError, ShareResult};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::share::{DoneFn, Request};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::runtime_pods::share::{Effect, Event, Pending, Sharing, State, step};
#[cfg(any(test, feature = "test-hooks", target_os = "ios", target_os = "macos", target_os = "android", target_arch = "wasm32"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_el::runtime_pods::share::{Reply, Shown};

/// Shows a window's requested share through `SHARE_HOOK`: no-op when no share API was used.
/// Returns `true` when an answer was queued immediately and the window should redraw to deliver it.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn show_in_window(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: impl FnOnce() -> Waker,
) -> bool {
    crate::runtime::hooks::share_show_in_window(rt, window.map(|w| w as &dyn std::any::Any), wake)
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn show_in_window_impl(
    rt: &mut crate::runtime::RuntimeCore,
    window: Option<&winit::window::Window>,
    wake: Waker,
) -> bool {
    #[cfg(all(feature = "desktop-shell", target_os = "macos"))]
    {
        if let Some(window) = window
            && let Some(shown) = rt.take_share(wake)
        {
            macos::show(shown, window);
        }
        false
    }
    #[cfg(not(all(feature = "desktop-shell", target_os = "macos")))]
    {
        let _ = (window, wake);
        rt.refuse_share("this platform has no share sheet Rune can show");
        true
    }
}
