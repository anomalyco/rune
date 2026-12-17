//! Lazy `OnceLock` hook table and lowered PODs decoupling shared host `platform` code (and the
//! future `rune-host` crate) from mobile/web target shells (`platform::{web, web_math, android,
//! ios}`).
//!
//! Callers inside `platform` (`platform/hour_cycle.rs` and `platform/languages.rs`) route through
//! [`web_system_hour_cycle`] and [`web_preferred_languages`] immediately. Out-of-fence callers in
//! `app/`, `window/`, `render/`, `input/`, `runtime/host_hooks_bootstrap.rs`, and `lib.rs` keep
//! compiling against their existing `platform::{web, web_math, android, ios}` re-exports until
//! they switch onto these wrappers and `register_bootstrap` in the follow-up extraction PR.
//!
//! Generic `App<S>` entrypoints (`platform::{web, android, ios}::run`) and target-owned stateful
//! structs (`web::health::WebRestore`, `web_math::in_canvas::{PendingWebOverlay,
//! WebOverlayBuilder, WebOverlayDefaults, PendingInCanvasWindow}`, `web::PendingIsland`, and
//! `android::stack::PageEntry`) remain in their target modules until those out-of-fence call sites
//! are erased alongside `app/` and `window/spec/erased.rs`.
//!
//! # Publication order
//!
//! Companion hook tables (such as `rune_render::WebHostServices` on `wasm32`) must be published
//! before calling [`register`] so no reader can observe [`TargetHostHooks`] while a companion slot
//! is still empty.

#![forbid(unsafe_code)]

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
use std::sync::OnceLock;

#[cfg(target_arch = "wasm32")]
use crate::app::IslandMemory;
#[cfg(target_os = "android")]
use crate::window::spec::{AnyWindowSpec, Display};

#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod android;
#[cfg(any(target_os = "android", target_os = "ios", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod incoming;
#[cfg(target_os = "ios")]
#[doc(hidden)] pub mod ios;
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub mod web;

#[cfg(target_os = "android")]
#[doc(hidden)] pub use android::AndroidDrawTarget;
#[cfg(any(target_os = "android", test, feature = "test-hooks"))]
#[doc(hidden)] pub use android::{AndroidPageState, ErasedAndroidPage};
#[cfg(any(target_os = "android", target_os = "ios", test, feature = "test-hooks"))]
#[doc(hidden)] pub use incoming::MobileIncomingSinks;
#[cfg(target_os = "ios")]
#[doc(hidden)] pub use ios::{ErasedIosApp, IosAppState, IosRuntimeTarget, PreparedIosApp};

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use web::app::{ErasedWebApp, ErasedWebIsland};
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use web::overlay::{
    PendingWebOverlay, WebOverlayBuilder, WebOverlayDefaults, make_pending_web_overlay,
};
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub use web::window::PendingInCanvasWindow;

/// Type-erased callback restoring Rune's web device-lost / uncaptured-error handlers.
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub type WebRestoreHook = std::sync::Arc<dyn Fn(&rune_gpu::Device) + Send + Sync>;

/// Negotiated WebGPU canvas swapchain format/usage profile from the detached-canvas probe.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct WebGpuCanvasProfile {
    pub format_override: Option<rune_gpu::TextureFormat>,
    pub allow_copy_usage: bool,
}

#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
impl Default for WebGpuCanvasProfile {
    fn default() -> Self {
        Self {
            format_override: None,
            allow_copy_usage: true,
        }
    }
}

/// Decoded Safari/WebKit trackpad `GestureEvent` sample ready for host dispatch.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct WebGestureEvent {
    pub phase: crate::GesturePhase,
    pub scale_delta: f32,
    pub rotation_deg: f32,
    pub point: Option<(f32, f32)>,
    pub cancelled: bool,
}

