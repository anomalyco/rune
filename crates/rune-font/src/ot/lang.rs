//! Compact, allocation-free BCP-47 [`Language`] tag parser and OpenType `LangSys` mapper.

use core::fmt;
use core::ops::Deref;
use core::str::FromStr;

use crate::be::Tag;

const MAX_LANG_BYTES: usize = 48;
const MAX_LANG_TAGS: usize = 4;

/// Error returned when parsing an empty or non-ASCII BCP-47 language tag.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LanguageParseError;

impl fmt::Display for LanguageParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("invalid BCP-47 language tag")
    }
}

impl core::error::Error for LanguageParseError {}

/// Normalized, stack-stored BCP-47 language tag (lowercase ASCII, `'-'`-separated, zero heap
/// allocations).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Language {
    bytes: [u8; MAX_LANG_BYTES],
    len: u8,
}

impl Language {
    /// Returns the normalized lowercase BCP-47 tag string (e.g. `"zh-hant-hk"`).
    #[inline]
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    /// Maps this BCP-47 language tag to ordered OpenType four-byte `LangSys` candidate tags.
    ///
    /// Callers try each candidate in order before falling back to the script's default `LangSys`.
    pub fn to_opentype_tags(&self) -> LangTags {
        let s = self.as_str();
        if let Some(tag) = parse_hbot_override(s) {
            return LangTags::one(tag);
        }
        let mut parts = s.split('-');
        let Some(mut primary) = parts.next() else {
            return LangTags::EMPTY;
        };
        if primary == "x" || primary == "und" {
            return LangTags::EMPTY;
        }

        let mut script: Option<&str> = None;
        let mut region: Option<&str> = None;
        let mut is_polyton = false;
        let mut is_ipa = false;
        let mut seen_min = false;

        for sub in parts {
            if sub.len() == 1 {
                break;
            }
            if primary == "zh" && script.is_none() && region.is_none() {
                match sub {
                    "yue" | "cmn" | "wuu" | "hak" | "nan" | "hsn" | "gan" | "lzh" => {
                        primary = sub;
                        continue;
                    }
                    "guoyu" => {
                        primary = "cmn";
                        continue;
                    }
                    "hakka" => {
                        primary = "hak";
                        continue;
                    }
                    "xiang" => {
                        primary = "hsn";
                        continue;
                    }
                    "min" => {
                        seen_min = true;
                        continue;
                    }
                    _ => {}
                }
            }
            if seen_min && sub == "nan" {
                primary = "nan";
                seen_min = false;
                continue;
            }
            seen_min = false;
            if script.is_none() && sub.len() == 4 && sub.bytes().all(|b| b.is_ascii_alphabetic()) {
                script = Some(sub);
            } else if region.is_none()
                && ((sub.len() == 2 && sub.bytes().all(|b| b.is_ascii_alphabetic()))
                    || (sub.len() == 3 && sub.bytes().all(|b| b.is_ascii_digit())))
            {
                region = Some(sub);
            } else if sub == "polyton" {
                is_polyton = true;
            } else if sub == "fonipa" {
                is_ipa = true;
            }
        }

        if is_ipa {
            return LangTags::one(Tag::new(*b"IPPH"));
        }

        if matches!(
            primary,
            "zh" | "cmn" | "wuu" | "yue" | "lzh" | "gan" | "hak" | "hsn" | "nan"
        ) {
            return map_chinese(primary, script, region);
        }

        match primary {
            "el" | "ell" | "gre" if is_polyton => LangTags::two(t(b"PGR "), t(b"ELL ")),
            "grc" => LangTags::two(t(b"PGR "), t(b"ELL ")),
            "ro" | "ron" | "rum" if region == Some("md") => LangTags::two(t(b"MOL "), t(b"ROM ")),
            "mo" | "mol" => LangTags::two(t(b"MOL "), t(b"ROM ")),
            "nl" | "nld" | "dut" if region == Some("be") => LangTags::two(t(b"FLE "), t(b"NLD ")),
            "ar" | "ara" if matches!(region, Some("ma" | "dz" | "tn" | "ly" | "mr")) => {
                LangTags::two(t(b"MOR "), t(b"ARA "))
            }
            "sh" | "hbs" => LangTags::three(t(b"SRB "), t(b"HRV "), t(b"BOS ")),
            "tl" | "tgl" | "fil" => LangTags::two(t(b"TGL "), t(b"PIL ")),
            "sr" | "srp" | "cnr" => LangTags::one(t(b"SRB ")),
            "bs" | "bos" => LangTags::two(t(b"BOS "), t(b"HRV ")),
            "no" | "nor" | "nb" | "nob" => LangTags::one(t(b"NOR ")),
            _ => match map_primary(primary) {
                Some(tag) => LangTags::one(tag),
                None => LangTags::EMPTY,
            },
        }
    }

