//! Desktop OS accessibility window adapters (`windows`, `macos`, `linux`), their shared
//! [`Adapter`] wrapper, and host screen-reader hooks, isolated from the platform-free `a11y`
//! tree and action modules.

mod adapter;
#[cfg(any(all(feature = "accessibility", target_os = "macos"), test))]
pub(crate) mod macos;
#[cfg(all(feature = "accessibility", target_os = "linux"))]
mod unix;
#[cfg(test)]
mod unix_tests;
#[cfg(all(feature = "accessibility", target_os = "windows"))]
mod windows;

#[cfg_attr(
    any(target_arch = "wasm32", target_os = "ios", target_os = "android"),
    allow(unused_imports)
)]
pub(crate) use adapter::Adapter;

/// Installs the macOS `NSApplication` hooks for `AXManualAccessibility` and
/// `AXEnhancedUserInterface` once per process so assistive and window-management clients
/// can activate Rune's accessibility tree before querying any window's `NSView`.
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn install_macos_app_accessibility() {
    if !crate::a11y::env_a11y_disabled() {
        macos::install_app_accessibility();
    }
}

#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
#[allow(dead_code)]
#[inline(always)]
pub(crate) const fn install_macos_app_accessibility() {}

/// Whether macOS reports an active assistive client (VoiceOver, Switch Control, or app-level AX).
#[cfg(all(feature = "accessibility", target_os = "macos"))]
pub(crate) fn macos_assistive_client_active() -> bool {
    !crate::a11y::env_a11y_disabled() && macos::assistive_client_active()
}

#[cfg(all(not(feature = "accessibility"), target_os = "macos"))]
#[inline(always)]
pub(crate) const fn macos_assistive_client_active() -> bool {
    false
}

#[cfg(all(feature = "accessibility", target_os = "windows"))]
static WINDOWS_SCREEN_READER: std::sync::OnceLock<fn() -> bool> = std::sync::OnceLock::new();

/// Registers the host Windows screen-reader probe (`SPI_GETSCREENREADER`) once per process so
/// `a11y_host` stays decoupled from `crate::platform::win32`. Returns `false` until registered.
#[cfg(all(feature = "accessibility", target_os = "windows"))]
#[inline]
pub(crate) fn register_screen_reader_probe(probe: fn() -> bool) {
    WINDOWS_SCREEN_READER.get_or_init(|| probe);
}

/// Whether the OS reports an active screen reader (VoiceOver / Switch Control /
/// `AXEnhancedUserInterface` on macOS, `SPI_GETSCREENREADER` on Windows, or AT-SPI
/// `ScreenReaderEnabled` on Linux); `AXManualAccessibility`-only tools return `false`.
#[cfg_attr(
    not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )),
    allow(dead_code)
)]
pub(crate) fn system_screen_reader_active() -> bool {
    #[cfg(not(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
    )))]
    {
        false
    }
    #[cfg(all(
        feature = "accessibility",
        any(target_os = "windows", target_os = "macos", target_os = "linux")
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
    }
}
