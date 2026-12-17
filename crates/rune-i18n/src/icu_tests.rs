use crate::{Arg, Catalog, I18n, Key, LocaleFormats, LocaleInfo, Messages, PluralCategory, validate_icu};

const fn span(start: u32, len: u32) -> [u8; 8] {
    let s = start.to_le_bytes();
    let l = len.to_le_bytes();
    [s[0], s[1], s[2], s[3], l[0], l[1], l[2], l[3]]
}

#[test]
fn dual_plural_english_and_polish() {
    let en = LocaleFormats::new("en");
    let en_tpl = "{files, plural, one {# file} other {# files}} in {folders, plural, one {# folder} other {# folders}}";
    assert_eq!(
        en.format_icu(en_tpl, &[("files", Arg::Plural(1)), ("folders", Arg::Plural(2))]),
        "1 file in 2 folders"
    );
    assert_eq!(
        en.format_icu(en_tpl, &[("files", Arg::Plural(2)), ("folders", Arg::Plural(1))]),
        "2 files in 1 folder"
    );

    let pl = LocaleFormats::new("pl");
    let pl_tpl = "{files, plural, one {# plik} few {# pliki} many {# plików} other {# pliku}} w {folders, plural, one {# folderze} other {# folderach}}";
    assert_eq!(
        pl.format_icu(pl_tpl, &[("files", Arg::Plural(1)), ("folders", Arg::Plural(2))]),
        "1 plik w 2 folderach"
    );
    assert_eq!(
        pl.format_icu(pl_tpl, &[("files", Arg::Plural(2)), ("folders", Arg::Plural(5))]),
        "2 pliki w 5 folderach"
    );
    assert_eq!(
        pl.format_icu(pl_tpl, &[("files", Arg::Plural(5)), ("folders", Arg::Plural(1))]),
        "5 plików w 1 folderze"
    );
}

#[test]
fn select_gender_and_nested_hash_inheritance() {
    let en = LocaleFormats::new("en");
    let gender_tpl = "{name} updated {gender, select, female {her} male {his} other {their}} profile";
    assert_eq!(
        en.format_icu(gender_tpl, &[("name", Arg::Text("Ada")), ("gender", Arg::Select("female"))]),
        "Ada updated her profile"
    );
    assert_eq!(
        en.format_icu(gender_tpl, &[("name", Arg::Text("Sam")), ("gender", Arg::Select("other"))]),
        "Sam updated their profile"
    );

    // `#` inside a `select` nested within a `plural` inherits the enclosing offset-adjusted count.
    let nested = "{count, plural, offset:1 \
        =0 {Nobody liked this} \
        =1 {{gender, select, female {She liked this} male {He liked this} other {They liked this}}} \
        one {{gender, select, female {She and # other liked this} male {He and # other liked this} other {They and # other liked this}}} \
        other {{gender, select, female {She and # others liked this} male {He and # others liked this} other {They and # others liked this}}}}";
    assert_eq!(
        en.format_icu(nested, &[("count", Arg::Plural(0)), ("gender", Arg::Select("female"))]),
        "Nobody liked this"
    );
    assert_eq!(
        en.format_icu(nested, &[("count", Arg::Plural(1)), ("gender", Arg::Select("female"))]),
        "She liked this"
    );
    assert_eq!(
        en.format_icu(nested, &[("count", Arg::Plural(2)), ("gender", Arg::Select("male"))]),
        "He and 1 other liked this"
    );
    assert_eq!(
        en.format_icu(nested, &[("count", Arg::Plural(1001)), ("gender", Arg::Select("female"))]),
        "She and 1,000 others liked this"
    );

    let de = LocaleFormats::new("de");
    assert_eq!(
        de.format_icu(nested, &[("count", Arg::Plural(1001)), ("gender", Arg::Select("other"))]),
        "They and 1.000 others liked this"
    );
}

#[test]
fn selectordinal_and_ordinal_rules() {
    let en = LocaleFormats::new("en");
    assert_eq!(en.ordinal(1), PluralCategory::One);
    assert_eq!(en.ordinal(2), PluralCategory::Two);
    assert_eq!(en.ordinal(3), PluralCategory::Few);
    assert_eq!(en.ordinal(4), PluralCategory::Other);
    assert_eq!(en.ordinal(11), PluralCategory::Other);
    assert_eq!(en.ordinal(21), PluralCategory::One);
    assert_eq!(en.ordinal(22), PluralCategory::Two);
    assert_eq!(en.ordinal(23), PluralCategory::Few);
    let _ = en.ordinal_i64(i64::MIN);

    let tpl = "Finished in {rank, selectordinal, one {#st} two {#nd} few {#rd} other {#th}} place";
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(1))]), "Finished in 1st place");
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(2))]), "Finished in 2nd place");
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(3))]), "Finished in 3rd place");
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(4))]), "Finished in 4th place");
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(12))]), "Finished in 12th place");
    assert_eq!(en.format_icu(tpl, &[("rank", Arg::Plural(23))]), "Finished in 23rd place");
}

#[test]
fn double_optional_apostrophes_and_double_brace_compatibility() {
    let en = LocaleFormats::new("en");
    assert_eq!(
        en.format_icu("It's {{name}}'s turn", &[("name", Arg::Text("Ada"))]),
        "It's Ada's turn"
    );
    assert_eq!(
        en.format_icu("Don''t escape '{braces}' around {name}", &[("name", Arg::Text("X"))]),
        "Don't escape {braces} around X"
    );
    assert_eq!(
        en.format_icu("Item #1 for {{name}}", &[("name", Arg::Text("Ada"))]),
        "Item #1 for Ada"
    );
    assert_eq!(
        en.format_icu(
            "{n, plural, one {'#'# item} other {'#'# items}}",
            &[("n", Arg::Plural(3))]
        ),
        "#3 items"
    );
}

