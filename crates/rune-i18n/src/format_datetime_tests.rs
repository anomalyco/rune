use rune_core::{DateLocaleSource, NameWidth};

use crate::{
    Catalog, DateSkeleton, I18n, LocaleFormats, LocaleInfo, Messages, RelativeNumeric,
    RelativeUnit, TimeZone,
};

/// 2026-03-03T14:05:09Z (Tuesday)
const MAR_3_2026_1405_UTC: i64 = 1_772_546_709_000;
/// 2026-03-03T23:30:00Z (rolls over to 2026-03-04 at UTC+02:00)
const MAR_3_2026_2330_UTC: i64 = 1_772_580_600_000;
/// 2026-03-09T14:05:09Z (Monday)
const MAR_9_2026_1405_UTC: i64 = 1_773_065_109_000;
/// 2026-12-19T14:05:09Z (Saturday)
const DEC_19_2026_1405_UTC: i64 = 1_797_689_109_000;

#[test]
fn date_time_skeletons_across_locales_and_timezones() {
    let de = LocaleFormats::new("de");
    assert_eq!(
        de.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
        "3. März 2026"
    );
    assert_eq!(
        de.date(MAR_3_2026_1405_UTC, DateSkeleton::EEEE, TimeZone::Utc),
        "Dienstag"
    );
    assert_eq!(
        de.time(MAR_3_2026_1405_UTC, DateSkeleton::Jm, TimeZone::Utc),
        "14:05"
    );

    let en = LocaleFormats::new("en-US");
    assert_eq!(
        en.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
        "March 3, 2026"
    );
    assert_eq!(
        en.date(MAR_3_2026_1405_UTC, DateSkeleton::MMMEd, TimeZone::Utc),
        "Tue, Mar 3"
    );
    assert_eq!(
        en.time(MAR_3_2026_1405_UTC, DateSkeleton::Jm, TimeZone::Utc),
        "2:05 PM"
    );
    assert_eq!(
        en.time(MAR_3_2026_1405_UTC, DateSkeleton::Hm, TimeZone::Utc),
        "14:05"
    );

    let ja = LocaleFormats::new("ja");
    assert_eq!(
        ja.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
        "2026年3月3日"
    );
    assert_eq!(
        ja.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMM, TimeZone::Utc),
        "2026年3月"
    );

    // FixedOffset shifts wall-clock time and date rollover deterministically.
    assert_eq!(
        de.date_time(
            MAR_3_2026_2330_UTC,
            DateSkeleton::YMMMdJm,
            TimeZone::FixedOffset(2 * 3600),
        ),
        "4. März 2026, 01:30"
    );
    assert_eq!(
        en.time(
            MAR_3_2026_1405_UTC,
            DateSkeleton::Hm,
            TimeZone::FixedOffset(-5 * 3600),
        ),
        "09:05"
    );
}

#[test]
fn polish_french_and_japanese_standalone_vs_genitive_months_and_date_locale_data() {
    let pl = LocaleFormats::new("pl");
    let pl_wide = pl.month_names(NameWidth::Wide);
    assert_eq!(pl_wide[0], "styczeń");
    assert_eq!(pl_wide[2], "marzec");
    assert_eq!(pl_wide[3], "kwiecień");
    // Standalone heading uses nominative; full date uses genitive.
    assert_eq!(
        pl.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMM, TimeZone::Utc),
        "marzec 2026"
    );
    assert_eq!(
        pl.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
        "3 marca 2026"
    );

    let pl_data = pl.date_locale_data();
    assert_eq!(pl_data.months[0].as_ref(), "styczeń");
    assert_eq!(pl_data.months_format.as_ref().unwrap()[2].as_ref(), "marca");

    let fr = LocaleFormats::new("fr");
    assert_eq!(fr.month_names(NameWidth::Wide)[0], "janvier");
    assert_eq!(fr.date_locale_data().months[0].as_ref(), "janvier");

    let ja = LocaleFormats::new("ja");
    assert_eq!(ja.day_periods(), ("午前".to_owned(), "午後".to_owned()));
    assert_eq!(ja.weekday_names(NameWidth::Wide)[0], "日曜日");
    assert_eq!(ja.weekday_names(NameWidth::Short)[2], "火");
}

