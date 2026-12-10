//! Matching preferred languages to supported locales.

use std::borrow::Cow;

use icu_locale::{LanguageIdentifier, Locale, LocaleExpander, subtags::Language};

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

fn normalize_tag_sep(tag: &str) -> Cow<'_, str> {
    match tag.contains('_') {
        true => Cow::Owned(tag.replace('_', "-")),
        false => Cow::Borrowed(tag),
    }
}

fn is_norwegian(language: Language) -> bool {
    matches!(language.as_str(), "no" | "nb" | "nn")
}
