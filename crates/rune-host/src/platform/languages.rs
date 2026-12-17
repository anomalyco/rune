//! Preferred user languages as BCP 47 tags (RFC 5646), queried lazily on first read so apps
//! pay zero cost before their first frame.

use std::sync::OnceLock;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU64, Ordering};

static CACHED: OnceLock<Vec<String>> = OnceLock::new();

#[cfg(target_os = "windows")]
static LANG_SETTING_GEN: AtomicU64 = AtomicU64::new(0);

/// Serializes unit tests that mutate the process-wide Android language store.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub static ANDROID_LANGUAGES_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The OS's preferred user languages as normalized BCP 47 tags (RFC 5646), most preferred first
/// (for example `["en-US", "de-AT"]`), with empty and duplicate entries dropped.
///
/// Queries the platform directly: `HKCU\Control Panel\International\User Profile\Languages`
/// (falling back to `GetUserPreferredUILanguages`) on Windows, `NSLocale.preferredLanguages` on
/// macOS and iOS, per-app `LocaleManager.getApplicationLocales()` (API 33+) merged ahead of
/// `Configuration.locales` (`LocaleList`) on Android, `navigator.languages` (falling back to
/// `navigator.language`) on web, and POSIX `LANGUAGE`/`LC_ALL`/`LC_MESSAGES`/`LANG` elsewhere.
/// Safe to call before any window or [`Cx`](crate::Cx) exists and from background threads; because
/// each call reads the current OS list directly, it stays consistent across live locale updates
/// (such as Windows `WM_SETTINGCHANGE` `"Intl"`, Android configuration changes, or browser
/// `languagechange`).
///
/// Inside a view, prefer [`Cx::system_languages`](crate::Cx::system_languages) or
/// [`Cx::locale`](crate::Cx::locale), which avoid per-frame OS queries, honor
/// [`Runtime::set_languages`](crate::Runtime::set_languages) overrides, and re-run the view and
/// its memos when OS languages change.
///
/// ```
/// let langs = rune::system_languages();
/// for tag in &langs {
///     assert!(!tag.is_empty());
///     assert_eq!(tag.trim(), tag);
/// }
/// ```
pub fn system_languages() -> Vec<String> {
    rune_runtime::runtime::host_hooks::ensure_el_hooks();
    platform()
}

/// Lazily queried, process-cached platform preferred languages (most preferred first).
#[doc(hidden)] pub fn cached() -> &'static [String] {
    CACHED.get_or_init(platform).as_slice()
}

/// Whether the process-wide lazy language cache has already been populated.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn is_cached() -> bool {
    CACHED.get().is_some()
}

/// Whether a `WM_SETTINGCHANGE` area string (`lParam`) announces a Windows locale/language change.
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub fn is_locale_setting_change_area(area: Option<&str>) -> bool {
    matches!(area, Some(s) if s.eq_ignore_ascii_case("intl"))
}

/// Bumps the Windows locale-change generation when `WM_SETTINGCHANGE` (`"Intl"`) arrives.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn notify_setting_change() {
    LANG_SETTING_GEN.fetch_add(1, Ordering::Release);
}

/// Current Windows `WM_SETTINGCHANGE` (`"Intl"`) generation.
#[cfg(target_os = "windows")]
#[inline]
#[doc(hidden)] pub fn setting_generation() -> u64 {
    LANG_SETTING_GEN.load(Ordering::Acquire)
}

// The tag rules and the OS sources' shapes (`rune-core`'s `languages`), so every reader of the
// OS's language lists in Rune normalizes and deduplicates them the same way.
#[doc(hidden)] pub use rune_core::languages::normalize;
#[cfg(any(target_os = "macos", target_os = "ios", target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_core::languages::push_tag;
#[cfg(any(test, feature = "test-hooks", target_os = "windows"))]
#[doc(hidden)] pub use rune_core::languages::parse_wide_multi_sz;
#[cfg(any(test, feature = "test-hooks", not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_arch = "wasm32"))))]
#[doc(hidden)] pub use rune_core::languages::posix_languages;

