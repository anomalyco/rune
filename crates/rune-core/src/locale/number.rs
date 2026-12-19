//! Locale-derived decimal and thousands-grouping symbols ([`DecimalSymbols`]).

use super::tag::{likely_region, lower2, parse_tag, upper2};

/// Locale-specific decimal and thousands-grouping separators for numeric entry and display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecimalSymbols {
    /// Character separating the integer and fractional parts (default `'.'`).
    pub decimal: char,
    /// Optional character separating thousands groups in the integer part (default `Some(',')`).
    pub grouping: Option<char>,
}

impl Default for DecimalSymbols {
    fn default() -> Self {
        Self { decimal: '.', grouping: Some(',') }
    }
}

impl DecimalSymbols {
    /// Creates a [`DecimalSymbols`] pair explicitly.
    pub const fn new(decimal: char, grouping: Option<char>) -> Self {
        Self { decimal, grouping }
    }

    /// Derives CLDR decimal and grouping symbols from a BCP 47 or POSIX locale tag.
    ///
    /// Empty, `"C"`, `"POSIX"`, or unrecognized tags fall back to [`Self::default`] (`'.'` and
    /// `Some(',')`).
    pub fn from_locale(locale: &str) -> Self {
        let Some(tag) = parse_tag(locale) else {
            return Self::default();
        };
        let lang = lower2(tag.lang);
        let region = tag
            .region
            .and_then(upper2)
            .or_else(|| likely_region(tag.lang, tag.script).and_then(upper2));

        if let Some(l) = lang {
            // Swiss conventions: German/Italian/Romansh use `.` + `'`; French uses `,` + NNBSP.
            if matches!(region.as_ref(), Some(b"CH" | b"LI")) {
                return match &l {
                    b"fr" => Self::new(',', Some('\u{202F}')),
                    _ => Self::new('.', Some('\'')),
                };
            }

            match &l {
                // French uses narrow no-break space (U+202F) for grouping and comma for decimal.
                b"fr" => return Self::new(',', Some('\u{202F}')),
                // Space-grouped comma-decimal locales (NBSP U+00A0 in CLDR).
                b"fi" | b"sv" | b"nb" | b"nn" | b"no" | b"cs" | b"sk" | b"pl" | b"ru" | b"uk"
                | b"be" | b"bg" | b"et" | b"lv" | b"lt" | b"hu" | b"kk" | b"uz" | b"sq" | b"af" => {
                    return Self::new(',', Some('\u{00A0}'));
                }
                // Spanish in Latin America (`419`) and North/Central America & Peru uses dot
                // decimal + comma grouping.
                b"es" => {
                    if tag.region == Some("419") {
                        return Self::new('.', Some(','));
                    }
                    return match region.as_ref() {
                        Some(
                            b"MX" | b"US" | b"PR" | b"PE" | b"GT" | b"HN" | b"NI" | b"PA" | b"SV"
                            | b"DO",
                        ) => Self::new('.', Some(',')),
                        _ => Self::new(',', Some('.')),
                    };
                }
                // Dot-grouped comma-decimal locales.
                b"de" | b"nl" | b"da" | b"it" | b"pt" | b"tr" | b"el" | b"ro" | b"hr" | b"sr"
                | b"sl" | b"bs" | b"mk" | b"is" | b"id" | b"in" | b"vi" | b"ca" | b"eu" | b"gl"
                | b"ka" | b"az" | b"hy" => {
                    return Self::new(',', Some('.'));
                }
                // South African English uses comma decimal + NBSP grouping in CLDR.
                b"en" if matches!(region.as_ref(), Some(b"ZA")) => {
                    return Self::new(',', Some('\u{00A0}'));
                }
                // Maghreb Arabic locales use comma decimal + dot grouping.
                b"ar" if matches!(region.as_ref(), Some(b"DZ" | b"MA" | b"TN" | b"LY")) => {
                    return Self::new(',', Some('.'));
                }
                b"en" | b"ja" | b"zh" | b"ko" | b"he" | b"iw" | b"th" | b"hi" | b"bn" | b"ta"
                | b"te" | b"mr" | b"gu" | b"kn" | b"ml" | b"pa" | b"ms" | b"km" | b"lo" | b"my"
                | b"sw" | b"am" | b"ne" | b"si" | b"ga" | b"cy" | b"ur" | b"ar" | b"fa" | b"mt"
                | b"mn" | b"dv" => return Self::default(),
                _ => {}
            }
        }

        if tag.lang.eq_ignore_ascii_case("gsw") {
            return Self::new('.', Some('\''));
        }

        match region.as_ref() {
            Some(b"CH" | b"LI") => Self::new('.', Some('\'')),
            Some(b"FR" | b"MC") => Self::new(',', Some('\u{202F}')),
            Some(
                b"SE" | b"FI" | b"NO" | b"CZ" | b"SK" | b"PL" | b"RU" | b"UA" | b"BY" | b"BG"
                | b"EE" | b"LV" | b"LT" | b"HU" | b"KZ" | b"UZ" | b"AL" | b"ZA",
            ) => Self::new(',', Some('\u{00A0}')),
            Some(
                b"DE" | b"AT" | b"NL" | b"BE" | b"DK" | b"IT" | b"ES" | b"PT" | b"BR" | b"AR"
                | b"CL" | b"CO" | b"UY" | b"VE" | b"EC" | b"BO" | b"PY" | b"TR" | b"GR" | b"RO"
                | b"HR" | b"RS" | b"SI" | b"BA" | b"MK" | b"IS" | b"ID" | b"VN" | b"GE" | b"AZ"
                | b"AM",
            ) => Self::new(',', Some('.')),
            _ => Self::default(),
        }
    }
}