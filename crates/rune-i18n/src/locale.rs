//! Matching preferred languages to supported locales.

use std::borrow::Cow;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use icu_locale::{LanguageIdentifier, Locale, LocaleExpander, subtags::Language};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct ParsedTag {
    raw: LanguageIdentifier,
    max: LanguageIdentifier,
}

/// The best-matching supported locale for `preferred` (BCP 47 tags, most wanted first).
///
/// Each preferred tag is maximized with CLDR likely subtags and matched in ranked passes against
/// `supported` (returning the first matching index in the highest-ranked pass):
/// 1. Exact maximized `(language, script, region)` with matching explicit language and region subtag
///    (so `en-US` beats bare `en`, and `no` beats `nb` when explicitly listed).
/// 2. Exact maximized `(language, script, region)` (e.g. `en-GB` picks `en-GB` over `en-US`,
///    `pt-BR` picks `pt-BR` or `pt` over `pt-PT`, `zh-TW` picks `zh-Hant` over `zh-Hans`).
/// 3. Exact maximized `(language, script)` ignoring region (e.g. `de-AT` picks `de`, `zh-HK`
///    picks `zh-Hant`, `pa-PK` picks `pa-Arab-PK` while `pa-IN` does not, `nn-SE` picks `nn-NO`
///    over `nb-NO`).
/// 4. Norwegian cross-tag fallback between `no`, `nb`, and `nn` with matching maximized script
///    (only after exact `nb`/`nn`/`no` matches fail).
///
/// Returns the index into `supported`, or `None` when nothing matches.
#[inline]
pub fn negotiate<'a>(preferred: impl IntoIterator<Item = &'a str>, supported: &[&str]) -> Option<usize> {
    negotiate_inner(&mut preferred.into_iter(), supported)
}

/// Non-generic body of [`negotiate`], compiled once for every caller's iterator.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn negotiate_inner<'a>(preferred: &mut dyn Iterator<Item = &'a str>, supported: &[&str]) -> Option<usize> {
    let expander = LocaleExpander::new_extended();
    let parse = |tag: &str| {
        let raw = Locale::try_from_str(&normalize_tag_sep(tag)).ok()?.id;
        let mut max = raw.clone();
        expander.maximize(&mut max);
        Some(ParsedTag { raw, max })
    };
    let targets: Vec<Option<ParsedTag>> = supported.iter().map(|tag| parse(tag)).collect();
    let find = |pred: &dyn Fn(&ParsedTag) -> bool| targets.iter().position(|t| t.as_ref().is_some_and(pred));

    preferred.filter_map(parse).find_map(|source| {
        let same_lang_script = |t: &ParsedTag| t.max.language == source.max.language && t.max.script == source.max.script;
        find(&|t| {
            same_lang_script(t)
                && t.max.region == source.max.region
                && t.raw.language == source.raw.language
                && t.raw.region == source.raw.region
        })
        .or_else(|| find(&|t| same_lang_script(t) && t.max.region == source.max.region))
        .or_else(|| find(&same_lang_script))
        .or_else(|| {
            is_norwegian(source.max.language)
                .then(|| find(&|t| is_norwegian(t.max.language) && t.max.script == source.max.script))
                .flatten()
        })
    })
}

/// Non-generic body of [`negotiate`] on browser `wasm32-unknown-unknown`, expanding likely
/// subtags via `new Intl.Locale(tag).maximize()`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn negotiate_inner<'a>(preferred: &mut dyn Iterator<Item = &'a str>, supported: &[&str]) -> Option<usize> {
    use crate::web_intl::{MaximizedTag, parse_maximized_tag};

    let targets: Vec<Option<MaximizedTag>> = supported.iter().copied().map(parse_maximized_tag).collect();
    let find = |pred: &dyn Fn(&MaximizedTag) -> bool| targets.iter().position(|t| t.as_ref().is_some_and(pred));

    preferred.filter_map(parse_maximized_tag).find_map(|source| {
        let same_lang_script = |t: &MaximizedTag| {
            t.max_language == source.max_language && t.max_script == source.max_script
        };
        find(&|t| {
            same_lang_script(t)
                && t.max_region == source.max_region
                && t.raw_language == source.raw_language
                && t.raw_region == source.raw_region
        })
        .or_else(|| find(&|t| same_lang_script(t) && t.max_region == source.max_region))
        .or_else(|| find(&same_lang_script))
        .or_else(|| {
            is_norwegian_str(&source.max_language)
                .then(|| find(&|t| is_norwegian_str(&t.max_language) && t.max_script == source.max_script))
                .flatten()
        })
    })
}

pub(crate) fn normalize_tag_sep(tag: &str) -> Cow<'_, str> {
    match tag.contains('_') {
        true => Cow::Owned(tag.replace('_', "-")),
        false => Cow::Borrowed(tag),
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn is_norwegian(language: Language) -> bool {
    matches!(language.as_str(), "no" | "nb" | "nn")
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn is_norwegian_str(language: &str) -> bool {
    matches!(language, "no" | "nb" | "nn")
}