#[test]
fn relative_time_auto_always_plurals_and_i64_min_safety() {
    let ja = LocaleFormats::new("ja");
    assert_eq!(ja.relative(-1, RelativeUnit::Day, RelativeNumeric::Auto), "昨日");
    assert_eq!(ja.relative(-1, RelativeUnit::Day, RelativeNumeric::Always), "1 日前");
    assert_eq!(ja.relative(3, RelativeUnit::Day, RelativeNumeric::Auto), "3 日後");

    let en = LocaleFormats::new("en");
    assert_eq!(en.relative(-1, RelativeUnit::Day, RelativeNumeric::Auto), "yesterday");
    assert_eq!(en.relative(-1, RelativeUnit::Day, RelativeNumeric::Always), "1 day ago");
    assert_eq!(en.relative(3, RelativeUnit::Day, RelativeNumeric::Auto), "in 3 days");
    assert_eq!(en.relative(-5, RelativeUnit::Minute, RelativeNumeric::Auto), "5 minutes ago");
    assert_eq!(en.relative(-1, RelativeUnit::Week, RelativeNumeric::Auto), "last week");
    assert_eq!(en.relative(0, RelativeUnit::Second, RelativeNumeric::Auto), "now");

    let de = LocaleFormats::new("de");
    assert_eq!(de.relative(-1, RelativeUnit::Day, RelativeNumeric::Auto), "gestern");
    assert_eq!(de.relative(-1, RelativeUnit::Day, RelativeNumeric::Always), "vor 1 Tag");
    assert_eq!(de.relative(-3, RelativeUnit::Day, RelativeNumeric::Always), "vor 3 Tagen");

    let pl = LocaleFormats::new("pl");
    assert_eq!(pl.relative(-1, RelativeUnit::Day, RelativeNumeric::Auto), "wczoraj");
    assert_eq!(pl.relative(1, RelativeUnit::Day, RelativeNumeric::Always), "za 1 dzień");
    assert_eq!(pl.relative(3, RelativeUnit::Day, RelativeNumeric::Always), "za 3 dni");

    // `i64::MIN` must never overflow when computing `abs` or formatting digits.
    let extreme = en.relative(i64::MIN, RelativeUnit::Day, RelativeNumeric::Always);
    assert!(extreme.contains("days ago"), "unexpected extreme relative: {extreme}");
    assert!(extreme.contains("9,223,372,036,854,775,808"), "missing full u64 digits: {extreme}");
}

#[test]
fn i18n_date_and_relative_methods_reactively_track_locale_switches() {
    static LOCALES: [LocaleInfo; 3] = [
        LocaleInfo::new("en", "en-US", "English", false),
        LocaleInfo::new("de", "de-DE", "Deutsch", false),
        LocaleInfo::new("ja", "ja-JP", "日本語", false),
    ];
    static MESSAGES: [Messages; 3] = [
        Messages::new("", &[]),
        Messages::new("", &[]),
        Messages::new("", &[]),
    ];
    static CATALOG: Catalog = Catalog::new(&[], &[], &[], &LOCALES, &MESSAGES);
    static I18N: I18n = I18n::new(&CATALOG);

    let (en_date, reads1) = rune_core::tracked_reads(|| {
        I18N.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc)
    });
    assert_eq!(en_date, "March 3, 2026");
    assert!(!reads1.changed());

    assert!(I18N.set_locale(1));
    assert!(reads1.changed());
    let (de_date, reads2) = rune_core::tracked_reads(|| {
        I18N.date(MAR_3_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc)
    });
    assert_eq!(de_date, "3. März 2026");
    assert!(!reads2.changed());

    assert!(I18N.set_locale(2));
    assert!(reads2.changed());
    let (ja_rel, reads3) = rune_core::tracked_reads(|| {
        I18N.relative(-1, RelativeUnit::Day, RelativeNumeric::Auto)
    });
    assert_eq!(ja_rel, "昨日");
    assert!(!reads3.changed());

    let (ja_data, reads4) = rune_core::tracked_reads(|| I18N.date_locale_data());
    assert_eq!(ja_data.am.as_ref(), "午前");
    assert!(I18N.set_locale(0));
    assert!(reads3.changed());
    assert!(reads4.changed());
}

