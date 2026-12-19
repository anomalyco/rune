use super::{DateFieldFormat, DateOrder, DateSep, DecimalSymbols, Weekday};

#[test]
fn weekday_first_day_from_locale_honors_fw_extension_and_cldr_territories() {
    // Explicit BCP 47 `-u-fw-*` overrides territory defaults.
    assert_eq!(Weekday::try_first_day_from_locale("en-US-u-fw-mon"), Some(Weekday::Monday));
    assert_eq!(Weekday::try_first_day_from_locale("de-DE-u-fw-sun"), Some(Weekday::Sunday));
    assert_eq!(Weekday::try_first_day_from_locale("fr-FR-u-fw-fri"), Some(Weekday::Friday));
    assert_eq!(Weekday::try_first_day_from_locale("ja-JP-u-fw-sat"), Some(Weekday::Saturday));
    assert_eq!(Weekday::try_first_day_from_locale("en-GB-u-fw-wed"), Some(Weekday::Wednesday));

    // CLDR weekData territories (Sunday, Monday, Saturday, Friday).
    assert_eq!(Weekday::first_day_from_locale("en-US"), Weekday::Sunday);
    assert_eq!(Weekday::first_day_from_locale("en_US.UTF-8"), Weekday::Sunday);
    assert_eq!(Weekday::first_day_from_locale("ja-JP"), Weekday::Sunday);
    assert_eq!(Weekday::first_day_from_locale("he-IL"), Weekday::Sunday);
    assert_eq!(Weekday::first_day_from_locale("pt-BR"), Weekday::Sunday);
    assert_eq!(Weekday::first_day_from_locale("pt-PT"), Weekday::Sunday);

    assert_eq!(Weekday::first_day_from_locale("en-GB"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("de-DE"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("de_DE@euro"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("fr-FR"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("sv-SE"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("nl-NL"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("en-NZ"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("en-AU"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("ar-AE"), Weekday::Monday);
    assert_eq!(Weekday::first_day_from_locale("is-IS"), Weekday::Sunday);

    assert_eq!(Weekday::first_day_from_locale("ar-EG"), Weekday::Saturday);
    assert_eq!(Weekday::first_day_from_locale("fa-IR"), Weekday::Saturday);

    assert_eq!(Weekday::first_day_from_locale("dv-MV"), Weekday::Friday);

    // Empty / POSIX / unknown tags return None from try_* and Sunday from default helper.
    for raw in ["", "C", "POSIX", "C.UTF-8", "und", "not_valid!!!"] {
        assert_eq!(Weekday::try_first_day_from_locale(raw), None, "{raw}");
        assert_eq!(Weekday::first_day_from_locale(raw), Weekday::Sunday, "{raw}");
    }
}

#[test]
fn date_sep_inline_buffer_truncates_on_utf8_char_boundaries() {
    assert!(DateSep::EMPTY.is_empty());
    assert_eq!(DateSep::new(". ").as_str(), ". ");
    assert_eq!(DateSep::new("年").as_str(), "年");

    // 6 CJK chars = 18 bytes > 15 -> cleanly truncated to 5 chars (15 bytes).
    let long = DateSep::new("年月日年月日年");
    assert_eq!(long.as_str(), "年月日年月");
    assert_eq!(long.len(), 15);
}

#[test]
fn date_field_format_from_locale_matches_cldr_short_numeric_dates() {
    let cases = [
        ("cs-CZ", "9. 3. 2026", DateOrder::Dmy),
        ("de-DE", "09.03.2026", DateOrder::Dmy),
        ("de_DE.UTF-8@euro", "09.03.2026", DateOrder::Dmy),
        ("en-GB", "09/03/2026", DateOrder::Dmy),
        ("en-US", "3/9/2026", DateOrder::Mdy),
        ("en", "3/9/2026", DateOrder::Mdy),
        ("hu-HU", "2026. 03. 09.", DateOrder::Ymd),
        ("nl-NL", "9-3-2026", DateOrder::Dmy),
        ("ko-KR", "2026. 3. 9.", DateOrder::Ymd),
        ("hr-HR", "09. 03. 2026.", DateOrder::Dmy),
        ("ja-JP", "2026/03/09", DateOrder::Ymd),
        ("zh-CN", "2026/3/9", DateOrder::Ymd),
        ("sv-SE", "2026-03-09", DateOrder::Ymd),
        ("fr-CA", "2026-03-09", DateOrder::Ymd),
        ("", "2026-03-09", DateOrder::Ymd),
        ("C", "2026-03-09", DateOrder::Ymd),
        ("iso", "2026-03-09", DateOrder::Ymd),
    ];

    for (tag, expected, order) in cases {
        let fmt = DateFieldFormat::from_locale(tag);
        assert_eq!(fmt.order(), order, "order for {tag}");
        assert_eq!(DateOrder::from_locale(tag), order, "DateOrder::from_locale({tag})");
        assert_eq!(fmt.format_ymd(2026, 3, 9), expected, "format_ymd for {tag}");
        assert_eq!(fmt.parse_ymd(expected), Some((2026, 3, 9)), "round-trip parse for {tag}");
        // Every locale format also accepts ISO YYYY-MM-DD paste.
        assert_eq!(fmt.parse_ymd("2026-03-09"), Some((2026, 3, 9)), "ISO fallback for {tag}");
    }
}

#[test]
fn date_field_format_resolves_un_m49_numeric_regions() {
    let es = DateFieldFormat::from_locale("es");
    for tag in ["es-419", "es_419", "ES-419", "es-Latn-419", "es-419-u-ca-gregory", "es_419.UTF-8"] {
        let fmt = DateFieldFormat::try_from_locale(tag).expect(tag);
        assert_eq!(fmt, es, "format for {tag}");
        assert_eq!(fmt.order(), DateOrder::Dmy, "order for {tag}");
        assert_eq!(fmt.format_ymd(2026, 12, 19), "19/12/2026", "dec19 for {tag}");
        assert_eq!(fmt.format_ymd(2026, 3, 9), "9/3/2026", "mar9 for {tag}");
        assert_eq!(fmt.parse_ymd("19/12/2026"), Some((2026, 12, 19)), "parse for {tag}");
    }

    let en_gb = DateFieldFormat::from_locale("en-GB");
    for tag in ["en-001", "en-150", "en_001", "en-Latn-001", "EN-150-u-hc-h23"] {
        let fmt = DateFieldFormat::try_from_locale(tag).expect(tag);
        assert_eq!(fmt, en_gb, "format for {tag}");
        assert_eq!(fmt.format_ymd(2026, 3, 9), "09/03/2026", "mar9 for {tag}");
        assert_eq!(fmt.format_ymd(2026, 12, 19), "19/12/2026", "dec19 for {tag}");
    }

    // Other numeric regions fall back via `likely_region` (e.g. `ar-001` inherits `ar-EG`
    // `dd/MM/y`, not full CLDR `ar-001`'s unpadded `d/M/y` with RTL marks).
    assert_eq!(DateFieldFormat::try_from_locale("ar-001"), DateFieldFormat::try_from_locale("ar"));
    assert_eq!(DateFieldFormat::try_from_locale("fr-150"), DateFieldFormat::try_from_locale("fr"));
    assert_eq!(DateFieldFormat::try_from_locale("pt-419"), DateFieldFormat::try_from_locale("pt"));

    // Existing alpha-2 regional formats stay unchanged.
    assert_eq!(DateFieldFormat::from_locale("es-ES").format_ymd(2026, 3, 9), "9/3/2026");
    assert_eq!(DateFieldFormat::from_locale("es-CO").format_ymd(2026, 3, 9), "09/03/2026");
    assert_eq!(DateFieldFormat::from_locale("es-MX").format_ymd(2026, 3, 9), "09/03/2026");
    assert_eq!(DateFieldFormat::from_locale("es-US").format_ymd(2026, 3, 9), "3/9/2026");
    assert_eq!(DateFieldFormat::from_locale("pt-PT").format_ymd(2026, 3, 9), "09/03/2026");
    assert_eq!(DateFieldFormat::from_locale("en").format_ymd(2026, 3, 9), "3/9/2026");

    // Undetermined or unknown languages with UN M.49 regions still return None (ISO fallback).
    for tag in ["und", "und-001", "und-419", "xx-419"] {
        assert_eq!(DateFieldFormat::try_from_locale(tag), None, "try_from_locale({tag})");
        assert_eq!(DateFieldFormat::from_locale(tag), DateFieldFormat::iso(), "from_locale({tag})");
    }
}

#[test]
fn date_field_format_builders_bidi_stripping_and_bounds() {
    let custom = DateFieldFormat::custom(DateOrder::Ymd, "年", "月", "日", false, false);
    assert_eq!(custom.format_ymd(2026, 3, 9), "2026年3月9日");
    assert_eq!(custom.parse_ymd("2026年3月9日"), Some((2026, 3, 9)));

    let sep_fmt = DateFieldFormat::from_locale("hu-HU").with_separator("-");
    assert_eq!(sep_fmt.format_ymd(2026, 3, 9), "2026-03-09");
    assert_eq!(sep_fmt.trailing(), "");

    let custom_seps = DateFieldFormat::from_order(DateOrder::Dmy)
        .with_separators([". ", " / "], "!")
        .with_padding(false, false);
    assert_eq!(custom_seps.format_ymd(2026, 3, 9), "9. 3 / 2026!");
    assert_eq!(custom_seps.parse_ymd("9. 3 / 2026!"), Some((2026, 3, 9)));

    // Strips Unicode BiDi isolation / mark characters (e.g. LRM/RLM emitted by Intl).
    let de = DateFieldFormat::from_locale("de-DE");
    assert_eq!(de.parse_ymd("\u{200E}09.\u{200F}03.2026\u{202C}"), Some((2026, 3, 9)));

    // Rejects invalid civil dates and inputs exceeding the 64-byte bound.
    assert_eq!(de.parse_ymd("29.02.2026"), None);
    assert_eq!(de.parse_ymd("29.02.2024"), Some((2024, 2, 29)));
    let oversized = format!("{}09.03.2026", " ".repeat(60));
    assert_eq!(de.parse_ymd(&oversized), None);
}

#[test]
fn date_field_format_parse_ymd_trims_spaces_and_accepts_unpadded_iso() {
    let de = DateFieldFormat::from_locale("de-DE");
    assert_eq!(de.parse_ymd("9. 3. 2026"), Some((2026, 3, 9)));
    assert_eq!(de.parse_ymd("09 . 03 . 2026"), Some((2026, 3, 9)));
    assert_eq!(de.parse_ymd("2026-3-9"), Some((2026, 3, 9)));
    assert_eq!(de.parse_ymd("2026 - 3 - 9"), Some((2026, 3, 9)));

    let cs = DateFieldFormat::from_locale("cs-CZ");
    assert_eq!(cs.parse_ymd("9.3.2026"), Some((2026, 3, 9)));
    assert_eq!(cs.parse_ymd("9.  3.  2026"), Some((2026, 3, 9)));

    let us = DateFieldFormat::from_locale("en-US");
    assert_eq!(us.parse_ymd("3 / 9 / 2026"), Some((2026, 3, 9)));
    assert_eq!(us.parse_ymd("2026-3-9"), Some((2026, 3, 9)));

    // Whitespace-only separators still require at least one whitespace char.
    let ws = DateFieldFormat::custom(DateOrder::Ymd, " ", " ", "", false, false);
    assert_eq!(ws.parse_ymd("2026 3 9"), Some((2026, 3, 9)));
    assert_eq!(ws.parse_ymd("2026   3  9"), Some((2026, 3, 9)));
    assert_eq!(ws.parse_ymd("20260309"), None);

    // Invalid ISO shapes remain rejected.
    assert_eq!(de.parse_ymd("26-3-9"), None);
    assert_eq!(de.parse_ymd("2026-003-9"), None);
    assert_eq!(de.parse_ymd("2026-2-29"), None);
    assert_eq!(de.parse_ymd("2026-3-9-1"), None);
}

#[test]
fn decimal_symbols_from_locale_covers_major_conventions() {
    assert_eq!(DecimalSymbols::default(), DecimalSymbols::new('.', Some(',')));
    assert_eq!(DecimalSymbols::from_locale("en-US"), DecimalSymbols::new('.', Some(',')));
    assert_eq!(DecimalSymbols::from_locale("de-DE"), DecimalSymbols::new(',', Some('.')));
    assert_eq!(DecimalSymbols::from_locale("fr-FR"), DecimalSymbols::new(',', Some('\u{202F}')));
    assert_eq!(DecimalSymbols::from_locale("sv-SE"), DecimalSymbols::new(',', Some('\u{00A0}')));
    assert_eq!(DecimalSymbols::from_locale("de-CH"), DecimalSymbols::new('.', Some('\'')));
    assert_eq!(DecimalSymbols::from_locale("es-MX"), DecimalSymbols::new('.', Some(',')));
    assert_eq!(DecimalSymbols::from_locale("es-ES"), DecimalSymbols::new(',', Some('.')));
    assert_eq!(DecimalSymbols::from_locale(""), DecimalSymbols::default());
    assert_eq!(DecimalSymbols::from_locale("POSIX"), DecimalSymbols::default());
}