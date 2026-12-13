//! Matching preferred languages to supported locales.

use std::borrow::Cow;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use icu_locale::{
    LanguageIdentifier, Locale, LocaleExpander,
    subtags::{Region, Script, Variants},
};

trait NegotiateTag {
    type Variants: Eq + ?Sized;

    fn raw_language(&self) -> &str;
    fn raw_script(&self) -> Option<&str>;
    fn raw_region(&self) -> Option<&str>;
    fn variants(&self) -> &Self::Variants;
    fn max_language(&self) -> &str;
    fn max_script(&self) -> Option<&str>;
    fn max_region(&self) -> Option<&str>;
    fn is_norwegian(&self) -> bool;
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct ParsedTag {
    raw: LanguageIdentifier,
    max: LanguageIdentifier,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl NegotiateTag for ParsedTag {
    type Variants = Variants;

    fn raw_language(&self) -> &str {
        self.raw.language.as_str()
    }

    fn raw_script(&self) -> Option<&str> {
        self.raw.script.as_ref().map(Script::as_str)
    }

    fn raw_region(&self) -> Option<&str> {
        self.raw.region.as_ref().map(Region::as_str)
    }

    fn variants(&self) -> &Self::Variants {
        &self.raw.variants
    }

    fn max_language(&self) -> &str {
        self.max.language.as_str()
    }

    fn max_script(&self) -> Option<&str> {
        self.max.script.as_ref().map(Script::as_str)
    }

    fn max_region(&self) -> Option<&str> {
        self.max.region.as_ref().map(Region::as_str)
    }

    fn is_norwegian(&self) -> bool {
        is_norwegian_str(self.max.language.as_str())
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
impl NegotiateTag for crate::web_intl::MaximizedTag {
    type Variants = [Box<str>];

    fn raw_language(&self) -> &str {
        &self.raw_language
    }

    fn raw_script(&self) -> Option<&str> {
        self.raw_script.as_deref()
    }

    fn raw_region(&self) -> Option<&str> {
        self.raw_region.as_deref()
    }

    fn variants(&self) -> &Self::Variants {
        &self.variants
    }

    fn max_language(&self) -> &str {
        &self.max_language
    }

    fn max_script(&self) -> Option<&str> {
        self.max_script.as_deref()
    }

    fn max_region(&self) -> Option<&str> {
        self.max_region.as_deref()
    }

    fn is_norwegian(&self) -> bool {
        is_norwegian_str(&self.max_language)
    }
}

/// The best-matching supported locale for `preferred` (BCP 47 tags, most wanted first).
///
/// Each preferred tag is maximized with CLDR likely subtags (ignoring Unicode, transform, and
/// private-use extensions such as `-u-`, `-t-`, and `-x-`) and matched in ranked passes against
/// `supported` (returning the first matching index in the highest-ranked pass), preferring
/// matching normalized variant subtags at each geographic specificity tier before falling back
/// across variants:
/// 0. Exact normalized language identifier `(language, script, region, variants)`.
/// 1. Exact maximized `(language, script, region)` with matching explicit language, region, and
///    variants (so `ca-ES-valencia` beats `ca-ES`, `en-US` beats bare `en`, and `no` beats `nb`).
/// 2. Exact maximized `(language, script, region)` with matching variants (e.g. `ca-valencia`
///    picks `ca-ES-valencia` over `ca-ES`, bare `ca` picks `ca-ES` over `ca-ES-valencia`,
///    `en-GB` picks `en-GB` over `en-US`, `pt-BR` picks `pt-BR` or `pt` over `pt-PT`, `zh-TW`
///    picks `zh-Hant` over `zh-Hans`).
/// 3. Exact maximized `(language, script, region)` with matching explicit language and region,
///    falling back across variants (so `ca-ES-valencia` falls back to `ca-ES` ahead of `ca`, and
///    `de-AT-1996` picks `de-AT` over `de-CH-1996`).
/// 4. Exact maximized `(language, script, region)`, falling back across variants.
/// 5. Exact maximized `(language, script)` with matching variants, ignoring region (e.g.
///    `ca-AD-valencia` picks `ca-ES-valencia` over `ca-ES`).
/// 6. Exact maximized `(language, script)`, ignoring region and variants (e.g. `de-AT` picks `de`,
///    `zh-HK` picks `zh-Hant`, `pa-PK` picks `pa-Arab-PK` while `pa-IN` does not, `nn-SE` picks
///    `nn-NO` over `nb-NO`).
/// 7. Norwegian cross-tag fallback between `no`, `nb`, and `nn` with matching maximized script,
///    preferring matching variants before falling back across variants (only after exact
///    `nb`/`nn`/`no` matches fail).
///
/// Returns the index into `supported`, or `None` when nothing matches.
#[inline]
pub fn negotiate<'a>(preferred: impl IntoIterator<Item = &'a str>, supported: &[&str]) -> Option<usize> {
    negotiate_inner(&mut preferred.into_iter(), supported)
}

fn negotiate_with<T: NegotiateTag>(
    preferred: &mut dyn Iterator<Item = &str>,
    supported: &[&str],
    mut parse: impl FnMut(&str) -> Option<T>,
) -> Option<usize> {
    let targets: Vec<Option<T>> = supported.iter().map(|tag| parse(tag)).collect();
    let find = |pred: &dyn Fn(&T) -> bool| targets.iter().position(|t| t.as_ref().is_some_and(pred));

    preferred.filter_map(parse).find_map(|source| {
        let same_lang_script = |t: &T| {
            t.max_language() == source.max_language() && t.max_script() == source.max_script()
        };
        let same_max_region = |t: &T| t.max_region() == source.max_region();
        let same_raw_lang_region = |t: &T| {
            t.raw_language() == source.raw_language() && t.raw_region() == source.raw_region()
        };
        let same_variants = |t: &T| t.variants() == source.variants();

        // Pass 0: exact normalized LanguageIdentifier (language, script, region, variants).
        find(&|t| {
            same_raw_lang_region(t)
                && t.raw_script() == source.raw_script()
                && same_variants(t)
        })
        // Pass 1: maximized (language, script, region) + explicit language/region + matching variants.
        .or_else(|| {
            find(&|t| {
                same_lang_script(t)
                    && same_max_region(t)
                    && same_raw_lang_region(t)
                    && same_variants(t)
            })
        })
        // Pass 2: maximized (language, script, region) + matching variants.
        .or_else(|| find(&|t| same_lang_script(t) && same_max_region(t) && same_variants(t)))
        // Pass 3: maximized (language, script, region) + explicit language/region (variant fallback).
        .or_else(|| find(&|t| same_lang_script(t) && same_max_region(t) && same_raw_lang_region(t)))
        // Pass 4: maximized (language, script, region) (variant fallback).
        .or_else(|| find(&|t| same_lang_script(t) && same_max_region(t)))
        // Pass 5: maximized (language, script) + matching variants, cross-region.
        .or_else(|| find(&|t| same_lang_script(t) && same_variants(t)))
        // Pass 6: maximized (language, script) (variant fallback).
        .or_else(|| find(&same_lang_script))
        // Pass 7: Norwegian cross-tag fallback with matching maximized script + variants.
        .or_else(|| {
            source
                .is_norwegian()
                .then(|| {
                    find(&|t| {
                        t.is_norwegian()
                            && t.max_script() == source.max_script()
                            && same_variants(t)
                    })
                })
                .flatten()
        })
        // Pass 8: Norwegian cross-tag fallback with matching maximized script (variant fallback).
        .or_else(|| {
            source
                .is_norwegian()
                .then(|| find(&|t| t.is_norwegian() && t.max_script() == source.max_script()))
                .flatten()
        })
    })
}

/// Non-generic body of [`negotiate`], compiled once for every caller's iterator.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn negotiate_inner(preferred: &mut dyn Iterator<Item = &str>, supported: &[&str]) -> Option<usize> {
    let expander = LocaleExpander::new_extended();
    negotiate_with(preferred, supported, |tag| {
        let raw = Locale::try_from_str(&normalize_tag_sep(tag)).ok()?.id;
        let mut max = raw.clone();
        expander.maximize(&mut max);
        Some(ParsedTag { raw, max })
    })
}

/// Non-generic body of [`negotiate`] on browser `wasm32-unknown-unknown`, expanding likely
/// subtags via `new Intl.Locale(tag).maximize()`.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
fn negotiate_inner(preferred: &mut dyn Iterator<Item = &str>, supported: &[&str]) -> Option<usize> {
    negotiate_with(preferred, supported, crate::web_intl::parse_maximized_tag)
}

pub(crate) fn normalize_tag_sep(tag: &str) -> Cow<'_, str> {
    match tag.contains('_') {
        true => Cow::Owned(tag.replace('_', "-")),
        false => Cow::Borrowed(tag),
    }
}

fn is_norwegian_str(language: &str) -> bool {
    matches!(language, "no" | "nb" | "nn")
}
