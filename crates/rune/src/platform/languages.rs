//! Preferred user languages as BCP 47 tags (RFC 5646), queried lazily on first read so apps
//! pay zero cost before their first frame.

use std::sync::OnceLock;
#[cfg(target_os = "windows")]
use std::sync::atomic::{AtomicU64, Ordering};

static CACHED: OnceLock<Vec<String>> = OnceLock::new();

#[cfg(target_os = "windows")]
static LANG_SETTING_GEN: AtomicU64 = AtomicU64::new(0);

/// The OS's preferred user languages as normalized BCP 47 tags (RFC 5646), most preferred first
/// (for example `["en-US", "de-AT"]`), with empty and duplicate entries dropped.
///
/// Queries the platform directly: `HKCU\Control Panel\International\User Profile\Languages`
/// (falling back to `GetUserPreferredUILanguages`) on Windows, `NSLocale.preferredLanguages` on
/// macOS and iOS, `navigator.languages` (falling back to `navigator.language`) on web, and POSIX
/// `LANGUAGE`/`LC_ALL`/`LC_MESSAGES`/`LANG` elsewhere. Safe to call before any window or
/// [`Cx`](crate::Cx) exists and from background threads; because each call reads the current OS
/// list directly, it stays consistent across live locale updates (such as Windows
/// `WM_SETTINGCHANGE` `"Intl"` or browser `languagechange`).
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
    platform()
}

/// Lazily queried, process-cached platform preferred languages (most preferred first).
pub(crate) fn cached() -> &'static [String] {
    CACHED.get_or_init(platform).as_slice()
}

/// Whether the process-wide lazy language cache has already been populated.
#[cfg(target_os = "windows")]
pub(crate) fn is_cached() -> bool {
    CACHED.get().is_some()
}

/// Whether a `WM_SETTINGCHANGE` area string (`lParam`) announces a Windows locale/language change.
#[cfg(any(test, target_os = "windows"))]
pub(crate) fn is_locale_setting_change_area(area: Option<&str>) -> bool {
    matches!(area, Some(s) if s.eq_ignore_ascii_case("intl"))
}

/// Bumps the Windows locale-change generation when `WM_SETTINGCHANGE` (`"Intl"`) arrives.
#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn notify_setting_change() {
    LANG_SETTING_GEN.fetch_add(1, Ordering::Release);
}

/// Current Windows `WM_SETTINGCHANGE` (`"Intl"`) generation.
#[cfg(target_os = "windows")]
#[inline]
pub(crate) fn setting_generation() -> u64 {
    LANG_SETTING_GEN.load(Ordering::Acquire)
}

// The tag rules and the OS sources' shapes (`rune-core`'s `languages`), so every reader of the
// OS's language lists in Rune normalizes and deduplicates them the same way.
pub(crate) use rune_core::languages::normalize;
#[cfg(any(target_os = "macos", target_os = "ios", target_arch = "wasm32"))]
pub(crate) use rune_core::languages::push_tag;
#[cfg(any(test, target_os = "windows"))]
pub(crate) use rune_core::languages::parse_wide_multi_sz;
#[cfg(any(test, not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_arch = "wasm32"))))]
pub(crate) use rune_core::languages::posix_languages;

/// Reads the Windows Preferred languages list (Settings -> Time & language -> Language & region)
/// directly from `HKCU\Control Panel\International\User Profile\Languages` (`REG_MULTI_SZ`).
///
/// Avoids calling WinRT `Windows.System.UserProfile.GlobalizationPreferences::Languages()`
/// synchronously: first-time WinRT activation calls `RoGetActivationFactory` +
/// `CoIncrementMTAUsage` and loads WinRT globalization DLLs (~2.6 ms before `window.created`
/// when queried during app startup), matching `text_scale.rs`'s registry-first pattern.
#[cfg(target_os = "windows")]
fn windows_profile_languages() -> Option<Vec<String>> {
    let key = windows_registry::CURRENT_USER
        .open(r"Control Panel\International\User Profile")
        .ok()?;
    let langs = normalize(key.get_multi_string("Languages").ok()?);
    (!langs.is_empty()).then_some(langs)
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
fn windows_ui_languages() -> Vec<String> {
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
fn platform() -> Vec<String> {
    windows_profile_languages().unwrap_or_else(windows_ui_languages)
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
fn platform() -> Vec<String> {
    use std::ffi::CStr;
    use std::os::raw::c_char;

    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};

    autoreleasepool(|_| {
        let mut out = Vec::new();
        // SAFETY: `NSLocale.preferredLanguages` returns an autoreleased `NSArray<NSString *>`,
        // and each element's UTF-8 string is copied into an owned Rust `String` inside this pool.
        unsafe {
            let langs: *mut AnyObject = msg_send![class!(NSLocale), preferredLanguages];
            if langs.is_null() {
                return out;
            }
            let count: usize = msg_send![langs, count];
            for i in 0..count {
                let item: *mut AnyObject = msg_send![langs, objectAtIndex: i];
                if item.is_null() {
                    continue;
                }
                let ptr: *const c_char = msg_send![item, UTF8String];
                if ptr.is_null() {
                    continue;
                }
                if let Ok(tag) = CStr::from_ptr(ptr).to_str() {
                    push_tag(&mut out, tag);
                }
            }
        }
        out
    })
}

#[cfg(target_arch = "wasm32")]
fn platform() -> Vec<String> {
    let mut out = Vec::new();
    for value in crate::platform::web::platform::preferred_languages().iter() {
        if let Some(tag) = value.as_string() {
            push_tag(&mut out, &tag);
        }
    }
    out
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "ios", target_arch = "wasm32")))]
fn platform() -> Vec<String> {
    posix_languages(|name| std::env::var_os(name).and_then(|value| value.into_string().ok()))
}

#[cfg(test)]
#[path = "languages_tests.rs"]
mod tests;
