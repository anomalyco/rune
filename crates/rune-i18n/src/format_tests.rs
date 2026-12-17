use crate::{LocaleFormats, PluralCategory};

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn locale_formats_is_send_sync_and_debug() {
    assert_send_sync::<LocaleFormats>();
    let en = LocaleFormats::new("en-US");
    assert!(format!("{en:?}").contains("LocaleFormats"));
}

#[test]
fn plurals_follow_cldr_categories_across_languages() {
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.plural(0), PluralCategory::Other);
    assert_eq!(en.plural(1), PluralCategory::One);
    assert_eq!(en.plural(2), PluralCategory::Other);

    let pl = LocaleFormats::new("pl");
    assert_eq!(pl.plural(1), PluralCategory::One);
    assert_eq!(pl.plural(2), PluralCategory::Few);
    assert_eq!(pl.plural(5), PluralCategory::Many);
    assert_eq!(pl.plural(22), PluralCategory::Few);

    let ru = LocaleFormats::new("ru");
    assert_eq!(ru.plural(1), PluralCategory::One);
    assert_eq!(ru.plural(3), PluralCategory::Few);
    assert_eq!(ru.plural(5), PluralCategory::Many);
    assert_eq!(ru.plural(11), PluralCategory::Many);
    assert_eq!(ru.plural(21), PluralCategory::One);

    let ar = LocaleFormats::new("ar");
    assert_eq!(ar.plural(0), PluralCategory::Zero);
    assert_eq!(ar.plural(1), PluralCategory::One);
    assert_eq!(ar.plural(2), PluralCategory::Two);
    assert_eq!(ar.plural(3), PluralCategory::Few);
    assert_eq!(ar.plural(11), PluralCategory::Many);
    assert_eq!(ar.plural(100), PluralCategory::Other);
}

#[test]
fn integer_and_decimal_respect_locale_separators_and_rounding() {
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.integer(0), "0");
    assert_eq!(en.integer(1_234_567), "1,234,567");
    assert_eq!(en.integer(-42_000), "-42,000");
    assert_eq!(en.decimal(1_234.5, 2), "1,234.5");
    assert_eq!(en.decimal(1.235, 2), "1.24");
    assert_eq!(en.decimal(2.0, 3), "2");
    assert_eq!(en.decimal(f64::NAN, 2), "NaN");

    let de = LocaleFormats::new("de-DE");
    assert_eq!(de.integer(1_234_567), "1.234.567");
    assert_eq!(de.decimal(1_234.5, 2), "1.234,5");
    assert_eq!(de.decimal(1.235, 2), "1,24");
}

#[test]
fn conjunction_and_disjunction_lists_handle_all_lengths() {
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.list::<&str>(&[]), "");
    assert_eq!(en.list(&["a"]), "a");
    assert_eq!(en.list(&["a", "b"]), "a and b");
    assert_eq!(en.list(&["a", "b", "c"]), "a, b, and c");
    assert_eq!(en.list(&[String::from("x"), String::from("y")]), "x and y");

    assert_eq!(en.list_or::<&str>(&[]), "");
    assert_eq!(en.list_or(&["a"]), "a");
    assert_eq!(en.list_or(&["a", "b"]), "a or b");
    assert_eq!(en.list_or(&["a", "b", "c"]), "a, b, or c");
    assert_eq!(en.list_or(&[String::from("x"), String::from("y")]), "x or y");

    let de = LocaleFormats::new("de-DE");
    assert_eq!(de.list(&["a", "b", "c"]), "a, b und c");
    assert_eq!(de.list_or(&["a", "b", "c"]), "a, b oder c");
}

#[test]
fn invalid_and_empty_tags_fall_back_to_root_locale() {
    let root = LocaleFormats::new("und");
    for tag in ["", "not_a_valid_locale!!!", "123-???"] {
        let formats = LocaleFormats::new(tag);
        assert_eq!(formats.plural(1), root.plural(1));
        assert_eq!(formats.plural(2), root.plural(2));
        assert_eq!(formats.integer(1_234), root.integer(1_234));
        assert_eq!(formats.decimal(1_234.5, 2), root.decimal(1_234.5, 2));
        assert_eq!(formats.list(&["a", "b", "c"]), root.list(&["a", "b", "c"]));
        assert_eq!(formats.list_or(&["a", "b", "c"]), root.list_or(&["a", "b", "c"]));
    }
}