    /// Returns the highest-priority OpenType `LangSys` tag, if any.
    #[inline]
    pub fn primary_tag(&self) -> Option<Tag> {
        self.to_opentype_tags().first().copied()
    }
}

impl FromStr for Language {
    type Err = LanguageParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.is_empty() {
            return Err(LanguageParseError);
        }
        let mut bytes = [0u8; MAX_LANG_BYTES];
        let mut len = 0usize;
        let mut last_sep = 0usize;
        let mut prev_sep = true;
        for b in s.bytes() {
            let norm = if b == b'_' {
                b'-'
            } else {
                b.to_ascii_lowercase()
            };
            if norm == b'-' {
                if prev_sep {
                    return Err(LanguageParseError);
                }
                prev_sep = true;
            } else if norm.is_ascii_alphanumeric() {
                prev_sep = false;
            } else {
                return Err(LanguageParseError);
            }
            if len < MAX_LANG_BYTES {
                if norm == b'-' {
                    last_sep = len;
                }
                bytes[len] = norm;
                len += 1;
            } else if last_sep > 0 {
                bytes[last_sep..len].fill(0);
                len = last_sep;
                last_sep = 0;
                break;
            } else {
                break;
            }
        }
        while len > 0 && bytes[len - 1] == b'-' {
            len -= 1;
            bytes[len] = 0;
        }
        if len == 0 || (prev_sep && s.len() <= MAX_LANG_BYTES) {
            return Err(LanguageParseError);
        }
        Ok(Self {
            bytes,
            len: len as u8,
        })
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ordered list of up to four candidate OpenType `LangSys` tags returned by
/// [`Language::to_opentype_tags`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LangTags {
    tags: [Tag; MAX_LANG_TAGS],
    len: u8,
}

impl Default for LangTags {
    #[inline]
    fn default() -> Self {
        Self::EMPTY
    }
}

impl LangTags {
    /// Empty candidate list (use the script's default `LangSys`).
    pub const EMPTY: Self = Self {
        tags: [Tag::new(*b"dflt"); MAX_LANG_TAGS],
        len: 0,
    };

    #[inline]
    const fn one(a: Tag) -> Self {
        Self {
            tags: [a, a, a, a],
            len: 1,
        }
    }

    #[inline]
    const fn two(a: Tag, b: Tag) -> Self {
        Self {
            tags: [a, b, b, b],
            len: 2,
        }
    }

    #[inline]
    const fn three(a: Tag, b: Tag, c: Tag) -> Self {
        Self {
            tags: [a, b, c, c],
            len: 3,
        }
    }

    /// Returns the active candidate tags as a slice in priority order.
    #[inline]
    pub fn as_slice(&self) -> &[Tag] {
        &self.tags[..self.len as usize]
    }
}