/// Reads the Windows Preferred languages list (Settings -> Time & language -> Language & region)
/// directly from `HKCU\Control Panel\International\User Profile\Languages` (`REG_MULTI_SZ`).
///
/// Avoids calling WinRT `Windows.System.UserProfile.GlobalizationPreferences::Languages()`
/// synchronously: first-time WinRT activation calls `RoGetActivationFactory` +
/// `CoIncrementMTAUsage` and loads WinRT globalization DLLs (~2.6 ms before `window.created`
/// when queried during app startup), matching `text_scale.rs`'s registry-first pattern.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn windows_profile_languages() -> Option<Vec<String>> {
    let key = rune_core::win_reg::CURRENT_USER
        .open(r"Control Panel\International\User Profile")
        .ok()?;
    let langs = normalize(key.get_multi_string("Languages").ok()?);
    (!langs.is_empty()).then_some(langs)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn windows_ui_languages() -> Vec<String> {
    const MUI_LANGUAGE_NAME: u32 = 0x8;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetUserPreferredUILanguages(
            flags: u32,
            num_languages: *mut u32,
            buffer: *mut u16,
            buffer_len: *mut u32,
        ) -> i32;
    }

    let (mut count, mut len) = (0u32, 0u32);
    // SAFETY: with a null buffer pointer, Windows only writes the language count and required
    // UTF-16 buffer length (including terminating NULs) into `count` and `len`.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, std::ptr::null_mut(), &mut len) } == 0
        || len == 0
    {
        return Vec::new();
    }
    let mut buffer = vec![0u16; len as usize];
    // SAFETY: `buffer` holds `len` UTF-16 units as requested by the first call.
    if unsafe { GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buffer.as_mut_ptr(), &mut len) } == 0 {
        return Vec::new();
    }
    let written = usize::min(len as usize, buffer.len());
    parse_wide_multi_sz(&buffer[..written])
}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn platform() -> Vec<String> {
    windows_profile_languages().unwrap_or_else(windows_ui_languages)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
#[doc(hidden)] pub fn platform() -> Vec<String> {
    use rune_objc::foundation::NSLocale;
    use rune_objc::{NSString, autoreleasepool};

    autoreleasepool(|| {
        let langs = NSLocale::preferred_languages();
        let mut out = Vec::new();
        for i in 0..langs.count() {
            if let Some(item) = langs.object_at_index(i) {
                // SAFETY: `NSLocale.preferredLanguages` is `NSArray<NSString *>`, so every entry
                // is a valid non-null `NSString *` kept alive by `item`.
                let tag = unsafe { NSString::read_ptr(item.as_ptr()) };
                push_tag(&mut out, &tag);
            }
        }
        out
    })
}

#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub fn platform() -> Vec<String> {
    let mut out = Vec::new();
    for value in crate::platform::target_hooks::web_preferred_languages().iter() {
        if let Some(tag) = value.as_string() {
            push_tag(&mut out, &tag);
        }
    }
    out
}

/// Parses a comma-separated BCP 47 tag list (as returned by Android's
/// `LocaleList.toLanguageTags()`) into normalized, deduplicated tags in preference order.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn parse_bcp47_tag_list(tags: &str) -> Vec<String> {
    rune_core::languages::parse_bcp47_tag_list(tags)
}

/// Merges comma-separated Android per-app (`LocaleManager.getApplicationLocales()`) and system
/// (`Configuration.locales`) BCP 47 tag lists with per-app locales ordered first and duplicates
/// removed.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn merge_bcp47_tag_lists(app_tags: &str, system_tags: &str) -> Vec<String> {
    rune_core::languages::merge_bcp47_tag_lists(app_tags, system_tags)
}

/// Stores the ordered BCP 47 language tags forwarded from Android (API 33+ per-app
/// `LocaleManager.getApplicationLocales()` merged ahead of `Configuration.locales`) in the
/// shared `rune-core` store so `rune::system_languages()` and `rune_i18n::system_languages()`
/// read the exact same live list.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn set_android_languages_from_tags(tags: &str) -> Vec<String> {
    rune_core::languages::set_android_languages_from_tags(tags)
}

/// Snapshot of the latest Android locale list pushed from `RuneView`, or `None` before the first
/// JNI sync.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn android_languages() -> Option<Vec<String>> {
    rune_core::languages::android_languages()
}

/// Clears the shared Android locale store back to `None` (for tests).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn clear_android_languages() {
    rune_core::languages::clear_android_languages();
}

/// Resolves Android's preferred language list from the shared `rune-core` store, falling back to
/// `fallback` only before the first Android JNI sync.
#[cfg(any(test, feature = "test-hooks", target_os = "android"))]
#[doc(hidden)] pub fn android_platform_languages(fallback: impl FnOnce() -> Vec<String>) -> Vec<String> {
    android_languages().unwrap_or_else(fallback)
}

#[cfg(target_os = "android")]
#[doc(hidden)] pub fn platform() -> Vec<String> {
    android_platform_languages(|| {
        posix_languages(|name| std::env::var_os(name).and_then(|value| value.into_string().ok()))
    })
}

#[cfg(not(any(
    target_os = "windows",
    target_os = "macos",
    target_os = "ios",
    target_os = "android",
    target_arch = "wasm32",
)))]
#[doc(hidden)] pub fn platform() -> Vec<String> {
    posix_languages(|name| std::env::var_os(name).and_then(|value| value.into_string().ok()))
}