fn dec(s: &str) -> crate::Decimal {
    s.parse().expect("valid test decimal")
}

#[test]
fn signed_plurals_handle_negatives_and_i64_bounds_without_overflow() {
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.plural_i64(-1), PluralCategory::One);
    assert_eq!(en.plural_i64(0), PluralCategory::Other);
    assert_eq!(en.plural_i64(1), PluralCategory::One);
    assert_eq!(en.plural_i64(-2), PluralCategory::Other);
    assert_eq!(en.plural_i64(i64::MIN), PluralCategory::Other);
    assert_eq!(en.plural_i64(i64::MAX), PluralCategory::Other);

    let fr = LocaleFormats::new("fr");
    assert_eq!(fr.plural_i64(-1), PluralCategory::One);
    assert_eq!(fr.plural_i64(0), PluralCategory::One);
    assert_eq!(fr.plural_i64(1), PluralCategory::One);
    assert_eq!(fr.plural_i64(-2), PluralCategory::Other);
    assert_eq!(fr.plural_i64(-1_000_000), PluralCategory::Many);
    assert_eq!(fr.plural_i64(i64::MIN), PluralCategory::Other);

    let ru = LocaleFormats::new("ru");
    assert_eq!(ru.plural_i64(-1), PluralCategory::One);
    assert_eq!(ru.plural_i64(-2), PluralCategory::Few);
    assert_eq!(ru.plural_i64(-5), PluralCategory::Many);
    assert_eq!(ru.plural_i64(-11), PluralCategory::Many);
    assert_eq!(ru.plural_i64(-21), PluralCategory::One);
    // |i64::MIN| = 9_223_372_036_854_775_808 (ends in 8 -> Many)
    assert_eq!(ru.plural_i64(i64::MIN), PluralCategory::Many);
    assert_eq!(ru.plural_i64(i64::MIN + 1), PluralCategory::Many);
    assert_eq!(ru.plural_i64(i64::MAX), PluralCategory::Many);

    let pl = LocaleFormats::new("pl");
    assert_eq!(pl.plural_i64(-1), PluralCategory::One);
    assert_eq!(pl.plural_i64(-2), PluralCategory::Few);
    assert_eq!(pl.plural_i64(-5), PluralCategory::Many);
    assert_eq!(pl.plural_i64(-22), PluralCategory::Few);
    assert_eq!(pl.plural_i64(i64::MIN), PluralCategory::Many);

    let ar = LocaleFormats::new("ar");
    assert_eq!(ar.plural_i64(0), PluralCategory::Zero);
    assert_eq!(ar.plural_i64(-1), PluralCategory::One);
    assert_eq!(ar.plural_i64(-2), PluralCategory::Two);
    assert_eq!(ar.plural_i64(-3), PluralCategory::Few);
    assert_eq!(ar.plural_i64(-11), PluralCategory::Many);
    assert_eq!(ar.plural_i64(-100), PluralCategory::Other);
    // |i64::MIN| % 100 == 8 -> Few; i64::MAX % 100 == 7 -> Few
    assert_eq!(ar.plural_i64(i64::MIN), PluralCategory::Few);
    assert_eq!(ar.plural_i64(i64::MAX), PluralCategory::Few);

    for formats in [&en, &fr, &ru, &pl, &ar] {
        for n in [i64::MIN, i64::MIN + 1, -1_000_000, -21, -11, -5, -2, -1, 0, 1, 2, 5, 11, 21, i64::MAX] {
            assert_eq!(formats.plural_i64(n), formats.plural(n.unsigned_abs()));
            assert_eq!(formats.plural_i64(n), formats.plural_decimal(&crate::Decimal::from(n)));
        }
    }
}