#[test]
fn validate_icu_rejects_missing_other_and_malformed_syntax_while_evaluator_never_panics() {
    assert!(validate_icu("Hello {{name}}").is_ok());
    assert!(validate_icu("{n, plural, =0 {none} one {# item} other {# items}}").is_ok());
    assert!(validate_icu("{g, select, f {her} m {his} other {their}}").is_ok());
    assert!(validate_icu("{r, selectordinal, one {#st} other {#th}}").is_ok());

    assert!(validate_icu("{n, plural, one {# item}}").is_err());
    assert!(validate_icu("{g, select, f {her} m {his}}").is_err());
    assert!(validate_icu("{n, plural, offset:abc other {#}}").is_err());
    assert!(validate_icu("{n, plural, bogus {#} other {#}}").is_err());
    assert!(validate_icu("{unclosed").is_err());
    assert!(validate_icu("stray } brace").is_err());
    assert!(validate_icu("{}").is_err());

    // Evaluator must never panic on malformed or extreme patterns.
    let en = LocaleFormats::new("en");
    let _ = en.format_icu("{unclosed", &[("x", Arg::Plural(1))]);
    let _ = en.format_icu("stray } brace", &[]);
    let _ = en.format_icu("{n, plural, one {#}}", &[("n", Arg::Int(i64::MIN))]);
    let deep = "{a, select, other {".repeat(40) + "ok" + &"}}".repeat(40);
    assert!(validate_icu(&deep).is_err());
    let _ = en.format_icu(&deep, &[("a", Arg::Select("other"))]);
}

#[test]
fn i18n_format_args_is_reactive() {
    static KEYS: [&str; 1] = ["summary"];
    static LOCALES: [LocaleInfo; 2] = [
        LocaleInfo::new("en", "en", "English", false),
        LocaleInfo::new("pl", "pl", "Polski", false),
    ];
    const EN_MSG: &str = "{n, plural, one {# file} other {# files}}";
    const PL_MSG: &str = "{n, plural, one {# plik} few {# pliki} many {# plików} other {# pliku}}";
    static EN_SPANS: [[u8; 8]; 1] = [span(0, EN_MSG.len() as u32)];
    static PL_SPANS: [[u8; 8]; 1] = [span(0, PL_MSG.len() as u32)];
    static MESSAGES: [Messages; 2] = [
        Messages::new(EN_MSG, EN_SPANS.as_flattened()),
        Messages::new(PL_MSG, PL_SPANS.as_flattened()),
    ];
    static CATALOG: Catalog = Catalog::new(&KEYS, &[], &[], &LOCALES, &MESSAGES);
    static I18N: I18n = I18n::new(&CATALOG);

    let summary = Key::named(&KEYS, "summary");
    let (en_out, reads) = rune_core::tracked_reads(|| {
        I18N.format_args(summary, &[("n", Arg::Plural(3))])
    });
    assert_eq!(en_out, "3 files");
    assert!(!reads.changed());

    assert!(I18N.set_locale(1));
    assert!(reads.changed());
    assert_eq!(
        I18N.format_args(summary, &[("n", Arg::Plural(3))]),
        "3 pliki"
    );
}

#[test]
fn decimal_offset_adjusts_non_integral_value_for_category_and_hash() {
    let en = LocaleFormats::new("en");
    let tpl = "{n, plural, offset:1 =0 {none} one {# more} other {# more}}";

    let d25: crate::Decimal = "2.5".parse().expect("parse 2.5");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d25))]), "1.5 more");

    let d250: crate::Decimal = "2.50".parse().expect("parse 2.50");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d250))]), "1.50 more");

    let d05: crate::Decimal = "0.5".parse().expect("parse 0.5");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d05))]), "-0.5 more");

    let d1001_5: crate::Decimal = "1001.5".parse().expect("parse 1001.5");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d1001_5))]), "1,000.5 more");

    // Exact `=0` still matches BEFORE subtracting `offset:1`.
    let d00: crate::Decimal = "0.0".parse().expect("parse 0.0");
    assert_eq!(en.format_icu(tpl, &[("n", Arg::Decimal(&d00))]), "none");

    let de = LocaleFormats::new("de");
    assert_eq!(de.format_icu(tpl, &[("n", Arg::Decimal(&d25))]), "1,5 more");
}

#[test]
fn high_precision_decimal_offset_avoids_i128_overflow() {
    let en = LocaleFormats::new("en");
    let tpl = "{n, plural, offset:1 one {# more} other {# more}}";

    let hp_pos: crate::Decimal = "2.1234567890123456789012345678901234567890"
        .parse()
        .expect("parse 40-digit decimal");
    assert_eq!(
        en.format_icu(tpl, &[("n", Arg::Decimal(&hp_pos))]),
        "1.1234567890123456789012345678901234567890 more"
    );

    let hp_cross: crate::Decimal = "0.1234567890123456789012345678901234567890"
        .parse()
        .expect("parse 40-digit decimal < 1");
    assert_eq!(
        en.format_icu(
            "{n, plural, offset:2 one {# more} other {# more}}",
            &[("n", Arg::Decimal(&hp_cross))],
        ),
        "-1.8765432109876543210987654321098765432110 more"
    );

    let hp_neg: crate::Decimal = "-2.1234567890123456789012345678901234567890"
        .parse()
        .expect("parse negative 40-digit decimal");
    assert_eq!(
        en.format_icu(tpl, &[("n", Arg::Decimal(&hp_neg))]),
        "-3.1234567890123456789012345678901234567890 more"
    );
}