impl Deref for LangTags {
    type Target = [Tag];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[Tag]> for LangTags {
    #[inline]
    fn as_ref(&self) -> &[Tag] {
        self.as_slice()
    }
}

#[inline]
const fn t(bytes: &[u8; 4]) -> Tag {
    Tag::new(*bytes)
}

/// Parses HarfBuzz private-use `-hbot` overrides inside a BCP-47 `x-` section (both standalone
/// `x-hbot...` and trailing `en-x-hbot...`), supporting both 4-char `hbotabcd` tags and
/// hexadecimal `hbot-XXXXXXXX` raw tags.
fn parse_hbot_override(s: &str) -> Option<Tag> {
    let priv_use = if let Some(rest) = s.strip_prefix("x-") {
        rest
    } else {
        let idx = s.find("-x-")?;
        &s[idx + 3..]
    };
    let mut iter = priv_use.split('-').peekable();
    while let Some(sub) = iter.next() {
        let mut raw = if sub == "hbot" {
            let hex = iter.peek()?;
            parse_hex_u32(hex.get(..8)?)?
        } else if let Some(rest) = sub.strip_prefix("hbot") {
            let mut bytes = [b' '; 4];
            let mut n = 0usize;
            for b in rest.bytes().take(4) {
                if !b.is_ascii_alphanumeric() {
                    break;
                }
                bytes[n] = b.to_ascii_uppercase();
                n += 1;
            }
            if n == 0 {
                return None;
            }
            u32::from_be_bytes(bytes)
        } else {
            continue;
        };
        if raw & 0xDFDF_DFDF == u32::from_be_bytes(*b"DFLT") {
            raw ^= !0xDFDF_DFDF;
        }
        return Some(Tag::from_u32(raw));
    }
    None
}

fn parse_hex_u32(hex: &str) -> Option<u32> {
    if hex.len() != 8 {
        return None;
    }
    let mut out = 0u32;
    for b in hex.bytes() {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'a'..=b'f' => (b - b'a' + 10) as u32,
            _ => return None,
        };
        out = (out << 4) | digit;
    }
    Some(out)
}

fn map_chinese(primary: &str, script: Option<&str>, region: Option<&str>) -> LangTags {
    if script == Some("hans") {
        return LangTags::one(t(b"ZHS "));
    }
    if script == Some("latn") {
        return LangTags::EMPTY;
    }
    if matches!(region, Some("hk" | "mo")) {
        return LangTags::two(t(b"ZHH "), t(b"ZHT "));
    }
    if script == Some("hant") || region == Some("tw") {
        return LangTags::one(t(b"ZHT "));
    }
    if matches!(region, Some("cn" | "sg" | "my")) {
        return LangTags::one(t(b"ZHS "));
    }
    match primary {
        "yue" => LangTags::two(t(b"ZHH "), t(b"ZHT ")),
        "lzh" | "nan" => LangTags::one(t(b"ZHT ")),
        _ => LangTags::one(t(b"ZHS ")),
    }
}

