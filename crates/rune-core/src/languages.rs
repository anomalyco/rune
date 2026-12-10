//! The languages a user prefers, as BCP 47 (RFC 5646) tags, and the shapes an OS reports them
//! in.
//!
//! A window's language (its text shaping locale and its translated strings) and a message
//! catalog's answer to "which language does this person want?" are the same question, asked of
//! the same OS settings. The tag normalization, the POSIX locale variables and Windows'
//! `MULTI_SZ` language list live here once so `rune` and `rune-i18n` cannot disagree about what
//! the OS said.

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

/// Pushes `raw` as a trimmed tag unless it is empty or `out` already lists it.
///
/// For sources that hand tags out one at a time (an `NSArray` or a JS array) rather than as an
/// iterator a caller can collect.
pub fn push_tag(out: &mut Vec<String>, raw: &str) {
    let tag = raw.trim();
    if tag.is_empty() || out.iter().any(|existing| existing == tag) {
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
    let mut out: Vec<String> = Vec::new();
    let names = var("LANGUAGE").unwrap_or_default();
    let singles = ["LC_ALL", "LC_MESSAGES", "LANG"].map(|name| var(name).unwrap_or_default());
    for value in names.split(':').chain(singles.iter().map(String::as_str)) {
        let head = value.split(['.', '@']).next().unwrap_or("").trim();
        if head.is_empty() || head == "C" || head == "POSIX" {
            continue;
        }
        if head.contains('_') {
            let tag = head.replace('_', "-");
            if !out.contains(&tag) {
                out.push(tag);
            }
        } else if !out.iter().any(|existing| existing == head) {
            out.push(head.to_owned());
        }
    }
    out
}

#[cfg(test)]
#[path = "languages_tests.rs"]
mod tests;
