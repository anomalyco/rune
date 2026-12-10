//! Android fallback selection: which configured families cover a run's scripts in its locale
//! (CJK language order, script tags, `compact` vs `elegant` variants), plus the math, symbol
//! and emoji fallbacks a run needs.

use std::path::PathBuf;

use super::{FamilyVariant, FontConfig, LangTag, push_sans_fallback_fonts, push_unique, sans_fallback_fonts};
use crate::fonts::fallback;
use crate::fonts::system_fonts::coverage::script_tags;

impl LangTag {
    fn effective_script(&self) -> Option<&str> {
        if let Some(script) = self.script.as_deref() {
            return Some(script);
        }
        default_script_for_lang(&self.lang)
    }
}

impl FontConfig {
    /// Fallback font files for `chars` in `locale`, honouring script tags, CJK language order,
    /// `compact` vs `elegant` variants, and excluding `fallbackFor="serif"` faces from default
    /// sans fallbacks.
    pub(in crate::fonts::system_fonts) fn fallback_family_files(&self, chars: &[char], locale: Option<&str>) -> Vec<PathBuf> {
        if chars.is_empty() || self.families.is_empty() {
            return Vec::new();
        }
        let locale_tag = locale.and_then(LangTag::parse);
        let scripts = script_tags(chars);
        let mut needs_emoji = false;
        let mut needs_math = false;
        let mut needs_symbols = false;
        for &ch in chars {
            if fallback::is_emoji(ch.encode_utf8(&mut [0; 4])) || fallback::is_pictographic(ch) {
                needs_emoji = true;
            } else if fallback::is_math_alphanumeric(ch) {
                needs_math = true;
            } else if fallback::needs_symbols(ch)
                || (!ch.is_ascii() && char_script_is_common_or_inherited(ch))
            {
                needs_symbols = true;
            }
        }

        let mut out = Vec::new();
        for script in &scripts {
            match script {
                b"Hani" => self.push_han_fallbacks(locale_tag.as_ref(), &mut out),
                b"Hira" | b"Kana" => self.push_cjk_bucket(CjkBucket::Jpan, &mut out),
                b"Hang" => self.push_cjk_bucket(CjkBucket::Kore, &mut out),
                b"Bopo" => {
                    let before = out.len();
                    self.push_script_fallbacks(b"Bopo", locale_tag.as_ref(), &mut out);
                    if out.len() == before {
                        self.push_cjk_bucket(CjkBucket::Hant, &mut out);
                    }
                }
                _ => {
                    let before = out.len();
                    self.push_script_fallbacks(script, locale_tag.as_ref(), &mut out);
                    if out.len() == before && matches!(script, b"Latn" | b"Cyrl" | b"Grek") {
                        self.push_named_family("sans-serif", None, &mut out);
                    }
                }
            }
        }

        if needs_math {
            self.push_tagged_or_stem("zmth", &["notosansmath", "math"], &mut out);
        }
        if needs_symbols {
            self.push_tagged_or_stem("zsym", &["notosanssymbols", "notosanssymbols2"], &mut out);
        }
        if needs_emoji {
            for path in self.emoji_files() {
                push_unique(&mut out, &path);
            }
        }

        if out.is_empty() {
            // Last-resort unnamed, untagged fallback families (e.g. legacy `DroidSansFallback.ttf`).
            for fam in &self.families {
                if fam.name.is_none() && fam.langs.is_empty() {
                    for font in sans_fallback_fonts(fam) {
                        if !needs_emoji && font.base_stem.contains("emoji") {
                            continue;
                        }
                        push_unique(&mut out, &font.path);
                    }
                }
            }
        }
        out
    }

    fn push_han_fallbacks(&self, locale: Option<&LangTag>, out: &mut Vec<PathBuf>) {
        let order: &[CjkBucket] = match locale {
            Some(l) if &*l.lang == "ja" || l.script.as_deref() == Some("jpan") => {
                &[CjkBucket::Jpan, CjkBucket::Hans, CjkBucket::Hant, CjkBucket::Kore]
            }
            Some(l) if &*l.lang == "ko" || l.script.as_deref() == Some("kore") => {
                &[CjkBucket::Kore, CjkBucket::Hans, CjkBucket::Hant, CjkBucket::Jpan]
            }
            Some(l)
                if &*l.lang == "zh"
                    && matches!(l.region.as_deref(), Some("hk" | "mo")) =>
            {
                &[
                    CjkBucket::HantHk,
                    CjkBucket::Hant,
                    CjkBucket::Hans,
                    CjkBucket::Jpan,
                    CjkBucket::Kore,
                ]
            }
            Some(l)
                if &*l.lang == "zh"
                    && (l.script.as_deref() == Some("hant")
                        || l.region.as_deref() == Some("tw")) =>
            {
                &[CjkBucket::Hant, CjkBucket::Hans, CjkBucket::Jpan, CjkBucket::Kore]
            }
            _ => &[CjkBucket::Hans, CjkBucket::Hant, CjkBucket::Jpan, CjkBucket::Kore],
        };
        for &bucket in order {
            self.push_cjk_bucket(bucket, out);
        }
    }

    fn push_cjk_bucket(&self, bucket: CjkBucket, out: &mut Vec<PathBuf>) {
        let mut matches: Vec<(FamilyVariant, usize)> = self
            .families
            .iter()
            .enumerate()
            .filter(|(_, fam)| fam.langs.iter().any(|tag| tag_matches_cjk(tag, bucket)))
            .map(|(i, fam)| (fam.variant, i))
            .collect();
        // Family index `i` is unique, so the key is total: unstable is exact.
        matches.sort_unstable_by_key(|&(variant, i)| (variant, i));
        for (_, idx) in matches {
            push_sans_fallback_fonts(&self.families[idx], out);
        }
    }