#[test]
fn decimal_plurals_respect_cldr_v_f_t_operands() {
    // English: one = i = 1 and v = 0 (trailing zero changes 1 -> One into 1.0 -> Other)
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.plural_decimal(&dec("1")), PluralCategory::One);
    assert_eq!(en.plural_decimal(&dec("1.0")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("1.00")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("-1")), PluralCategory::One);
    assert_eq!(en.plural_decimal(&dec("-1.0")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("1.5")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("-1.5")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("0")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("0.0")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("-0")), PluralCategory::Other);
    assert_eq!(en.plural_decimal(&dec("-0.0")), PluralCategory::Other);

    // French: one = i = 0, 1 (regardless of v); many requires v = 0 on 1_000_000
    let fr = LocaleFormats::new("fr");
    assert_eq!(fr.plural_decimal(&dec("0")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("0.0")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("0.5")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("1")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("1.0")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("1.5")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("-1")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("-1.5")), PluralCategory::One);
    assert_eq!(fr.plural_decimal(&dec("2")), PluralCategory::Other);
    assert_eq!(fr.plural_decimal(&dec("2.0")), PluralCategory::Other);
    assert_eq!(fr.plural_decimal(&dec("1000000")), PluralCategory::Many);
    assert_eq!(fr.plural_decimal(&dec("1000000.0")), PluralCategory::Other);

    // Russian: one/few/many all require v = 0; any visible fraction digit -> Other
    let ru = LocaleFormats::new("ru");
    assert_eq!(ru.plural_decimal(&dec("1")), PluralCategory::One);
    assert_eq!(ru.plural_decimal(&dec("1.0")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("1.5")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("-1")), PluralCategory::One);
    assert_eq!(ru.plural_decimal(&dec("-1.0")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("2")), PluralCategory::Few);
    assert_eq!(ru.plural_decimal(&dec("2.0")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("5")), PluralCategory::Many);
    assert_eq!(ru.plural_decimal(&dec("5.0")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("0")), PluralCategory::Many);
    assert_eq!(ru.plural_decimal(&dec("0.0")), PluralCategory::Other);
    assert_eq!(ru.plural_decimal(&dec("21")), PluralCategory::One);
    assert_eq!(ru.plural_decimal(&dec("21.0")), PluralCategory::Other);

    // Arabic: rules use operand n (trailing zeros do not change n, non-zero fractions -> Other)
    let ar = LocaleFormats::new("ar");
    assert_eq!(ar.plural_decimal(&dec("0")), PluralCategory::Zero);
    assert_eq!(ar.plural_decimal(&dec("0.0")), PluralCategory::Zero);
    assert_eq!(ar.plural_decimal(&dec("1")), PluralCategory::One);
    assert_eq!(ar.plural_decimal(&dec("1.0")), PluralCategory::One);
    assert_eq!(ar.plural_decimal(&dec("-1.0")), PluralCategory::One);
    assert_eq!(ar.plural_decimal(&dec("1.5")), PluralCategory::Other);
    assert_eq!(ar.plural_decimal(&dec("2")), PluralCategory::Two);
    assert_eq!(ar.plural_decimal(&dec("2.0")), PluralCategory::Two);
    assert_eq!(ar.plural_decimal(&dec("2.5")), PluralCategory::Other);
    assert_eq!(ar.plural_decimal(&dec("3")), PluralCategory::Few);
    assert_eq!(ar.plural_decimal(&dec("3.0")), PluralCategory::Few);
    assert_eq!(ar.plural_decimal(&dec("3.5")), PluralCategory::Other);
    assert_eq!(ar.plural_decimal(&dec("11")), PluralCategory::Many);
    assert_eq!(ar.plural_decimal(&dec("11.0")), PluralCategory::Many);
    assert_eq!(ar.plural_decimal(&dec("11.5")), PluralCategory::Other);
    assert_eq!(ar.plural_decimal(&dec("100")), PluralCategory::Other);
    assert_eq!(ar.plural_decimal(&dec("100.0")), PluralCategory::Other);

    // Croatian: f operand (visible fraction digits WITH trailing zeros)
    let hr = LocaleFormats::new("hr");
    assert_eq!(hr.plural_decimal(&dec("0.1")), PluralCategory::One);
    assert_eq!(hr.plural_decimal(&dec("0.10")), PluralCategory::Other);
    assert_eq!(hr.plural_decimal(&dec("0.2")), PluralCategory::Few);
    assert_eq!(hr.plural_decimal(&dec("0.20")), PluralCategory::Other);
    assert_eq!(hr.plural_decimal(&dec("0.11")), PluralCategory::Other);
    assert_eq!(hr.plural_decimal(&dec("0.21")), PluralCategory::One);
    assert_eq!(hr.plural_decimal(&dec("1.0")), PluralCategory::Other);

    // Icelandic: t operand (visible fraction digits WITHOUT trailing zeros)
    let is = LocaleFormats::new("is");
    assert_eq!(is.plural_decimal(&dec("1.0")), PluralCategory::One);
    assert_eq!(is.plural_decimal(&dec("0.1")), PluralCategory::One);
    assert_eq!(is.plural_decimal(&dec("0.10")), PluralCategory::One);
    assert_eq!(is.plural_decimal(&dec("0.2")), PluralCategory::Other);
    assert_eq!(is.plural_decimal(&dec("0.11")), PluralCategory::Other);
    assert_eq!(is.plural_decimal(&dec("0.21")), PluralCategory::One);

    // Lithuanian: many = f != 0
    let lt = LocaleFormats::new("lt");
    assert_eq!(lt.plural_decimal(&dec("1")), PluralCategory::One);
    assert_eq!(lt.plural_decimal(&dec("1.0")), PluralCategory::One);
    assert_eq!(lt.plural_decimal(&dec("1.5")), PluralCategory::Many);
}

