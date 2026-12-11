//! The languages a user prefers, as BCP 47 (RFC 5646) tags, and the shapes an OS reports them
//! in.
//!
//! A window's language (its text shaping locale and its translated strings) and a message
//! catalog's answer to "which language does this person want?" are the same question, asked of
//! the same OS settings. The tag normalization, the POSIX locale variables, Windows' `MULTI_SZ`
//! language list, and Android's host-synced locale store live here once so `rune` and `rune-i18n`
//! cannot disagree about what the OS said.

use std::sync::RwLock;

static ANDROID_LANGUAGES: RwLock<Option<Vec<String>>> = RwLock::new(None);

/// Trims whitespace, drops empty entries, and removes duplicates while keeping preference order.
///
/// The order is the OS's own: the first tag is the language the user wants most, and a repeated
/// tag later in the list says nothing new.
pub fn normalize<I, S>(languages: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let iter = languages.into_iter();
    let mut out = Vec::with_capacity(iter.size_hint().0);
    for raw in iter {
        push_tag(&mut out, raw.as_ref());
    }
    out
}

/// Pushes `raw` as a trimmed tag unless it is empty or `out` already lists it (compared ASCII
/// case-insensitively, preserving the first spelling encountered).
///
/// For sources that hand tags out one at a time (an `NSArray` or a JS array) rather than as an
/// iterator a caller can collect.
pub fn push_tag(out: &mut Vec<String>, raw: &str) {
    let tag = raw.trim();
    if tag.is_empty() || out.iter().any(|existing| existing.eq_ignore_ascii_case(tag)) {
        return;
    }
    out.push(tag.to_owned());
}

/// Parses a Windows double-NUL-terminated (`ZZ` / `MULTI_SZ`) UTF-16 language list, stopping at
/// the first empty segment (the double-NUL sentinel), trimming whitespace, and deduplicating while
/// preserving preference order.
///
/// `GetUserPreferredUILanguages` and the `Languages` registry value both answer in this shape. A
/// buffer without its trailing NUL still decodes its last tag.
pub fn parse_wide_multi_sz(units: &[u16]) -> Vec<String> {
    normalize(
        units
            .split(|&unit| unit == 0)
            .take_while(|segment| !segment.is_empty())
            .map(String::from_utf16_lossy),
    )
}

/// The languages POSIX locale variables name, read through `var`: `LANGUAGE`'s colon list, then
/// `LC_ALL`, `LC_MESSAGES` and `LANG`, each turned from `de_AT.UTF-8@euro` into `de-AT`, without
/// `C`, `POSIX` and repeats.
///
/// `LANGUAGE` comes first because it is the user's message-language preference list; the other
/// three each name one locale and only one of them is normally set.
pub fn posix_languages(var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    posix_languages_dyn(&var)
}

/// Non-generic body of [`posix_languages`], so each `var` lookup type only instantiates the thin
/// shell above.
fn posix_languages_dyn(var: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let names = var("LANGUAGE").unwrap_or_default();
    let singles = ["LC_ALL", "LC_MESSAGES", "LANG"].map(|name| var(name).unwrap_or_default());
    for value in names.split(':').chain(singles.iter().map(String::as_str)) {
        let head = value.split(['.', '@']).next().unwrap_or("").trim();
        if head.is_empty() || head == "C" || head == "POSIX" {
            continue;
        }
        if head.contains('_') {
            // Compare with `_` read as `-` first, so a repeated locale allocates nothing.
            if !out.iter().any(|existing| eq_underscore_as_dash(existing, head)) {
                out.push(head.replace('_', "-"));
            }
        } else if !out.iter().any(|existing| existing.eq_ignore_ascii_case(head)) {
            out.push(head.to_owned());
        }
    }
    out
}

/// Whether `existing` equals `head` ASCII case-insensitively with every `_` in `head` read as
/// `-`: the same answer as `existing.eq_ignore_ascii_case(&head.replace('_', "-"))`, since both
/// are one ASCII byte, without the allocation.
fn eq_underscore_as_dash(existing: &str, head: &str) -> bool {
    existing.len() == head.len()
        && existing.bytes().zip(head.bytes()).all(|(e, h)| {
            let h = if h == b'_' { b'-' } else { h };
            e.eq_ignore_ascii_case(&h)
        })
}

/// Parses a comma-separated BCP 47 tag list (as returned by Android's
/// `LocaleList.toLanguageTags()`) into normalized, deduplicated tags in preference order.
pub fn parse_bcp47_tag_list(tags: &str) -> Vec<String> {
    normalize(tags.split(','))
}

/// Merges two comma-separated BCP 47 tag lists with `primary_tags` (such as Android 13+
/// per-app `LocaleManager.getApplicationLocales()`) ordered ahead of `fallback_tags` (such as
/// `Configuration.locales`), trimming whitespace, dropping empty tags, and deduplicating while
/// preserving preference order.
pub fn merge_bcp47_tag_lists(primary_tags: &str, fallback_tags: &str) -> Vec<String> {
    normalize(primary_tags.split(',').chain(fallback_tags.split(',')))
}

/// Stores normalized Android preferred languages in the process-wide store shared by `rune` and
/// `rune-i18n`, returning the stored normalized list.
pub fn set_android_languages(languages: Vec<String>) -> Vec<String> {
    let normalized = normalize(languages);
    let prev = {
        let mut guard = ANDROID_LANGUAGES.write().unwrap_or_else(|e| e.into_inner());
        guard.replace(normalized.clone())
    };
    drop(prev);
    normalized
}

/// Parses a comma-separated BCP 47 tag list from Android (`LocaleManager.getApplicationLocales()`
/// merged ahead of `Configuration.locales`) and stores it for both `rune` and `rune-i18n`.
pub fn set_android_languages_from_tags(tags: &str) -> Vec<String> {
    set_android_languages(parse_bcp47_tag_list(tags))
}

/// Merges Android per-app (`LocaleManager.getApplicationLocales()`) and system
/// (`Configuration.locales`) comma-separated tag lists with per-app locales first, storing and
/// returning the normalized list for both `rune` and `rune-i18n`.
pub fn set_android_languages_merged(app_tags: &str, system_tags: &str) -> Vec<String> {
    set_android_languages(merge_bcp47_tag_lists(app_tags, system_tags))
}

/// Snapshot of the latest Android preferred language list pushed by the Android host, or `None`
/// before the first JNI sync.
pub fn android_languages() -> Option<Vec<String>> {
    ANDROID_LANGUAGES.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Clears the process-wide Android preferred language store back to `None` (for tests).
pub fn clear_android_languages() {
    let prev = {
        let mut guard = ANDROID_LANGUAGES.write().unwrap_or_else(|e| e.into_inner());
        guard.take()
    };
    drop(prev);
}

#[cfg(test)]
#[path = "languages_tests.rs"]
mod tests;