    fn push_script_fallbacks(&self, script: &[u8; 4], locale: Option<&LangTag>, out: &mut Vec<PathBuf>) {
        let script_bytes = script.map(|b| b.to_ascii_lowercase());
        let script_lower = std::str::from_utf8(&script_bytes).unwrap_or_default();
        let locale_lang = locale.map(|l| &*l.lang).filter(|l| *l != "und");

        let mut ranked: Vec<(u8, FamilyVariant, usize)> = Vec::new();
        for (i, fam) in self.families.iter().enumerate() {
            if fam.langs.is_empty() {
                continue;
            }
            let mut best_tier: Option<u8> = None;
            for tag in &*fam.langs {
                let tag_script = tag.effective_script();
                if tag_script != Some(script_lower) {
                    continue;
                }
                let tier = if let Some(loc_lang) = locale_lang
                    && &*tag.lang == loc_lang
                {
                    0u8
                } else if &*tag.lang == "und" || is_generic_lang_for_script(&tag.lang, script_lower) {
                    1u8
                } else {
                    2u8
                };
                best_tier = Some(best_tier.map_or(tier, |prev| prev.min(tier)));
            }
            if let Some(tier) = best_tier {
                ranked.push((tier, fam.variant, i));
            }
        }
        // Family index `i` is unique, so the key is total: unstable is exact.
        ranked.sort_unstable_by_key(|&(tier, variant, i)| (tier, variant, i));
        let has_primary = ranked.iter().any(|&(tier, _, _)| tier <= 1);
        for (tier, _, idx) in ranked {
            if has_primary && tier > 1 {
                break;
            }
            push_sans_fallback_fonts(&self.families[idx], out);
        }
    }

    fn push_tagged_or_stem(&self, script_lower: &str, stems: &[&str], out: &mut Vec<PathBuf>) {
        let before = out.len();
        for fam in &self.families {
            if fam.langs.iter().any(|t| t.script.as_deref() == Some(script_lower)) {
                push_sans_fallback_fonts(fam, out);
            }
        }
        if out.len() == before {
            for fam in &self.families {
                for font in sans_fallback_fonts(fam) {
                    if stems.iter().any(|s| &*font.base_stem == *s) {
                        push_unique(out, &font.path);
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CjkBucket {
    Hans,
    Hant,
    HantHk,
    Jpan,
    Kore,
}

fn tag_matches_cjk(tag: &LangTag, bucket: CjkBucket) -> bool {
    match bucket {
        CjkBucket::Hans => {
            tag.script.as_deref() == Some("hans")
                || (&*tag.lang == "zh"
                    && tag.script.is_none()
                    && matches!(tag.region.as_deref(), None | Some("cn" | "sg")))
        }
        CjkBucket::Hant => {
            tag.script.as_deref() == Some("hant")
                || (&*tag.lang == "zh"
                    && tag.script.is_none()
                    && matches!(tag.region.as_deref(), Some("tw" | "hk" | "mo")))
        }
        CjkBucket::HantHk => {
            &*tag.lang == "zh" && matches!(tag.region.as_deref(), Some("hk" | "mo"))
        }
        CjkBucket::Jpan => {
            &*tag.lang == "ja" || matches!(tag.script.as_deref(), Some("jpan" | "hira" | "kana"))
        }
        CjkBucket::Kore => {
            &*tag.lang == "ko" || matches!(tag.script.as_deref(), Some("kore" | "hang"))
        }
    }
}

const GENERIC_LANG_SCRIPTS: &[(&str, &str)] = &[
    ("ar", "arab"), ("he", "hebr"), ("iw", "hebr"), ("hi", "deva"), ("bn", "beng"),
    ("th", "thai"), ("lo", "laoo"), ("my", "mymr"), ("km", "khmr"), ("bo", "tibt"),
    ("am", "ethi"), ("ta", "taml"), ("te", "telu"), ("kn", "knda"), ("ml", "mlym"),
    ("gu", "gujr"), ("pa", "guru"), ("or", "orya"), ("si", "sinh"), ("ka", "geor"),
    ("hy", "armn"), ("el", "grek"),
];

fn default_script_for_lang(lang: &str) -> Option<&'static str> {
    if let Some(&(_, script)) = GENERIC_LANG_SCRIPTS.iter().find(|&&(l, _)| l == lang) {
        return Some(script);
    }
    match lang {
        "fa" | "ur" | "ps" | "ug" => Some("arab"),
        "yi" => Some("hebr"),
        "mr" | "ne" | "sa" => Some("deva"),
        "as" => Some("beng"),
        "ti" => Some("ethi"),
        "ru" | "uk" | "bg" | "sr" | "be" => Some("cyrl"),
        "ja" => Some("jpan"),
        "ko" => Some("kore"),
        "zh" => Some("hani"),
        _ => None,
    }
}

fn is_generic_lang_for_script(lang: &str, script: &str) -> bool {
    GENERIC_LANG_SCRIPTS.iter().any(|&(l, s)| l == lang && s == script)
}

fn char_script_is_common_or_inherited(ch: char) -> bool {
    use icu_properties::{CodePointMapData, props::Script as UScript};
    matches!(CodePointMapData::<UScript>::new().get(ch), UScript::Common | UScript::Inherited)
}
