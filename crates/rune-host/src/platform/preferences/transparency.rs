//! Platform `reduced_transparency` readers, presets, and deterministic parsers.

/// `RUNE_REDUCE_TRANSPARENCY=1`: [`super::reduced_transparency`] on, for captures and checks.
#[doc(hidden)] pub fn reduced_transparency_preset() -> bool {
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("RUNE_REDUCE_TRANSPARENCY").is_some_and(|v| v == "1"))
    }
    #[cfg(any(test, feature = "test-hooks"))]
    {
        std::env::var_os("RUNE_REDUCE_TRANSPARENCY").is_some_and(|v| v == "1")
    }
}

/// Decodes Windows' `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
/// `EnableTransparency` DWORD: `0` means transparency effects are off (reduce transparency);
/// `1` or a missing value means transparency effects are on.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn windows_enable_transparency_is_reduced(value: Option<u32>) -> bool {
    value == Some(0)
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn read_windows() -> bool {
    #[cfg(feature = "windows-system-material")]
    if let Some(enabled) = crate::window::shell_hooks::system_material_windows_advanced_effects_if_started() {
        return !enabled;
    }
    let val = rune_core::win_reg::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok()
        .and_then(|key| crate::platform::win32::win_com::read_u32_lossless(&key, "EnableTransparency"));
    windows_enable_transparency_is_reduced(val)
}

/// Parses KDE KWin's `kwinrc` (`[Plugins]` `blurEnabled`) into a reduced-transparency preference.
///
/// KWin enables the blur effect by default, so `blurEnabled=false` (or `0`) resolves to
/// `Some(true)` (reduce transparency), `blurEnabled=true` (or `1`) resolves to `Some(false)`, and
/// an omitted or unrecognized key returns `None`.
#[cfg(any(test, feature = "test-hooks", target_os = "linux"))]
#[doc(hidden)] pub fn parse_kwinrc_reduced_transparency(contents: &str) -> Option<bool> {
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let mut in_plugins = false;
    for line in contents.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            in_plugins = section.trim() == "Plugins";
            continue;
        }
        if !in_plugins {
            continue;
        }
        if let Some((k, v)) = line.split_once('=')
            && k.trim() == "blurEnabled"
        {
            let v = v.trim();
            if v.eq_ignore_ascii_case("false") || v == "0" {
                return Some(true);
            }
            if v.eq_ignore_ascii_case("true") || v == "1" {
                return Some(false);
            }
            return None;
        }
    }
    None
}

/// Fallback reduced-transparency read for Linux desktops whose Settings portal does not answer
/// `org.freedesktop.appearance` `reduced-transparency`, or builds without the `dbus` feature.
/// Called at most once per process on a background worker thread.
#[cfg(target_os = "linux")]
#[doc(hidden)] pub fn read_reduced_transparency_fallback() -> bool {
    if super::left_to_app() {
        return false;
    }
    if !super::is_kde_desktop() {
        return false;
    }
    let Some(config) = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".config"))
        })
    else {
        return false;
    };
    let Ok(contents) = std::fs::read_to_string(config.join("kwinrc")) else {
        return false;
    };
    parse_kwinrc_reduced_transparency(&contents).unwrap_or(false)
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
static CACHED_REDUCED_TRANSPARENCY: super::CachedPref<bool> = super::CachedPref::new(false);

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn read_linux_no_dbus() -> bool {
    CACHED_REDUCED_TRANSPARENCY.get_or_init_with(
        "rune-reduced-transparency",
        super::CachedPref::<bool>::FIRST_ANSWER,
        read_reduced_transparency_fallback,
        super::redraw_fallback_windows,
    )
}

#[cfg(all(target_os = "linux", not(feature = "dbus")))]
#[doc(hidden)] pub fn linux_fallback_late_changed() -> bool {
    CACHED_REDUCED_TRANSPARENCY.late_changed()
}

/// Maps Android's `WindowManager.isCrossWindowBlurEnabled()` (API 31+) to Rune's
/// `reduced_transparency` preference: `Some(false)` (window-level blurs disabled) maps to `true`,
/// while `Some(true)` (blurs enabled) and `None` (API < 31 or unavailable) map to `false`.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn android_cross_window_blur_is_reduced(blur_enabled: Option<bool>) -> bool {
    blur_enabled == Some(false)
}

#[cfg(target_os = "android")]
static ANDROID_REDUCED_TRANSPARENCY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Updates Android's cached `reduced_transparency` flag pushed from `dev.rune.RuneView`.
#[cfg(target_os = "android")]
#[doc(hidden)] pub fn set_android_reduced_transparency(reduced: bool) {
    ANDROID_REDUCED_TRANSPARENCY.store(reduced, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn read_android() -> bool {
    ANDROID_REDUCED_TRANSPARENCY.load(std::sync::atomic::Ordering::Relaxed)
}
