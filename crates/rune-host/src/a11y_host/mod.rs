//! Desktop OS accessibility window adapters (`windows`, `macos`, `linux`), their shared
//! [`Adapter`] wrapper, and host screen-reader hooks, isolated from the platform-free `a11y`
//! tree and action modules.

#[doc(hidden)] pub mod adapter;
#[cfg(any(all(feature = "accessibility", target_os = "macos"), test, feature = "test-hooks"))]
#[doc(hidden)] pub mod macos;
#[cfg(all(feature = "accessibility", target_os = "linux"))]
#[doc(hidden)] pub mod unix;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
#[doc(hidden)] pub mod windows;
#[cfg(any(
    all(feature = "accessibility", any(target_os = "windows", target_os = "macos", target_os = "linux")),
    all(not(target_arch = "wasm32"), feature = "test-hooks"),
))]
#[doc(hidden)] pub mod worker;

#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(unused_imports)
)]
#[doc(hidden)] pub use adapter::Adapter;

/// Installs the macOS `NSApplication` hooks for `AXManualAccessibility` and
/// `AXEnhancedUserInterface` once per process so assistive and window-management clients
/// can activate Rune's accessibility tree before querying any window's `NSView`.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub fn install_macos_app_accessibility() {
    if !crate::a11y::env_a11y_disabled() {
        macos::install_app_accessibility();
    }
}

#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
#[allow(dead_code)]
#[inline(always)]
#[doc(hidden)] pub const fn install_macos_app_accessibility() {}

/// Whether macOS reports an active assistive client (VoiceOver, Switch Control, or app-level AX).
#[cfg(all(feature = "accessibility", target_os = "macos"))]
#[doc(hidden)] pub fn macos_assistive_client_active() -> bool {
    !crate::a11y::env_a11y_disabled() && macos::assistive_client_active()
}

#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
#[inline(always)]
#[doc(hidden)] pub const fn macos_assistive_client_active() -> bool {
    false
}

#[cfg(all(feature = "accessibility", target_os = "windows"))]
static WINDOWS_SCREEN_READER: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Registers the host Windows screen-reader probe (`SPI_GETSCREENREADER`) once per process so
/// `a11y_host` stays decoupled from `crate::platform::win32`. Returns `false` until registered.
#[cfg(all(feature = "accessibility", target_os = "windows"))]
#[inline]
#[doc(hidden)] pub fn register_screen_reader_probe(probe: fn() -> bool) {
    WINDOWS_SCREEN_READER.get_or_init(|| probe);
}

/// Whether the OS reports an active screen reader (VoiceOver on macOS, `SPI_GETSCREENREADER` on
/// Windows, AT-SPI `ScreenReaderEnabled` on Linux, or `AccessibilityManager.isTouchExplorationEnabled`
/// on Android); Switch Control and `AXEnhancedUserInterface` / `AXManualAccessibility`-only tools
/// return `false`.
#[cfg_attr(
    not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android")
    )),
    allow(dead_code)
)]
#[doc(hidden)] pub fn system_screen_reader_active() -> bool {
    #[cfg(not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android")
    )))]
    {
        false
    }
    #[cfg(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux", target_os = "android")
    ))]
    {
        if crate::a11y::env_a11y_disabled() {
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            macos::screen_reader_active()
        }
        #[cfg(target_os = "windows")]
        {
            WINDOWS_SCREEN_READER.get().is_some_and(|probe| probe())
        }
        #[cfg(target_os = "linux")]
        {
            unix::screen_reader_active()
        }
        #[cfg(target_os = "android")]
        {
            crate::platform::preferences::read_android_screen_reader()
        }
    }
}

/// Re-samples [`system_screen_reader_active`] when `woken` has latched since the previous check,
/// updating `rt` (and Windows static text-run expansion when `accessibility` is enabled). Returns
/// `true` when the value flipped for a view that reads it.
#[inline]
#[doc(hidden)] pub fn refresh_screen_reader_if_woken(
    woken: &std::sync::atomic::AtomicBool,
    rt: &mut crate::runtime::RuntimeCore,
) -> bool {
    use std::sync::atomic::Ordering;
    if !(woken.load(Ordering::Acquire) && woken.swap(false, Ordering::AcqRel)) {
        return false;
    }
    let was_sr = rt.host.system_screen_reader;
    let sr = system_screen_reader_active();
    rt.set_system_screen_reader(sr);
    #[cfg(all(feature = "accessibility", target_os = "windows"))]
    rt.set_a11y_expand_static_text_runs(sr);
    was_sr != sr && rt.system_screen_reader_read()
}