/// Non-generic target-shell callbacks supplied by `platform::{web, android, ios}` (or a future
/// `rune-shell` crate).
#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
#[allow(dead_code)]
#[doc(hidden)] pub struct TargetHostHooks {
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_sample_primary_memory: fn(u64) -> Option<IslandMemory>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_sample_island_memory: fn(u64) -> Option<IslandMemory>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_notify_opened: fn(),
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_system_hour_cycle: fn() -> String,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_preferred_languages: fn() -> js_sys::Array,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_object_url: fn(&[u8], &str) -> String,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_revoke_url: fn(&str),
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_set_cursor: fn(&web_sys::HtmlCanvasElement, &str),
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_push_owned_scopes: fn(&rune_gpu::Device) -> Option<rune_render::WebScopes>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_device_summary: fn(&rune_gpu::Device) -> String,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_restore_webgpu: fn(&rune_gpu::Device),
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_current_url: fn() -> Option<String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_push_url_resolved: fn(&str) -> Result<String, String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_replace_url_resolved: fn(&str) -> Result<String, String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_safe_area: fn() -> [f32; 4],
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_hover_none: fn() -> bool,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_touch_controls: fn() -> bool,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_run_app: fn(ErasedWebApp) -> Result<(), String>,
    #[cfg(target_arch = "wasm32")]
    #[doc(hidden)] pub web_report_island_error: fn(&str, &str),
    #[cfg(all(target_arch = "wasm32", debug_assertions))]
    #[doc(hidden)] pub web_take_dev_state: fn(&str) -> Option<Vec<u8>>,
    #[cfg(target_os = "android")]
    #[doc(hidden)] pub android_run_windows:
        fn(Box<dyn FnOnce(&[Display]) -> Vec<AnyWindowSpec>>, Option<String>) -> Result<(), String>,
    #[cfg(target_os = "android")]
    #[doc(hidden)] pub android_notify_opened: fn(),
    #[cfg(target_os = "ios")]
    #[doc(hidden)] pub ios_register_remote_notifications: fn(),
}

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
static HOOKS: OnceLock<TargetHostHooks> = OnceLock::new();

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
static BOOTSTRAP: OnceLock<fn()> = OnceLock::new();

/// Registers the lazy target-host hook bootstrap callback. The first registration wins.
#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
#[allow(dead_code)]
#[doc(hidden)] pub fn register_bootstrap(boot: fn()) {
    BOOTSTRAP.get_or_init(|| boot);
}

/// Registers the target-host callback table. The first registration wins.
///
/// Publish any companion hook tables (such as `rune_render::WebHostServices`) before calling this
/// function.
#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[doc(hidden)] pub fn register(hooks: TargetHostHooks) {
    HOOKS.get_or_init(|| hooks);
}

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[inline]
fn get() -> Option<&'static TargetHostHooks> {
    if let Some(hooks) = HOOKS.get() {
        return Some(hooks);
    }
    register_default()
}

