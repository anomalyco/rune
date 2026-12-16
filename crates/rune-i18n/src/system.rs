//! The languages the user prefers, most wanted first, as BCP 47 tags.

// The tag rules and the OS sources' shapes come from `rune-core`'s `languages`, shared with the
// runtime, so a window's locale and a catalog's language list can never be read differently.
pub use rune_core::languages::posix_languages;
#[cfg_attr(
    not(any(test, target_os = "windows", target_os = "macos", target_os = "ios", all(target_arch = "wasm32", target_os = "unknown"))),
    allow(unused_imports)
)]
use rune_core::languages::normalize;
#[cfg(any(test, target_os = "windows"))]
pub(crate) use rune_core::languages::parse_wide_multi_sz;

/// The OS's preferred languages: Windows' Preferred languages list
/// (`HKCU\Control Panel\International\User Profile\Languages`, falling back to
/// `GetUserPreferredUILanguages`), macOS' and iOS' `NSLocale.preferredLanguages`, Android's
/// per-app `LocaleManager.getApplicationLocales()` (API 33+) merged ahead of
/// `Configuration.locales` (`LocaleList`), the browser's `navigator.languages`, and the POSIX
/// locale variables elsewhere ([`posix_languages`]).
pub fn system_languages() -> Vec<String> {
    platform()
}

/// Reads the Windows Preferred languages list (Settings -> Time & language -> Language & region)
/// directly from `HKCU\Control Panel\International\User Profile\Languages` (`REG_MULTI_SZ`).
///
/// Avoids calling WinRT `Windows.System.UserProfile.GlobalizationPreferences::Languages()`
/// synchronously: first-time WinRT activation calls `RoGetActivationFactory` +
/// `CoIncrementMTAUsage` and loads WinRT globalization DLLs (~2.6 ms before `window.created`
/// when queried during app startup), matching `rune`'s `text_scale.rs` registry-first pattern.
#[cfg(target_os = "windows")]
fn windows_profile_languages() -> Option<Vec<String>> {
    let key = rune_core::win_reg::CURRENT_USER
        .open(r"Control Panel\International\User Profile")
        .ok()?;
    let langs = normalize(key.get_multi_string("Languages").ok()?);
    (!langs.is_empty()).then_some(langs)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_ui_languages() -> Vec<String> {
    use rune_win32::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: the first call only writes the count and the buffer length it needs.
    if unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut len)
    } == 0
        || len == 0
    {
        return Vec::new();
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: `buffer` holds the `len` UTF-16 units the first call asked for.
    if unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len)
    } == 0
    {
        return Vec::new();
    }
    let written = usize::min(len as usize, buffer.len());
    parse_wide_multi_sz(&buffer[..written])
}

#[cfg(target_os = "windows")]
fn platform() -> Vec<String> {
    windows_profile_languages().unwrap_or_else(windows_ui_languages)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
fn platform() -> Vec<String> {
    rune_objc::autoreleasepool(|| {
        let languages = rune_objc::foundation::NSLocale::preferred_languages();
        let tags = (0..languages.count()).filter_map(|index| {
            let tag = languages.object_at_index(index)?;
            // SAFETY: `+[NSLocale preferredLanguages]` returns an `NSArray<NSString *>`, and
            // `tag` is a non-null retained element kept alive across `NSString::read_ptr`.
            Some(unsafe { rune_objc::NSString::read_ptr(tag.as_ptr().cast_const()) })
        });
        normalize(tags)
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn platform() -> Vec<String> {
    let Some(window) = web_sys::window() else { return Vec::new() };
    let nav = window.navigator();
    let langs = normalize(nav.languages().iter().filter_map(|tag| tag.as_string()));
    if !langs.is_empty() {
        return langs;
    }
    normalize(nav.language())
}

/// Resolves Android's preferred languages from the shared `rune-core` store synced by
/// `RuneView` (API 33+ `LocaleManager.getApplicationLocales()` merged ahead of
/// `Configuration.locales`), falling back to `fallback` only before the first host sync.
#[cfg(any(test, target_os = "android"))]
fn android_platform_languages(fallback: impl FnOnce() -> Vec<String>) -> Vec<String> {
    rune_core::languages::android_languages().unwrap_or_else(fallback)
}

#[cfg(target_os = "android")]
fn platform() -> Vec<String> {
    android_platform_languages(|| {
        posix_languages(|name| std::env::var_os(name).and_then(|value| value.into_string().ok()))
    })
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    all(target_arch = "wasm32", target_os = "unknown"),
)))]
fn platform() -> Vec<String> {
    posix_languages(|name| std::env::var_os(name).and_then(|value| value.into_string().ok()))
}

#[cfg(test)]
#[path = "system_tests.rs"]
mod tests;
