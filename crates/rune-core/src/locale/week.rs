//! Civil weekday enum ([`Weekday`]) and CLDR `weekData` first-day-of-week resolution.

use super::tag::{is_m49_region, likely_region, parse_tag, upper2};

/// Day of the week for civil calendar grids and locale week rules.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Weekday {
    #[default]
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

impl Weekday {
    /// Zero-based index from Sunday (`Sunday = 0` .. `Saturday = 6`).
    pub const fn num_days_from_sunday(self) -> u8 {
        match self {
            Weekday::Sunday => 0,
            Weekday::Monday => 1,
            Weekday::Tuesday => 2,
            Weekday::Wednesday => 3,
            Weekday::Thursday => 4,
            Weekday::Friday => 5,
            Weekday::Saturday => 6,
        }
    }

    /// Zero-based index from Monday (`Monday = 0` .. `Sunday = 6`).
    pub const fn num_days_from_monday(self) -> u8 {
        (self.num_days_from_sunday() + 6) % 7
    }

    /// Resolves a Sunday-based day index modulo 7 (`0 = Sunday`, `1 = Monday`, ...).
    pub const fn from_sunday_index(index: u8) -> Weekday {
        match index % 7 {
            0 => Weekday::Sunday,
            1 => Weekday::Monday,
            2 => Weekday::Tuesday,
            3 => Weekday::Wednesday,
            4 => Weekday::Thursday,
            5 => Weekday::Friday,
            _ => Weekday::Saturday,
        }
    }

    /// The following day of the week.
    pub const fn next(self) -> Weekday {
        Self::from_sunday_index(self.num_days_from_sunday() + 1)
    }

    /// The preceding day of the week.
    pub const fn prev(self) -> Weekday {
        Self::from_sunday_index(self.num_days_from_sunday() + 6)
    }

    /// Two-letter English abbreviation for compact calendar column headers (`"Su"` .. `"Sa"`).
    pub const fn short_name(self) -> &'static str {
        match self {
            Weekday::Sunday => "Su",
            Weekday::Monday => "Mo",
            Weekday::Tuesday => "Tu",
            Weekday::Wednesday => "We",
            Weekday::Thursday => "Th",
            Weekday::Friday => "Fr",
            Weekday::Saturday => "Sa",
        }
    }

    /// Full English weekday name for screen-reader labels (`"Sunday"` .. `"Saturday"`).
    pub const fn full_name(self) -> &'static str {
        match self {
            Weekday::Sunday => "Sunday",
            Weekday::Monday => "Monday",
            Weekday::Tuesday => "Tuesday",
            Weekday::Wednesday => "Wednesday",
            Weekday::Thursday => "Thursday",
            Weekday::Friday => "Friday",
            Weekday::Saturday => "Saturday",
        }
    }

    /// Resolves the first day of the week from a BCP 47 or POSIX locale tag using explicit
    /// `-u-fw-*` overrides and the 73 non-Monday territories in CLDR `weekData`.
    ///
    /// Returns `None` for empty, `"C"`, `"POSIX"`, `"und"` without region/`-u-fw-*`, or
    /// unrecognized tags so callers can distinguish a real locale preference from a fallback.
    pub fn try_first_day_from_locale(locale: &str) -> Option<Weekday> {
        let tag = parse_tag(locale)?;
        if let Some(fw) = tag.fw
            && let Some(day) = parse_fw_subtag(fw)
        {
            return Some(day);
        }
        let region = tag.region.or_else(|| likely_region(tag.lang, tag.script))?;
        if is_m49_region(region) {
            return Some(Weekday::Monday);
        }
        let code = upper2(region)?;
        Some(first_day_for_region(code))
    }

    /// Resolves the first day of the week from a BCP 47 or POSIX locale tag, falling back to
    /// [`Weekday::Sunday`] when `locale` is empty or unrecognized.
    pub fn first_day_from_locale(locale: &str) -> Weekday {
        Self::try_first_day_from_locale(locale).unwrap_or(Weekday::Sunday)
    }
}

fn parse_fw_subtag(fw: &str) -> Option<Weekday> {
    if fw.eq_ignore_ascii_case("sun") {
        Some(Weekday::Sunday)
    } else if fw.eq_ignore_ascii_case("mon") {
        Some(Weekday::Monday)
    } else if fw.eq_ignore_ascii_case("tue") {
        Some(Weekday::Tuesday)
    } else if fw.eq_ignore_ascii_case("wed") {
        Some(Weekday::Wednesday)
    } else if fw.eq_ignore_ascii_case("thu") {
        Some(Weekday::Thursday)
    } else if fw.eq_ignore_ascii_case("fri") {
        Some(Weekday::Friday)
    } else if fw.eq_ignore_ascii_case("sat") {
        Some(Weekday::Saturday)
    } else {
        None
    }
}

/// Territories in CLDR / ICU 78.3 `supplementalData.xml` (`weekData/firstDay`) whose week does
/// not begin on Monday (`001` default).
fn first_day_for_region(code: [u8; 2]) -> Weekday {
    match &code {
        // 14 Saturday-start territories (AE moved to Monday in CLDR / ICU 78)
        b"AF" | b"BH" | b"DJ" | b"DZ" | b"EG" | b"IQ" | b"IR" | b"JO" | b"KW" | b"LY" | b"OM"
        | b"QA" | b"SD" | b"SY" => Weekday::Saturday,
        // 1 Friday-start territory
        b"MV" => Weekday::Friday,
        // 57 Sunday-start territories (AU moved to Monday; IS is Sunday in CLDR / ICU 78)
        b"AG" | b"AS" | b"BD" | b"BR" | b"BS" | b"BT" | b"BW" | b"BZ" | b"CA" | b"CN" | b"CO"
        | b"DM" | b"DO" | b"ET" | b"GT" | b"GU" | b"HK" | b"HN" | b"ID" | b"IL" | b"IN" | b"IS"
        | b"JM" | b"JP" | b"KE" | b"KH" | b"KR" | b"LA" | b"MH" | b"MM" | b"MO" | b"MT" | b"MX"
        | b"MZ" | b"NI" | b"NP" | b"PA" | b"PE" | b"PH" | b"PK" | b"PR" | b"PT" | b"PY" | b"SA"
        | b"SG" | b"SV" | b"TH" | b"TT" | b"TW" | b"UM" | b"US" | b"VE" | b"VI" | b"WS" | b"YE"
        | b"ZA" | b"ZW" => Weekday::Sunday,
        // CLDR `001` default (includes AU, AE, GB, DE, FR, etc.)
        _ => Weekday::Monday,
    }
}