fn map_primary(primary: &str) -> Option<Tag> {
    let raw = match primary {
        "ab" | "abk" => b"ABK ",
        "af" | "afr" => b"AFK ",
        "am" | "amh" => b"AMH ",
        "ar" | "ara" => b"ARA ",
        "as" | "asm" => b"ASM ",
        "az" | "aze" => b"AZE ",
        "ba" | "bak" => b"BSH ",
        "be" | "bel" => b"BEL ",
        "bg" | "bul" => b"BGR ",
        "bn" | "ben" => b"BEN ",
        "bo" | "bod" | "tib" => b"TIB ",
        "br" | "bre" => b"BRE ",
        "ca" | "cat" => b"CAT ",
        "ce" | "che" => b"CHE ",
        "crh" => b"CRT ",
        "cs" | "ces" | "cze" => b"CSY ",
        "cv" | "chv" => b"CHU ",
        "cy" | "cym" | "wel" => b"WEL ",
        "da" | "dan" => b"DAN ",
        "de" | "deu" | "ger" => b"DEU ",
        "dv" | "div" => b"DIV ",
        "dz" | "dzo" => b"DZN ",
        "el" | "ell" | "gre" => b"ELL ",
        "en" | "eng" => b"ENG ",
        "eo" | "epo" => b"NTO ",
        "es" | "spa" => b"ESP ",
        "et" | "est" => b"ETI ",
        "eu" | "eus" | "baq" => b"EUQ ",
        "fa" | "fas" | "per" => b"FAR ",
        "fi" | "fin" => b"FIN ",
        "fo" | "fao" => b"FOS ",
        "fr" | "fra" | "fre" => b"FRA ",
        "fy" | "fry" => b"FRI ",
        "ga" | "gle" => b"IRI ",
        "gd" | "gla" => b"GAE ",
        "gl" | "glg" => b"GAL ",
        "gu" | "guj" => b"GUJ ",
        "ha" | "hau" => b"HAU ",
        "haw" => b"HAW ",
        "he" | "heb" | "iw" => b"IWR ",
        "hi" | "hin" => b"HIN ",
        "hr" | "hrv" => b"HRV ",
        "hu" | "hun" => b"HUN ",
        "hy" | "hye" | "arm" => b"HYE ",
        "id" | "ind" | "in" => b"IND ",
        "ig" | "ibo" => b"IBO ",
        "is" | "isl" | "ice" => b"ISL ",
        "it" | "ita" => b"ITA ",
        "ja" | "jpn" => b"JAN ",
        "jv" | "jav" => b"JAV ",
        "ka" | "kat" | "geo" => b"KAT ",
        "kk" | "kaz" => b"KAZ ",
        "km" | "khm" => b"KHM ",
        "kn" | "kan" => b"KAN ",
        "ko" | "kor" => b"KOR ",
        "kok" => b"KOK ",
        "ks" | "kas" => b"KSH ",
        "ku" | "kur" => b"KUR ",
        "ky" | "kir" => b"KIR ",
        "la" | "lat" => b"LAT ",
        "lo" | "lao" => b"LAO ",
        "lt" | "lit" => b"LTH ",
        "lv" | "lav" => b"LVI ",
        "mai" => b"MTH ",
        "mi" | "mri" | "mao" => b"MRI ",
        "mk" | "mkd" | "mac" => b"MKD ",
        "ml" | "mal" => b"MAL ",
        "mn" | "mon" => b"MNG ",
        "mni" => b"MNI ",
        "mr" | "mar" => b"MAR ",
        "ms" | "msa" | "may" | "zsm" => b"MLY ",
        "mt" | "mlt" => b"MTS ",
        "my" | "mya" | "bur" => b"BRM ",
        "ne" | "nep" => b"NEP ",
        "nl" | "nld" | "dut" => b"NLD ",
        "nn" | "nno" => b"NYN ",
        "or" | "ori" => b"ORI ",
        "os" | "oss" => b"OSS ",
        "pa" | "pan" => b"PAN ",
        "pl" | "pol" => b"PLK ",
        "ps" | "pus" => b"PAS ",
        "pt" | "por" => b"PTG ",
        "ro" | "ron" | "rum" => b"ROM ",
        "ru" | "rus" => b"RUS ",
        "sa" | "san" => b"SAN ",
        "sah" => b"YAK ",
        "sat" => b"SAT ",
        "sd" | "snd" => b"SND ",
        "si" | "sin" => b"SNH ",
        "sk" | "slk" | "slo" => b"SKY ",
        "sl" | "slv" => b"SLV ",
        "sm" | "smo" => b"SMO ",
        "so" | "som" => b"SML ",
        "sq" | "sqi" | "alb" => b"SQI ",
        "su" | "sun" => b"SUN ",
        "sv" | "swe" => b"SVE ",
        "sw" | "swa" => b"SWK ",
        "syc" | "syr" => b"SYR ",
        "ta" | "tam" => b"TAM ",
        "te" | "tel" => b"TEL ",
        "tg" | "tgk" => b"TAJ ",
        "th" | "tha" => b"THA ",
        "ti" | "tir" => b"TGY ",
        "tk" | "tuk" => b"TKM ",
        "to" | "ton" => b"TGN ",
        "tr" | "tur" => b"TRK ",
        "tt" | "tat" => b"TAT ",
        "ug" | "uig" => b"UYG ",
        "uk" | "ukr" => b"UKR ",
        "ur" | "urd" => b"URD ",
        "uz" | "uzb" => b"UZB ",
        "vi" | "vie" => b"VIT ",
        "xh" | "xho" => b"XHS ",
        "yi" | "yid" | "ji" => b"JII ",
        "yo" | "yor" => b"YBA ",
        "zu" | "zul" => b"ZUL ",
        _ => return None,
    };
    Some(Tag::new(*raw))
}
