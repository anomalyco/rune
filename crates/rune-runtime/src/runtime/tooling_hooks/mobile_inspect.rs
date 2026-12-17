//! Dyn-compatible host adapter and lazy `OnceLock` hook table for mobile `--inspect-socket`
//! coordinators (`platform/android` and `platform/ios`).

#![forbid(unsafe_code)]

#[cfg(any(target_os = "android", target_os = "ios"))]
use std::net::SocketAddr;
use std::sync::Arc;
#[cfg(any(target_os = "android", target_os = "ios"))]
use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;

#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::runtime::Waker;
use crate::runtime::{AppDriver, RuntimeCore};
#[cfg(any(target_os = "android", target_os = "ios"))]
use crate::time::Instant;

#[cfg(any(target_os = "android", target_os = "ios"))]
const INSPECT_TOOLING_DISABLED_ERROR: &str = "--inspect-socket requires a debug build with the default rune/json feature or the rune/tooling feature (run with --features rune/tooling)";

/// Summary metadata for one live mobile window or page exposed over `--inspect-socket`.
#[doc(hidden)] pub struct MobileWindowSummary {
    #[doc(hidden)] pub key: String,
    #[doc(hidden)] pub shown: bool,
    #[doc(hidden)] pub presented_frame: u64,
    #[doc(hidden)] pub idle: bool,
    #[doc(hidden)] pub input_denied: bool,
}

/// Live appearance and accessibility override patch forwarded to a mobile host.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct MobileAppearancePatch {
    #[doc(hidden)] pub scheme: Option<crate::ColorScheme>,
    #[doc(hidden)] pub prefer: crate::app::args::PreferPrefs,
    #[doc(hidden)] pub text_scale: Option<f32>,
}

/// Dyn-compatible mobile host adapter implemented by Android's `PageStackInspect` and iOS's
/// `IosInspectAdapter`.
#[doc(hidden)] pub trait MobileInspectTarget {
    fn windows(&self) -> Vec<MobileWindowSummary>;
    fn with_rt_dyn(&self, key: &str, f: &mut dyn FnMut(&RuntimeCore));
    fn with_rt_driver_dyn(
        &mut self,
        key: &str,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    );
    fn is_shown(&self, key: &str) -> bool;
    fn presented_frame(&self, key: &str) -> u64;
    fn is_idle(&self, key: &str) -> bool;
    fn input_denied(&self, key: &str) -> bool;
    fn apply_appearance(&mut self, key: &str, patch: MobileAppearancePatch) -> bool;
    fn request_redraw(&mut self);
    fn cancel_frame_captures(&mut self, error: crate::CaptureError);
    fn presented_counter(&self, key: &str) -> Option<Arc<AtomicU64>>;
}

/// Type-erased bound mobile `--inspect-socket` coordinator backed by
/// `tooling::inspect_socket::mobile::MobileInspectBridge`.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[doc(hidden)] pub trait MobileInspectBridge {
    fn bound_tcp_addr(&self) -> Option<SocketAddr>;
    fn next_deadline(&self) -> Option<Instant>;
    fn drain_requests(&mut self, host: &mut dyn MobileInspectTarget, now: Instant) -> bool;
    fn poll_waits(&mut self, host: &mut dyn MobileInspectTarget, now: Instant);
    fn shutdown_with_host(&mut self, host: &mut dyn MobileInspectTarget);
}

/// Owned handle to a live [`MobileInspectBridge`].
#[cfg(any(target_os = "android", target_os = "ios"))]
#[doc(hidden)] pub type MobileInspectBridgeHandle = Box<dyn MobileInspectBridge>;

/// Non-generic callbacks supplied by `crate::tooling` for mobile `--inspect-socket` hosts.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[doc(hidden)] pub struct MobileInspectHooks {
    #[doc(hidden)] pub resolve_endpoint:
        fn(Option<&str>, Option<&str>, Option<&str>) -> Result<Option<String>, String>,
    #[doc(hidden)] pub bind: fn(&str, Waker, Option<String>) -> Result<MobileInspectBridgeHandle, String>,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
static HOOKS: OnceLock<MobileInspectHooks> = OnceLock::new();

/// Registers the mobile inspect callback table. The first registration wins.
#[cfg(any(target_os = "android", target_os = "ios"))]
#[doc(hidden)] pub fn register(hooks: MobileInspectHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
fn get() -> Option<&'static MobileInspectHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static MobileInspectHooks> {
    crate::runtime::host_hooks::ensure_mobile_inspect_hooks();
    HOOKS.get()
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
#[doc(hidden)] pub fn resolve_endpoint(
    explicit: Option<&str>,
    intent_extra: Option<&str>,
    env_var: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(hooks) = get() {
        return (hooks.resolve_endpoint)(explicit, intent_extra, env_var);
    }
    let requested = explicit
        .or_else(|| intent_extra.filter(|s| !s.is_empty()))
        .or_else(|| env_var.filter(|s| !s.is_empty()));
    if requested.is_some() {
        Err(INSPECT_TOOLING_DISABLED_ERROR.to_owned())
    } else {
        Ok(None)
    }
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[inline]
#[doc(hidden)] pub fn bind(
    endpoint: &str,
    wake: Waker,
    default_window: Option<String>,
) -> Result<MobileInspectBridgeHandle, String> {
    get().map_or_else(
        || Err(INSPECT_TOOLING_DISABLED_ERROR.to_owned()),
        |hooks| (hooks.bind)(endpoint, wake, default_window),
    )
}