#[test]
fn format_decimal_preserves_trailing_zeros_and_locale_separators() {
    let en = LocaleFormats::new("en-US");
    assert_eq!(en.format_decimal(&dec("1234.50")), "1,234.50");
    assert_eq!(en.format_decimal(&dec("1.0")), "1.0");
    assert_eq!(en.format_decimal(&dec("-1.50")), "-1.50");

    let de = LocaleFormats::new("de-DE");
    assert_eq!(de.format_decimal(&dec("1234.50")), "1.234,50");
    assert_eq!(de.format_decimal(&dec("1.0")), "1,0");
    assert_eq!(de.format_decimal(&dec("-1.50")), "-1,50");

    let root = LocaleFormats::new("und");
    let invalid = LocaleFormats::new("not_a_valid_locale!!!");
    assert_eq!(invalid.plural_i64(-1), root.plural_i64(-1));
    assert_eq!(invalid.plural_decimal(&dec("1.0")), root.plural_decimal(&dec("1.0")));
    assert_eq!(invalid.format_decimal(&dec("1234.50")), root.format_decimal(&dec("1234.50")));
}

#[test]
fn locale_formats_exposes_decimal_date_hour_cycle_and_first_day() {
    use crate::{DateFieldFormat, DateOrder, DecimalSymbols, HourCycle, Weekday};

    let us = LocaleFormats::new("en-US");
    assert_eq!(us.decimal_symbols(), DecimalSymbols::new('.', Some(',')));
    assert_eq!(us.date_field_format(), DateFieldFormat::from_locale("en-US"));
    assert_eq!(us.date_field_format().order(), DateOrder::Mdy);
    assert_eq!(us.hour_cycle(), HourCycle::H12);
    assert_eq!(us.first_day_of_week(), Weekday::Sunday);

    let de = LocaleFormats::new("de-DE");
    assert_eq!(de.decimal_symbols(), DecimalSymbols::new(',', Some('.')));
    assert_eq!(de.date_field_format().format_ymd(2026, 3, 9), "09.03.2026");
    assert_eq!(de.hour_cycle(), HourCycle::H24);
    assert_eq!(de.first_day_of_week(), Weekday::Monday);

    let fr = LocaleFormats::new("fr-FR");
    assert_eq!(fr.decimal_symbols(), DecimalSymbols::new(',', Some('\u{202F}')));
    assert_eq!(fr.hour_cycle(), HourCycle::H24);
    assert_eq!(fr.first_day_of_week(), Weekday::Monday);

    let ch = LocaleFormats::new("de-CH");
    assert_eq!(ch.decimal_symbols(), DecimalSymbols::new('.', Some('\'')));

    let overridden = LocaleFormats::new("en-US-u-hc-h23-fw-mon");
    assert_eq!(overridden.hour_cycle(), HourCycle::H24);
    assert_eq!(overridden.first_day_of_week(), Weekday::Monday);
}

