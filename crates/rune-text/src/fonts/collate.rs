//! Name order as a person reads it, in the interface's language (`set_language`): the language's
//! alphabet (German ä beside a, Swedish ä after z, Turkish ç/ğ/ı/İ/ö/ş/ü in place), case and width
//! aside, and runs of digits by their value, so `file2` comes before `file10`. Platform collators
//! supply full CLDR/OS collation with no bundled tables:
//! - Windows: `CompareStringEx` (`SORT_DIGITSASNUMBERS`).
//! - macOS / iOS: `CFStringCompareWithOptionsAndLocale` (`kCFCompareNumerically`, as Finder sorts).
//! - Web (`wasm32`): browser `Intl.Collator` (`numeric: true`, `sensitivity: "accent"`).
//! - Linux / Unix: runtime-loaded system `libicui18n` (`ucol_strcollUTF8`), else thread-local
//!   POSIX `newlocale`/`strcoll_l` when a non-`C`/`POSIX` UTF-8 locale is installed.
//! - Fallback (minimal `C`/`POSIX` containers, static musl, Android, runtimes without
//!   `Intl.Collator`): a zero-allocation two-pass Unicode Latin natural collator with language
//!   tailorings (`collate/fallback.rs`).

use std::cmp::Ordering;

#[cfg(any(test, not(any(target_os = "macos", target_os = "ios"))))]
mod fallback;
#[cfg(any(test, not(any(target_os = "macos", target_os = "ios"))))]
mod latin;
#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
mod unix;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
mod web;
#[cfg(test)]
mod tests;

/// `a` against `b` as names sort for a person in the interface's language (`set_language`).
///
/// Uses the platform collator on Windows, macOS/iOS, web (`Intl.Collator`), and Linux/Unix
/// (system `libicui18n` or installed POSIX `strcoll_l` locale), falling back to a locale-tailored
/// Latin natural order when no platform collator or non-POSIX locale data is available (for
/// example minimal `C`/`POSIX` containers, static musl, or Android). Names the collator calls
/// equal fall back to code points, so the order is total and stable.
pub fn compare_names(a: &str, b: &str) -> Ordering {
    collate(a, b).then_with(|| a.cmp(b))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn collate(a: &str, b: &str) -> Ordering {
    use std::cell::RefCell;

    use windows_sys::Win32::Globalization::{CompareStringEx, LINGUISTIC_IGNORECASE, NORM_LINGUISTIC_CASING, SORT_DIGITSASNUMBERS};

    type CollateState = (u64, Vec<u16>, Vec<u16>, Vec<u16>);

    thread_local! {
        /// The locale name (null-terminated UTF-16) for the language epoch it was made in, and
        /// the two strings' buffers, kept so a sort allocates nothing per comparison.
        static STATE: RefCell<CollateState> = const { RefCell::new((u64::MAX, Vec::new(), Vec::new(), Vec::new())) };
    }
    STATE.with_borrow_mut(|(epoch, locale, x, y)| {
        let now = super::language::epoch();
        if *epoch != now {
            *epoch = now;
            locale.clear();
            if let Some(tag) = super::language::chosen_tag() {
                locale.extend(tag.encode_utf16());
                locale.push(0);
            }
        }
        x.clear();
        x.extend(a.encode_utf16());
        y.clear();
        y.extend(b.encode_utf16());
        // A null locale name is the user's default.
        let name = if locale.is_empty() { std::ptr::null() } else { locale.as_ptr() };
        // SAFETY: both buffers live through the call, with the lengths given; the locale name is
        // null-terminated or null.
        let result = unsafe {
            CompareStringEx(name, LINGUISTIC_IGNORECASE | NORM_LINGUISTIC_CASING | SORT_DIGITSASNUMBERS, x.as_ptr(), x.len() as i32, y.as_ptr(), y.len() as i32, std::ptr::null(), std::ptr::null(), 0)
        };
        match result {
            1 => Ordering::Less,
            2 => Ordering::Equal,
            3 => Ordering::Greater,
            _ => fallback::compare(a, b, super::language::chosen_tag().as_deref()),
        }
    })
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
fn collate(a: &str, b: &str) -> Ordering {
    use std::cell::RefCell;

    use objc2_core_foundation::{CFLocale, CFRange, CFRetained, CFString, CFStringCompareFlags};

    thread_local! {
        static LOCALE: RefCell<(u64, Option<CFRetained<CFLocale>>)> = const { RefCell::new((u64::MAX, None)) };
    }
    let (x, y) = (CFString::from_str(a), CFString::from_str(b));
    let flags = CFStringCompareFlags::CompareCaseInsensitive | CFStringCompareFlags::CompareNumerically | CFStringCompareFlags::CompareLocalized | CFStringCompareFlags::CompareWidthInsensitive;
    LOCALE.with_borrow_mut(|(epoch, locale)| {
        let now = super::language::epoch();
        if *epoch != now {
            *epoch = now;
            *locale = super::language::chosen_tag().and_then(|tag| CFLocale::new(None, Some(&CFString::from_str(&tag))));
        }
        // SAFETY: both strings are live CFStrings, the range covers all of the first.
        let result = unsafe { x.compare_with_options_and_locale(Some(&y), CFRange { location: 0, length: x.length() }, flags, locale.as_deref()) };
        result.0.cmp(&0)
    })
}

#[cfg(all(unix, not(target_vendor = "apple"), not(target_os = "android")))]
fn collate(a: &str, b: &str) -> Ordering {
    unix::collate(a, b)
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
fn collate(a: &str, b: &str) -> Ordering {
    web::collate(a, b)
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "ios",
    all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"),
    all(unix, not(target_vendor = "apple"), not(target_os = "android")),
)))]
fn collate(a: &str, b: &str) -> Ordering {
    use std::cell::RefCell;

    thread_local! {
        static TAG: RefCell<(u64, Option<String>)> = const { RefCell::new((u64::MAX, None)) };
    }
    TAG.with_borrow_mut(|(epoch, tag)| {
        let now = super::language::epoch();
        if *epoch != now {
            *epoch = now;
            *tag = super::language::chosen_tag();
        }
        fallback::compare(a, b, tag.as_deref())
    })
}