#[cfg(any(target_arch = "wasm32", target_os = "android", target_os = "ios"))]
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[cold]
#[inline(never)]
fn register_default() -> Option<&'static TargetHostHooks> {
    if BOOTSTRAP.get().is_none() {
        #[cfg(target_arch = "wasm32")]
        ensure_wasm_el_hooks();
        #[cfg(not(target_arch = "wasm32"))]
        rune_runtime::runtime::host_hooks::ensure_el_hooks();
    }
    if let Some(boot) = BOOTSTRAP.get() {
        boot();
    }
    HOOKS.get()
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)] pub fn web_system_hour_cycle() -> String {
    get().map_or_else(String::new, |hooks| (hooks.web_system_hour_cycle)())
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)] pub fn web_preferred_languages() -> js_sys::Array {
    get().map_or_else(js_sys::Array::new, |hooks| {
        (hooks.web_preferred_languages)()
    })
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_sample_primary_memory(shared_id: u64) -> Option<IslandMemory> {
    get().and_then(|hooks| (hooks.web_sample_primary_memory)(shared_id))
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_sample_island_memory(island_id: u64) -> Option<IslandMemory> {
    get().and_then(|hooks| (hooks.web_sample_island_memory)(island_id))
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_notify_opened() {
    if let Some(hooks) = get() {
        (hooks.web_notify_opened)();
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_object_url(bytes: &[u8], kind: &str) -> String {
    get().map_or_else(String::new, |hooks| (hooks.web_object_url)(bytes, kind))
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_revoke_url(url: &str) {
    if let Some(hooks) = get() {
        (hooks.web_revoke_url)(url);
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_set_cursor(canvas: &web_sys::HtmlCanvasElement, css: &str) {
    if let Some(hooks) = get() {
        (hooks.web_set_cursor)(canvas, css);
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_push_owned_scopes(device: &rune_gpu::Device) -> Option<rune_render::WebScopes> {
    get().and_then(|hooks| (hooks.web_push_owned_scopes)(device))
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_device_summary(device: &rune_gpu::Device) -> String {
    get().map_or_else(String::new, |hooks| (hooks.web_device_summary)(device))
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_restore_webgpu(device: &rune_gpu::Device) {
    if let Some(hooks) = get() {
        (hooks.web_restore_webgpu)(device);
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_current_url() -> Option<String> {
    get().and_then(|hooks| (hooks.web_current_url)())
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_push_url_resolved(url: &str) -> Result<String, String> {
    match get() {
        Some(hooks) => (hooks.web_push_url_resolved)(url),
        None => Err("web host is not registered".into()),
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_replace_url_resolved(url: &str) -> Result<String, String> {
    match get() {
        Some(hooks) => (hooks.web_replace_url_resolved)(url),
        None => Err("web host is not registered".into()),
    }
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_safe_area() -> [f32; 4] {
    get().map_or([0.0; 4], |hooks| (hooks.web_safe_area)())
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_hover_none() -> bool {
    get().is_some_and(|hooks| (hooks.web_hover_none)())
}

#[cfg(target_arch = "wasm32")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn web_touch_controls() -> bool {
    get().is_some_and(|hooks| (hooks.web_touch_controls)())
}

/// Runs the `crates/rune` facade bootstrap on `wasm32` where `wasm-ld` has no `.init_array`
/// pre-main constructor. Kept as a single `wasm32`-only entry point until `crates/rune-host`
/// extracts and the facade wires `wasm32` initialization directly so browser apps calling
/// `App::new(spec).run()` without `rune::ensure_el_hooks()` continue registering host hooks.
#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)] pub fn ensure_wasm_el_hooks() {
    crate::ensure_wasm_facade_hooks();
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)] pub fn web_run_app(app: ErasedWebApp) -> Result<(), String> {
    match get() {
        Some(hooks) => (hooks.web_run_app)(app),
        None => Err("web host is not registered".into()),
    }
}

#[cfg(target_arch = "wasm32")]
#[inline]
#[doc(hidden)] pub fn web_report_island_error(canvas_id: &str, msg: &str) {
    if let Some(hooks) = get() {
        (hooks.web_report_island_error)(canvas_id, msg);
    }
}

#[cfg(all(target_arch = "wasm32", debug_assertions))]
#[inline]
#[doc(hidden)] pub fn web_take_dev_state(key: &str) -> Option<Vec<u8>> {
    get().and_then(|hooks| (hooks.web_take_dev_state)(key))
}

#[cfg(target_os = "android")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn android_run_windows(
    factory: Box<dyn FnOnce(&[Display]) -> Vec<AnyWindowSpec>>,
    inspect_endpoint: Option<String>,
) -> Result<(), String> {
    match get() {
        Some(hooks) => (hooks.android_run_windows)(factory, inspect_endpoint),
        None => Err("android host is not registered".into()),
    }
}

#[cfg(target_os = "android")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn android_notify_opened() {
    if let Some(hooks) = get() {
        (hooks.android_notify_opened)();
    }
}

#[cfg(target_os = "ios")]
static IOS_RUN: OnceLock<fn(ErasedIosApp) -> Result<(), String>> = OnceLock::new();

/// Registers the iOS standalone `App::try_run` hook. The first registration wins.
#[cfg(target_os = "ios")]
#[doc(hidden)] pub fn register_ios_run(run: fn(ErasedIosApp) -> Result<(), String>) {
    IOS_RUN.get_or_init(|| run);
}

#[cfg(target_os = "ios")]
#[inline]
#[doc(hidden)] pub fn ios_run(app: ErasedIosApp) -> Result<(), String> {
    if let Some(run) = IOS_RUN.get() {
        return run(app);
    }
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    match IOS_RUN.get() {
        Some(run) => run(app),
        None => Err("iOS host is not registered".into()),
    }
}

#[cfg(target_os = "ios")]
#[allow(dead_code)]
#[inline]
#[doc(hidden)] pub fn ios_register_remote_notifications() {
    if let Some(hooks) = get() {
        (hooks.ios_register_remote_notifications)();
    }
}