#[test]
fn i18n_locale_accessors_track_active_locale_changes() {
    use crate::{Catalog, DecimalSymbols, HourCycle, I18n, LocaleInfo, Messages, Weekday};

    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en-US", "en-US", "English (US)", false),
        LocaleInfo::new("de-DE", "de-DE", "Deutsch", false),
    ];
    static MESSAGES: [Messages; 2] = [Messages::new("", &[]), Messages::new("", &[])];
    static CATALOG: Catalog = Catalog::new(&[], &[], &[], &LOCALES, &MESSAGES);
    let i18n = I18n::new(&CATALOG);

    let (sym_us, reads_us) = rune_core::tracked_reads(|| i18n.decimal_symbols());
    assert_eq!(sym_us, DecimalSymbols::new('.', Some(',')));
    assert!(!reads_us.changed());
    assert_eq!(i18n.date_field_format().format_ymd(2026, 3, 9), "3/9/2026");
    assert_eq!(i18n.hour_cycle(), HourCycle::H12);
    assert_eq!(i18n.first_day_of_week(), Weekday::Sunday);

    assert!(i18n.set_locale(1));
    assert!(reads_us.changed());
    assert_eq!(i18n.decimal_symbols(), DecimalSymbols::new(',', Some('.')));
    assert_eq!(i18n.date_field_format().format_ymd(2026, 3, 9), "09.03.2026");
    assert_eq!(i18n.hour_cycle(), HourCycle::H24);
    assert_eq!(i18n.first_day_of_week(), Weekday::Monday);
}

#[test]
fn underscore_and_whitespace_locale_tags_match_hyphenated_formats() {
    use crate::{DecimalSymbols, HourCycle, Weekday};

    let de = LocaleFormats::new("de_DE");
    assert_eq!(de.integer(1_234_567), "1.234.567");
    assert_eq!(de.decimal_symbols(), DecimalSymbols::new(',', Some('.')));
    assert_eq!(de.list(&["a", "b", "c"]), "a, b und c");
    assert_eq!(de.date_field_format().format_ymd(2026, 3, 9), "09.03.2026");
    assert_eq!(de.hour_cycle(), HourCycle::H24);
    assert_eq!(de.first_day_of_week(), Weekday::Monday);

    let fr = LocaleFormats::new("fr_FR");
    assert_eq!(fr.decimal_symbols(), DecimalSymbols::new(',', Some('\u{202F}')));

    let ru = LocaleFormats::new("ru_RU");
    assert_eq!(ru.plural(21), PluralCategory::One);

    let overridden = LocaleFormats::new("en_US_u_hc_h23_fw_mon");
    assert_eq!(overridden.hour_cycle(), HourCycle::H24);
    assert_eq!(overridden.first_day_of_week(), Weekday::Monday);

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let padded = LocaleFormats::new("  de_CH\t\n");
        assert_eq!(padded.decimal_symbols(), DecimalSymbols::new('.', Some('\'')));
        assert_eq!(padded.integer(1_234_567), "1'234'567");

        let root = LocaleFormats::new("und");
        let blank = LocaleFormats::new("   ");
        assert_eq!(blank.integer(1_234), root.integer(1_234));
    }
}
