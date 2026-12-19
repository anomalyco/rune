//! Zero-allocation BCP 47 / POSIX locale tag parsing and CLDR likely-region resolution.

/// Parsed components of a BCP 47 or POSIX locale tag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedTag<'a> {
    pub(crate) lang: &'a str,
    pub(crate) script: Option<&'a str>,
    pub(crate) region: Option<&'a str>,
    pub(crate) fw: Option<&'a str>,
}

/// Parses a BCP 47 or POSIX locale tag (for example `"de_DE.UTF-8@euro"`, `"en-US-u-fw-mon"`, or
/// `"zh-Hant"`), returning `None` for empty, `"C"`, `"POSIX"`, or malformed primary language tags.
pub(crate) fn parse_tag<'a>(raw: &'a str) -> Option<ParsedTag<'a>> {
    let head = raw.trim().split(['.', '@']).next().unwrap_or("").trim();
    if head.is_empty() || head.eq_ignore_ascii_case("C") || head.eq_ignore_ascii_case("POSIX") {
        return None;
    }

    let mut parts = head.split(['-', '_']).filter(|p| !p.is_empty()).peekable();
    let lang = parts.next()?;
    if !(2..=3).contains(&lang.len()) || !lang.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }

    let mut out = ParsedTag {
        lang,
        script: None,
        region: None,
        fw: None,
    };

    let mut seen_singleton = false;
    let mut in_u = false;

    while let Some(part) = parts.next() {
        if part.len() == 1 {
            seen_singleton = true;
            if part.eq_ignore_ascii_case("x") {
                break;
            }
            in_u = part.eq_ignore_ascii_case("u");
            continue;
        }
        if in_u {
            if part.len() == 2 && part.eq_ignore_ascii_case("fw")
                && let Some(v) = take_ext_val(&mut parts)
            {
                out.fw = Some(v);
            }
            continue;
        }
        if seen_singleton {
            continue;
        }
        if out.script.is_none()
            && out.region.is_none()
            && part.len() == 4
            && part.bytes().all(|b| b.is_ascii_alphabetic())
        {
            out.script = Some(part);
        } else if out.region.is_none()
            && ((part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()))
                || is_m49_region(part))
        {
            out.region = Some(part);
        }
    }

    Some(out)
}

fn take_ext_val<'a, I: Iterator<Item = &'a str>>(
    iter: &mut core::iter::Peekable<I>,
) -> Option<&'a str> {
    let next = iter.peek().copied()?;
    if next.len() >= 3 && next.bytes().all(|b| b.is_ascii_alphanumeric()) {
        iter.next()
    } else {
        None
    }
}

/// Returns whether `s` is a 3-digit UN M.49 numeric region subtag (such as `"001"`, `"150"`, or
/// `"419"`).
pub(crate) fn is_m49_region(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_digit())
}

/// Returns `s` as 2 uppercase ASCII bytes when `s` is a 2-letter ASCII code.
pub(crate) fn upper2(s: &str) -> Option<[u8; 2]> {
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_alphabetic() {
        Some([b[0].to_ascii_uppercase(), b[1].to_ascii_uppercase()])
    } else {
        None
    }
}

/// Returns `s` as 2 lowercase ASCII bytes when `s` is a 2-letter ASCII code.
pub(crate) fn lower2(s: &str) -> Option<[u8; 2]> {
    let b = s.as_bytes();
    if b.len() == 2 && b[0].is_ascii_alphabetic() && b[1].is_ascii_alphabetic() {
        Some([b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase()])
    } else {
        None
    }
}

/// Resolves the CLDR likely ISO 3166-1 alpha-2 region for a primary language (and optional script)
/// when no explicit region subtag was supplied.
pub(crate) fn likely_region(lang: &str, script: Option<&str>) -> Option<&'static str> {
    if lang.eq_ignore_ascii_case("zh") {
        return Some(match script {
            Some(s) if s.eq_ignore_ascii_case("Hant") => "TW",
            _ => "CN",
        });
    }
    if lang.eq_ignore_ascii_case("pa") {
        return Some(match script {
            Some(s) if s.eq_ignore_ascii_case("Arab") => "PK",
            _ => "IN",
        });
    }
    if lang.eq_ignore_ascii_case("uz") {
        return Some(match script {
            Some(s) if s.eq_ignore_ascii_case("Arab") => "AF",
            _ => "UZ",
        });
    }
    if lang.eq_ignore_ascii_case("az") {
        return Some(match script {
            Some(s) if s.eq_ignore_ascii_case("Arab") => "IR",
            _ => "AZ",
        });
    }
    if lang.eq_ignore_ascii_case("fil") || lang.eq_ignore_ascii_case("tl") {
        return Some("PH");
    }
    if lang.eq_ignore_ascii_case("gsw") {
        return Some("CH");
    }

    let code = lower2(lang)?;
    Some(match &code {
        b"af" => "ZA",
        b"am" => "ET",
        b"ar" => "EG",
        b"be" => "BY",
        b"bg" => "BG",
        b"bn" => "BD",
        b"bs" => "BA",
        b"ca" | b"es" | b"eu" | b"gl" => "ES",
        b"cs" => "CZ",
        b"cy" => "GB",
        b"da" => "DK",
        b"de" => "DE",
        b"dv" => "MV",
        b"el" => "GR",
        b"en" => "US",
        b"et" => "EE",
        b"fa" => "IR",
        b"fi" => "FI",
        b"fr" => "FR",
        b"ga" => "IE",
        b"gu" | b"hi" | b"kn" | b"ml" | b"mr" | b"ta" | b"te" => "IN",
        b"he" | b"iw" => "IL",
        b"hr" => "HR",
        b"hu" => "HU",
        b"hy" => "AM",
        b"id" | b"in" => "ID",
        b"is" => "IS",
        b"it" => "IT",
        b"ja" => "JP",
        b"ka" => "GE",
        b"kk" => "KZ",
        b"km" => "KH",
        b"ko" => "KR",
        b"lo" => "LA",
        b"lt" => "LT",
        b"lv" => "LV",
        b"mk" => "MK",
        b"mn" => "MN",
        b"ms" => "MY",
        b"mt" => "MT",
        b"my" => "MM",
        b"nb" | b"nn" | b"no" => "NO",
        b"ne" => "NP",
        b"nl" => "NL",
        b"pl" => "PL",
        b"pt" => "BR",
        b"rm" => "CH",
        b"ro" => "RO",
        b"ru" => "RU",
        b"si" => "LK",
        b"sk" => "SK",
        b"sl" => "SI",
        b"sq" => "AL",
        b"sr" => "RS",
        b"sv" => "SE",
        b"sw" => "TZ",
        b"th" => "TH",
        b"tr" => "TR",
        b"uk" => "UA",
        b"ur" => "PK",
        b"vi" => "VN",
        _ => return None,
    })
}

/// Returns whether `c` is a Unicode BiDi formatting mark or BOM that ICU/`Intl` formatters may
/// emit around localized date or number literals.
#[inline]
pub(crate) const fn is_bidi_mark(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}