#[test]
fn un_m49_numeric_region_dates_match_cldr_parents() {
    for tag in ["es-419", "es_419", "ES-419", "es-Latn-419", "es-419-u-ca-gregory"] {
        let fmt = LocaleFormats::new(tag);
        assert_eq!(
            fmt.date(DEC_19_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            "19/12/2026",
            "dec19 for {tag}"
        );
        assert_eq!(
            fmt.date(MAR_9_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            "9/3/2026",
            "mar9 for {tag}"
        );
    }

    let es_419 = LocaleFormats::new("es-419");
    assert_eq!(
        es_419.date_time(DEC_19_2026_1405_UTC, DateSkeleton::YMdJm, TimeZone::Utc),
        "19/12/2026, 14:05"
    );
    assert_eq!(
        es_419.date(DEC_19_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
        "19 de diciembre de 2026"
    );
    assert_eq!(es_419.decimal(1_234_567.89, 2), "1,234,567.89");
    assert_eq!(
        LocaleFormats::new("es-419-u-hc-h12").date_time(
            DEC_19_2026_1405_UTC,
            DateSkeleton::YMdJm,
            TimeZone::Utc,
        ),
        "19/12/2026, 2:05 p. m."
    );

    for tag in ["en-001", "en-150", "en_001"] {
        let fmt = LocaleFormats::new(tag);
        assert_eq!(
            fmt.date(DEC_19_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            "19/12/2026",
            "dec19 for {tag}"
        );
        assert_eq!(
            fmt.date(MAR_9_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            "09/03/2026",
            "mar9 for {tag}"
        );
        assert_eq!(
            fmt.date(DEC_19_2026_1405_UTC, DateSkeleton::YMMMMd, TimeZone::Utc),
            "19 December 2026",
            "long for {tag}"
        );
    }

    // `ar-001` inherits `ar-EG` (`dd/MM/y`) via `likely_region`, not full CLDR `ar-001`
    // (which uses unpadded `d/M/y` with RTL marks).
    let ar_001 = LocaleFormats::new("ar-001");
    assert_eq!(ar_001.date(DEC_19_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc), "19/12/2026");
    assert_eq!(ar_001.date(MAR_9_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc), "09/03/2026");

    for (tag, dec19, mar9) in [
        ("es-ES", "19/12/2026", "9/3/2026"),
        ("es-CO", "19/12/2026", "09/03/2026"),
        ("es-MX", "19/12/2026", "09/03/2026"),
        ("pt-PT", "19/12/2026", "09/03/2026"),
        ("es-US", "12/19/2026", "3/9/2026"),
        ("en-US", "12/19/2026", "3/9/2026"),
        ("en-GB", "19/12/2026", "09/03/2026"),
        ("und", "2026-12-19", "2026-03-09"),
        ("und-419", "2026-12-19", "2026-03-09"),
    ] {
        let fmt = LocaleFormats::new(tag);
        assert_eq!(
            fmt.date(DEC_19_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            dec19,
            "dec19 for {tag}"
        );
        assert_eq!(
            fmt.date(MAR_9_2026_1405_UTC, DateSkeleton::YMd, TimeZone::Utc),
            mar9,
            "mar9 for {tag}"
        );
    }
}